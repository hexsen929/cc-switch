//! User-selected Magpie privacy rule helpers.
//!
//! Helpers are started only when a request has local privacy filtering enabled
//! and its settings explicitly name this plugin. Package preparation remains a
//! separate user action in the plugin discovery UI. A selected helper failure
//! is returned to the caller so the request can fail closed.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use sha2::{Digest, Sha256};

use super::{
    magpie_extensions::{self, PackageExtensions},
    magpie_privacy_plugins::{MagpiePrivacyModelProcess, MagpiePrivacySpan},
    provider_plugins::{InstalledProviderPlugin, ProviderPluginRegistry},
};

const MAX_PLUGIN_RULE_TEXTS: usize = 4096;
const MAX_PLUGIN_RULE_TEXT_BYTES: usize = 4 * 1024 * 1024;
const MAX_PLUGIN_RULE_SPANS: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginPrivacySpan {
    pub start: usize,
    pub end: usize,
    pub placeholder: String,
}

#[derive(Clone)]
struct CachedRuleProcess {
    fingerprint: String,
    process: Arc<MagpiePrivacyModelProcess>,
    categories: BTreeMap<String, (String, bool)>,
}

static RULE_PROCESSES: LazyLock<tokio::sync::Mutex<HashMap<String, CachedRuleProcess>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

/// Classify the selected plugin's request texts and retain only explicitly
/// enabled manifest categories. The caller must return an error upstream when
/// this function fails. It never prepares npm packages or executes install
/// scripts as a side effect.
pub async fn find_plugin_rule_spans(
    plugin_id: &str,
    registry: &ProviderPluginRegistry,
    category_overrides: &BTreeMap<String, bool>,
    texts: &[String],
) -> Result<Vec<Vec<PluginPrivacySpan>>, String> {
    if texts.len() > MAX_PLUGIN_RULE_TEXTS
        || texts
            .iter()
            .try_fold(0usize, |sum, text| sum.checked_add(text.len()))
            .is_none_or(|sum| sum > MAX_PLUGIN_RULE_TEXT_BYTES)
    {
        return Err("Magpie privacy request exceeds its text limit".into());
    }
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let plugin = registry.plugins.get(plugin_id).filter(|plugin| {
        plugin.enabled
            && plugin.granted_permissions.process_execution
            && plugin
                .bundle
                .manifest
                .capabilities
                .contains(&super::provider_plugins::ProviderPluginCapability::Privacy)
            && plugin
                .bundle
                .manifest
                .runtime
                .as_ref()
                .is_some_and(|runtime| runtime.package.is_some())
    });
    let Some(plugin) = plugin else {
        stop_plugin_rule_process(plugin_id).await;
        return Err("Selected Magpie privacy plugin is disabled or lacks permission".into());
    };
    let (root, extensions) = package_and_extensions(plugin_id, plugin)?;
    let rules = extensions
        .privacy_rules
        .as_ref()
        .ok_or_else(|| "Selected package does not declare magpie.privacyRules".to_owned())?;
    if category_overrides
        .keys()
        .any(|id| !rules.categories.iter().any(|category| &category.id == id))
    {
        stop_plugin_rule_process(plugin_id).await;
        return Err("Privacy rule settings contain an unknown category".into());
    }
    let mut labels = BTreeMap::new();
    for category in &rules.categories {
        if labels
            .insert(
                category.label.clone(),
                (
                    category.id.clone(),
                    category_overrides
                        .get(&category.id)
                        .copied()
                        .unwrap_or(category.enabled_by_default),
                ),
            )
            .is_some()
        {
            return Err("Selected Magpie privacy rule pack repeats a label".into());
        }
    }
    if !labels.values().any(|(_, enabled)| *enabled) {
        stop_plugin_rule_process(plugin_id).await;
        return Ok(vec![Vec::new(); texts.len()]);
    }

    let fingerprint = package_fingerprint(&root, plugin, &extensions);
    let process = {
        let mut processes = RULE_PROCESSES.lock().await;
        let reuse = processes
            .get(plugin_id)
            .is_some_and(|cached| cached.fingerprint == fingerprint);
        if reuse {
            let cached = CachedRuleProcess {
                fingerprint: fingerprint.clone(),
                process: processes
                    .get(plugin_id)
                    .expect("checked above")
                    .process
                    .clone(),
                categories: labels.clone(),
            };
            processes.insert(plugin_id.to_owned(), cached.clone());
            cached
        } else {
            if let Some(stale) = processes.remove(plugin_id) {
                stale.process.stop().await;
            }
            let process = super::magpie_privacy_plugins::start_privacy_rules(&root, rules)
                .await
                .map_err(|error| {
                    format!("Could not start selected Magpie privacy rules: {error}")
                })?;
            let cached = CachedRuleProcess {
                fingerprint: fingerprint.clone(),
                process: process.clone(),
                categories: labels.clone(),
            };
            processes.insert(plugin_id.to_owned(), cached.clone());
            cached
        }
    };

    let found = match process.process.find(texts).await {
        Ok(found) => found,
        Err(error) => {
            stop_plugin_rule_process(plugin_id).await;
            return Err(format!("Selected Magpie privacy rules failed: {error}"));
        }
    };
    if found.len() != texts.len() {
        stop_plugin_rule_process(plugin_id).await;
        return Err("Selected Magpie privacy rules returned an incomplete result".into());
    }
    let mut total_spans = 0usize;
    let mut output = Vec::with_capacity(found.len());
    for (text, spans) in texts.iter().zip(found) {
        let mut filtered = Vec::new();
        for span in spans {
            total_spans = total_spans.saturating_add(1);
            if total_spans > MAX_PLUGIN_RULE_SPANS {
                stop_plugin_rule_process(plugin_id).await;
                return Err("Selected Magpie privacy rules returned too many spans".into());
            }
            match map_plugin_span(text, &span, &process.categories) {
                Ok(Some(mapped)) => filtered.push(mapped),
                Ok(None) => {}
                Err(error) => {
                    stop_plugin_rule_process(plugin_id).await;
                    return Err(error);
                }
            }
        }
        output.push(filtered);
    }
    Ok(output)
}

pub async fn stop_plugin_rule_process(plugin_id: &str) {
    if let Some(cached) = RULE_PROCESSES.lock().await.remove(plugin_id) {
        cached.process.stop().await;
    }
}

fn package_and_extensions(
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
) -> Result<(PathBuf, PackageExtensions), String> {
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Selected Magpie privacy plugin has no package runtime".to_owned())?;
    let source = package.source.trim();
    let root = if Path::new(source).is_absolute() {
        let path = PathBuf::from(source)
            .canonicalize()
            .map_err(|_| "Selected Magpie privacy package is unavailable".to_owned())?;
        if path.is_dir() {
            path
        } else {
            path.parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| "Selected Magpie package file has no parent".to_owned())?
        }
    } else {
        if !super::provider_plugin_packages::valid_package_source(source) {
            return Err("Selected Magpie npm package source is invalid".into());
        }
        let name = npm_package_name(source)
            .ok_or_else(|| "Selected Magpie npm package name is invalid".to_owned())?;
        let plugin_root = crate::config::get_app_config_dir()
            .join("provider-plugins")
            .join(plugin_id)
            .canonicalize()
            .map_err(|_| "Selected Magpie npm package is not prepared".to_owned())?;
        let modules = plugin_root
            .join("npm")
            .join("node_modules")
            .canonicalize()
            .map_err(|_| "Selected Magpie npm package is not prepared".to_owned())?;
        if !modules.starts_with(&plugin_root) {
            return Err("Selected Magpie npm package leaves its managed directory".into());
        }
        let target = modules
            .join(name)
            .canonicalize()
            .map_err(|_| "Selected Magpie npm package is not prepared".to_owned())?;
        if !target.starts_with(&modules) || !target.is_dir() {
            return Err("Selected Magpie npm package path is invalid".into());
        }
        target
    };
    let extensions = magpie_extensions::read_package_extensions(&root)
        .map_err(|error| format!("Selected Magpie package manifest is invalid: {error}"))?;
    Ok((root, extensions))
}

fn npm_package_name(source: &str) -> Option<&str> {
    let separator = source.rfind('@')?;
    let name = source.get(..separator)?;
    if name.is_empty() || (name.starts_with('@') && !name.contains('/')) {
        None
    } else {
        Some(name)
    }
}

fn package_fingerprint(
    root: &Path,
    plugin: &InstalledProviderPlugin,
    extensions: &PackageExtensions,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(plugin.content_sha256.as_bytes());
    if let Ok(package_json) = std::fs::read(root.join("package.json")) {
        hasher.update(package_json);
    }
    if let Some(launcher) = extensions
        .privacy_rules
        .as_ref()
        .map(|rules| &rules.launcher)
    {
        let executable = launcher
            .package_file
            .as_ref()
            .map(|file| file.resolved.as_path())
            .or_else(|| {
                Path::new(&launcher.command)
                    .is_absolute()
                    .then(|| Path::new(&launcher.command))
            });
        if let Some(executable) = executable {
            if let Ok(metadata) = std::fs::metadata(executable) {
                hasher.update(executable.to_string_lossy().as_bytes());
                hasher.update(metadata.len().to_le_bytes());
                if let Ok(modified) = metadata.modified() {
                    if let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) {
                        hasher.update(duration.as_secs().to_le_bytes());
                        hasher.update(duration.subsec_nanos().to_le_bytes());
                    }
                }
            }
        }
    }
    format!("{:x}", hasher.finalize())
}

fn validate_span(text: &str, span: &MagpiePrivacySpan) -> Result<(), String> {
    if span.start >= span.end
        || span.end > text.len()
        || !text.is_char_boundary(span.start)
        || !text.is_char_boundary(span.end)
        || !span.score.is_finite()
        || !(0.0..=1.0).contains(&span.score)
    {
        return Err("Selected Magpie privacy rules returned an invalid span".into());
    }
    Ok(())
}

fn map_plugin_span(
    text: &str,
    span: &MagpiePrivacySpan,
    categories: &BTreeMap<String, (String, bool)>,
) -> Result<Option<PluginPrivacySpan>, String> {
    let Some((category_id, enabled)) = categories.get(&span.label) else {
        return Err("Selected Magpie privacy rules returned an unknown category".into());
    };
    if !enabled {
        return Ok(None);
    }
    validate_span(text, span)?;
    Ok(Some(PluginPrivacySpan {
        start: span.start,
        end: span.end,
        placeholder: format!("[{}]", category_id),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::magpie_extensions::PrivacyRulesDescriptor;

    #[test]
    fn maps_only_enabled_declared_labels_and_keeps_category_ids() {
        let rules = PrivacyRulesDescriptor {
            launcher: super::super::magpie_extensions::PluginLauncher {
                command: "rules".into(),
                package_file: None,
                args: Vec::new(),
            },
            name: Default::default(),
            summary: Default::default(),
            categories: vec![
                super::super::magpie_extensions::PrivacyCategoryDescriptor {
                    id: "tax_id".into(),
                    name: Default::default(),
                    summary: Default::default(),
                    label: "TAXID".into(),
                    enabled_by_default: true,
                },
                super::super::magpie_extensions::PrivacyCategoryDescriptor {
                    id: "passport".into(),
                    name: Default::default(),
                    summary: Default::default(),
                    label: "PASSPORT".into(),
                    enabled_by_default: false,
                },
            ],
        };
        let overrides: BTreeMap<String, bool> = BTreeMap::new();
        let default_labels: BTreeMap<String, (String, bool)> = rules
            .categories
            .iter()
            .map(|category| {
                (
                    category.label.clone(),
                    (
                        category.id.clone(),
                        overrides
                            .get(&category.id)
                            .copied()
                            .unwrap_or(category.enabled_by_default),
                    ),
                )
            })
            .collect();
        assert_eq!(default_labels["TAXID"], ("tax_id".into(), true));
        assert_eq!(default_labels["PASSPORT"], ("passport".into(), false));
        let override_on = BTreeMap::from([("passport".to_owned(), true)]);
        let category = rules
            .categories
            .iter()
            .find(|category| category.id == "passport")
            .unwrap();
        assert!(override_on
            .get(&category.id)
            .copied()
            .unwrap_or(category.enabled_by_default));
    }

    #[test]
    fn validates_category_spans_at_utf8_boundaries() {
        let text = "AéB";
        let good = MagpiePrivacySpan {
            start: 1,
            end: 3,
            score: 0.9,
            label: "PERSON".into(),
        };
        assert!(validate_span(text, &good).is_ok());
        let bad = MagpiePrivacySpan {
            start: 1,
            end: 2,
            ..good
        };
        assert!(validate_span(text, &bad).is_err());
    }

    #[test]
    fn disabled_declared_labels_are_ignored_and_unknown_labels_fail_closed() {
        let labels = BTreeMap::from([
            ("TAXID".to_owned(), ("tax_id".to_owned(), true)),
            ("PASSPORT".to_owned(), ("passport".to_owned(), false)),
        ]);
        let text = "A";
        let span = |label: &str| MagpiePrivacySpan {
            start: 0,
            end: 1,
            score: 0.9,
            label: label.to_owned(),
        };
        assert!(map_plugin_span(text, &span("PASSPORT"), &labels)
            .unwrap()
            .is_none());
        assert_eq!(
            map_plugin_span(text, &span("TAXID"), &labels)
                .unwrap()
                .unwrap()
                .placeholder,
            "[tax_id]"
        );
        assert!(map_plugin_span(text, &span("UNREGISTERED"), &labels).is_err());
    }
}
