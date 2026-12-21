//! User-selected Magpie privacy rule and model helpers.
//!
//! Helpers are started only when a request has local privacy filtering enabled
//! and its settings explicitly name this plugin. Package preparation remains a
//! separate user action in the plugin discovery UI. A selected helper failure
//! is returned to the caller so the request can fail closed.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use serde::Deserialize;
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

#[derive(Clone)]
struct CachedModelProcess {
    fingerprint: String,
    process: Arc<MagpiePrivacyModelProcess>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PrivacyModelOption {
    id: String,
    name: String,
    path: String,
    #[serde(default)]
    revision: String,
    #[serde(default)]
    min_score: f64,
}

static RULE_PROCESSES: LazyLock<tokio::sync::Mutex<HashMap<String, CachedRuleProcess>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));
static MODEL_PROCESSES: LazyLock<tokio::sync::Mutex<HashMap<String, CachedModelProcess>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));
static WEIGHT_STAMPS: LazyLock<tokio::sync::Mutex<HashMap<PathBuf, (Instant, String)>>> =
    LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

const MAGPIE_PRIVACY_MODEL_SCORE_FLOOR: f64 = 0.5;
const MAX_PRIVACY_MODELS: usize = 128;
const WEIGHT_STAMP_REFRESH: Duration = Duration::from_secs(1);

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

/// Classify request text with the user's selected Magpie privacy model.
/// Model versions come from the plugin's saved `options.models` shape, with
/// absolute local weights paths as Magpie expects. The helper only receives
/// user text after the caller has limited it to privacy-filterable leaves.
pub async fn find_plugin_model_spans(
    plugin_id: &str,
    model_id: &str,
    registry: &ProviderPluginRegistry,
    texts: &[String],
) -> Result<Vec<Vec<PluginPrivacySpan>>, String> {
    if texts.len() > MAX_PLUGIN_RULE_TEXTS
        || texts
            .iter()
            .try_fold(0usize, |sum, text| sum.checked_add(text.len()))
            .is_none_or(|sum| sum > MAX_PLUGIN_RULE_TEXT_BYTES)
    {
        return Err("Magpie privacy model request exceeds its text limit".into());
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
        stop_plugin_model_process(plugin_id, None).await;
        return Err("Selected Magpie privacy model plugin is disabled or lacks permission".into());
    };
    let (root, extensions) = package_and_extensions(plugin_id, plugin)?;
    let descriptor = extensions
        .privacy_models
        .as_ref()
        .ok_or_else(|| "Selected package does not declare magpie.privacyModels".to_owned())?;
    let versions = parse_privacy_model_options(&plugin.settings_config)?;
    let version = versions
        .iter()
        .find(|version| version.id == model_id)
        .ok_or_else(|| "Selected Magpie privacy model version is not configured".to_owned())?;
    let weights = PathBuf::from(&version.path);
    let weights_stamp = privacy_model_weights_stamp(&weights).await?;
    let fingerprint =
        privacy_model_fingerprint(&root, plugin, &extensions, version, &weights_stamp);
    let cache_key = format!("{plugin_id}/{model_id}");
    let process = {
        let mut processes = MODEL_PROCESSES.lock().await;
        if processes
            .get(&cache_key)
            .is_some_and(|cached| cached.fingerprint == fingerprint)
        {
            processes
                .get(&cache_key)
                .expect("checked above")
                .process
                .clone()
        } else {
            if let Some(stale) = processes.remove(&cache_key) {
                stale.process.stop().await;
            }
            let process =
                super::magpie_privacy_plugins::start_privacy_models(&root, descriptor, weights)
                    .await
                    .map_err(|error| {
                        format!("Could not start selected Magpie privacy model: {error}")
                    })?;
            processes.insert(
                cache_key.clone(),
                CachedModelProcess {
                    fingerprint,
                    process: process.clone(),
                },
            );
            process
        }
    };

    let found = match process.find(texts).await {
        Ok(found) => found,
        Err(error) => {
            stop_plugin_model_process(plugin_id, Some(model_id)).await;
            return Err(format!("Selected Magpie privacy model failed: {error}"));
        }
    };
    if found.len() != texts.len() {
        stop_plugin_model_process(plugin_id, Some(model_id)).await;
        return Err("Selected Magpie privacy model returned an incomplete result".into());
    }
    let mut total_spans = 0usize;
    let mut output = Vec::with_capacity(found.len());
    for (text, spans) in texts.iter().zip(found) {
        let mut filtered = Vec::new();
        for span in spans {
            total_spans = total_spans.saturating_add(1);
            if total_spans > MAX_PLUGIN_RULE_SPANS {
                stop_plugin_model_process(plugin_id, Some(model_id)).await;
                return Err("Selected Magpie privacy model returned too many spans".into());
            }
            match map_model_span(text, &span, version.min_score) {
                Ok(Some(mapped)) => filtered.push(mapped),
                Ok(None) => {}
                Err(error) => {
                    stop_plugin_model_process(plugin_id, Some(model_id)).await;
                    return Err(error);
                }
            }
        }
        output.push(filtered);
    }
    Ok(output)
}

/// Start the selected model once to confirm that its configured weights load,
/// and return Magpie's bounded greeting status for the settings UI.
pub async fn probe_plugin_privacy_model(
    plugin_id: &str,
    model_id: &str,
    registry: &ProviderPluginRegistry,
) -> Result<super::magpie_privacy_plugins::MagpiePrivacyHello, String> {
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
        return Err("Selected Magpie privacy model plugin is disabled or lacks permission".into());
    };
    let (root, extensions) = package_and_extensions(plugin_id, plugin)?;
    let descriptor = extensions
        .privacy_models
        .as_ref()
        .ok_or_else(|| "Selected package does not declare magpie.privacyModels".to_owned())?;
    let version = parse_privacy_model_options(&plugin.settings_config)?
        .into_iter()
        .find(|version| version.id == model_id)
        .ok_or_else(|| "Selected Magpie privacy model version is not configured".to_owned())?;
    let weights = PathBuf::from(&version.path);
    let weights_stamp = privacy_model_weights_stamp(&weights).await?;
    let fingerprint =
        privacy_model_fingerprint(&root, plugin, &extensions, &version, &weights_stamp);
    let cache_key = format!("{plugin_id}/{model_id}");
    let cached = {
        let processes = MODEL_PROCESSES.lock().await;
        processes
            .get(&cache_key)
            .filter(|cached| cached.fingerprint == fingerprint)
            .cloned()
    };
    if let Some(cached) = cached {
        return Ok(cached.process.hello().await);
    }
    let process =
        super::magpie_privacy_plugins::start_privacy_models(&root, descriptor, weights).await?;
    let hello = process.hello().await;
    {
        let mut processes = MODEL_PROCESSES.lock().await;
        if let Some(stale) = processes.remove(&cache_key) {
            stale.process.stop().await;
        }
        processes.insert(
            cache_key,
            CachedModelProcess {
                fingerprint,
                process: process.clone(),
            },
        );
    }
    Ok(hello)
}

pub async fn stop_plugin_rule_process(plugin_id: &str) {
    if let Some(cached) = RULE_PROCESSES.lock().await.remove(plugin_id) {
        cached.process.stop().await;
    }
    stop_plugin_model_process(plugin_id, None).await;
}

pub async fn stop_plugin_model_process(plugin_id: &str, model_id: Option<&str>) {
    let mut processes = MODEL_PROCESSES.lock().await;
    let keys = processes
        .keys()
        .filter(|key| {
            key.strip_prefix(plugin_id).is_some_and(|suffix| {
                suffix.starts_with('/')
                    && model_id.is_none_or(|model_id| suffix == format!("/{model_id}"))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    for key in keys {
        if let Some(cached) = processes.remove(&key) {
            cached.process.stop().await;
        }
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
    for launcher in extensions
        .privacy_models
        .as_ref()
        .map(|models| &models.launcher)
        .into_iter()
        .chain(
            extensions
                .privacy_rules
                .as_ref()
                .map(|rules| &rules.launcher),
        )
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

/// Validate the Magpie `options.models` version list. A zero `minScore` is
/// Magpie's default threshold of 0.5. Unknown fields are rejected to prevent
/// settings from being misinterpreted as executable arguments or paths.
pub fn validate_privacy_model_options(settings: &serde_json::Value) -> Result<(), String> {
    parse_privacy_model_options(settings).map(|_| ())
}

fn parse_privacy_model_options(
    settings: &serde_json::Value,
) -> Result<Vec<PrivacyModelOption>, String> {
    let Some(models) = settings.get("models") else {
        return Ok(Vec::new());
    };
    let versions: Vec<PrivacyModelOption> = serde_json::from_value(models.clone())
        .map_err(|_| "Magpie privacy model settings must be a valid models array".to_owned())?;
    if versions.len() > MAX_PRIVACY_MODELS {
        return Err("Magpie privacy model settings contain too many versions".into());
    }
    let mut ids = HashSet::with_capacity(versions.len());
    for version in &versions {
        let valid_id = (1..=64).contains(&version.id.len())
            && version
                .id
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            && version.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
            });
        if !valid_id || !ids.insert(version.id.clone()) {
            return Err("Magpie privacy model IDs must be unique lowercase IDs".into());
        }
        if version.name.trim().is_empty()
            || version.name.len() > 256
            || version.revision.len() > 256
            || !Path::new(&version.path).is_absolute()
            || version.path.len() > 4096
            || (version.min_score != 0.0
                && !(version.min_score >= MAGPIE_PRIVACY_MODEL_SCORE_FLOOR
                    && version.min_score < 1.0))
        {
            return Err("Magpie privacy model versions require a name, absolute weights path, and valid minimum score".into());
        }
    }
    Ok(versions)
}

async fn privacy_model_weights_stamp(path: &Path) -> Result<String, String> {
    let root = path
        .canonicalize()
        .map_err(|_| "Selected Magpie privacy model weights are unavailable".to_owned())?;
    let now = Instant::now();
    if let Some((stamped, stamp)) = WEIGHT_STAMPS.lock().await.get(&root) {
        if now.duration_since(*stamped) < WEIGHT_STAMP_REFRESH {
            return Ok(stamp.clone());
        }
    }
    let mut hasher = Sha256::new();
    let mut seen = HashSet::<PathBuf>::new();
    let mut pending = vec![root.clone()];
    let mut count = 0usize;
    while let Some(path) = pending.pop() {
        let canonical = path.canonicalize().map_err(|_| {
            "Selected Magpie privacy model weights changed during inspection".to_owned()
        })?;
        if !seen.insert(canonical.clone()) {
            continue;
        }
        count = count.saturating_add(1);
        if count > 100_000 {
            return Err("Selected Magpie privacy model weights contain too many files".into());
        }
        let metadata = fs::metadata(&canonical)
            .map_err(|_| "Selected Magpie privacy model weights are unavailable".to_owned())?;
        if !metadata.is_file() && !metadata.is_dir() {
            return Err(
                "Selected Magpie privacy model weights are not files or a directory".into(),
            );
        }
        hasher.update(canonical.to_string_lossy().as_bytes());
        hasher.update(metadata.len().to_le_bytes());
        if let Ok(modified) = metadata.modified() {
            if let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) {
                hasher.update(duration.as_secs().to_le_bytes());
                hasher.update(duration.subsec_nanos().to_le_bytes());
            }
        }
        if metadata.is_dir() {
            let entries = fs::read_dir(&canonical)
                .map_err(|_| "Selected Magpie privacy model weights cannot be read".to_owned())?;
            for entry in entries {
                let entry = entry.map_err(|_| {
                    "Selected Magpie privacy model weights cannot be read".to_owned()
                })?;
                pending.push(entry.path());
            }
        }
    }
    let stamp = format!("{:x}", hasher.finalize());
    let mut stamps = WEIGHT_STAMPS.lock().await;
    if stamps.len() > 512 {
        stamps.clear();
    }
    stamps.insert(root, (now, stamp.clone()));
    Ok(stamp)
}

fn privacy_model_fingerprint(
    root: &Path,
    plugin: &InstalledProviderPlugin,
    extensions: &PackageExtensions,
    version: &PrivacyModelOption,
    weights_stamp: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(package_fingerprint(root, plugin, extensions).as_bytes());
    hasher.update(privacy_model_version_generation(version, weights_stamp).as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Magpie keeps a running helper and its classification cache when only the
/// display name or score threshold changes. Those fields are read on every
/// request. Launcher identity, revision, path, and the current weights stamp
/// determine whether a new model generation is required.
fn privacy_model_version_generation(version: &PrivacyModelOption, weights_stamp: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(version.id.as_bytes());
    hasher.update(version.revision.as_bytes());
    hasher.update(version.path.as_bytes());
    hasher.update(weights_stamp.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn changed_privacy_model_version_ids(
    previous: &[PrivacyModelOption],
    next: &[PrivacyModelOption],
) -> Vec<String> {
    previous
        .iter()
        .filter(|old| {
            !next
                .iter()
                .any(|new| new.id == old.id && new.path == old.path && new.revision == old.revision)
        })
        .map(|model| model.id.clone())
        .collect()
}

/// Retire model processes whose configured version was removed or whose
/// revision/path changed. Name and threshold edits keep the process and cache,
/// matching Magpie's external privacy model generation semantics.
pub async fn invalidate_changed_plugin_model_processes(
    plugin_id: &str,
    previous_settings: &serde_json::Value,
    next_settings: &serde_json::Value,
) {
    let previous = match parse_privacy_model_options(previous_settings) {
        Ok(models) => models,
        Err(_) => {
            stop_plugin_model_process(plugin_id, None).await;
            return;
        }
    };
    let next = match parse_privacy_model_options(next_settings) {
        Ok(models) => models,
        Err(_) => {
            stop_plugin_model_process(plugin_id, None).await;
            return;
        }
    };
    for model_id in changed_privacy_model_version_ids(&previous, &next) {
        stop_plugin_model_process(plugin_id, Some(&model_id)).await;
    }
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

fn map_model_span(
    text: &str,
    span: &MagpiePrivacySpan,
    min_score: f64,
) -> Result<Option<PluginPrivacySpan>, String> {
    validate_span(text, span)
        .map_err(|_| "Selected Magpie privacy model returned an invalid span".to_owned())?;
    if f64::from(span.score)
        < if min_score == 0.0 {
            MAGPIE_PRIVACY_MODEL_SCORE_FLOOR
        } else {
            min_score
        }
    {
        return Ok(None);
    }
    if span.label.is_empty()
        || span.label.len() > 64
        || !span.label.bytes().all(|byte| {
            byte.is_ascii_lowercase()
                || byte.is_ascii_uppercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'_' | b'-')
        })
    {
        return Err("Selected Magpie privacy model returned an invalid label".into());
    }
    Ok(Some(PluginPrivacySpan {
        start: span.start,
        end: span.end,
        placeholder: format!("[{}]", span.label),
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

    #[test]
    fn validates_magpie_privacy_model_versions_and_defaults_threshold() {
        let absolute_weights = if cfg!(windows) {
            r"C:\models\pii.gguf"
        } else {
            "/models/pii.gguf"
        };
        let valid = serde_json::json!({
            "models": [{"id":"local-v1","name":"Local model","path":absolute_weights}]
        });
        assert!(validate_privacy_model_options(&valid).is_ok());

        let long_numeric_id = serde_json::json!({
            "models": [{"id":"1".repeat(65),"name":"Model","path":"/model.gguf"}]
        });
        for invalid in [
            serde_json::json!({"models":[{"id":"Bad ID","name":"Model","path":"/model.gguf"}]}),
            long_numeric_id,
            serde_json::json!({"models":[{"id":"v1","name":"Model","path":"relative.gguf"}]}),
            serde_json::json!({"models":[{"id":"v1","name":"Model","path":"/model.gguf","minScore":0.49}]}),
            serde_json::json!({"models":[{"id":"v1","name":"Model","path":"/model.gguf","unexpected":true}]}),
            serde_json::json!({"models":[{"id":"v1","name":"Model","path":"/one"},{"id":"v1","name":"Duplicate","path":"/two"}]}),
        ] {
            assert!(validate_privacy_model_options(&invalid).is_err());
        }
        let parsed = parse_privacy_model_options(&valid).unwrap();
        assert_eq!(parsed[0].min_score, 0.0);
    }

    fn test_privacy_model_option(
        id: &str,
        name: &str,
        path: &str,
        revision: &str,
        min_score: f64,
    ) -> PrivacyModelOption {
        PrivacyModelOption {
            id: id.into(),
            name: name.into(),
            path: path.into(),
            revision: revision.into(),
            min_score,
        }
    }

    #[test]
    fn privacy_model_generation_ignores_display_name_and_threshold() {
        let original =
            test_privacy_model_option("local-v1", "Local model", "/models/pii.gguf", "r1", 0.6);
        let renamed_and_rethresholded =
            test_privacy_model_option("local-v1", "Renamed model", "/models/pii.gguf", "r1", 0.85);
        assert_eq!(
            privacy_model_version_generation(&original, "weights-a"),
            privacy_model_version_generation(&renamed_and_rethresholded, "weights-a")
        );
    }

    #[test]
    fn privacy_model_generation_changes_with_revision_path_or_weights() {
        let original =
            test_privacy_model_option("local-v1", "Local model", "/models/pii.gguf", "r1", 0.6);
        let generation = privacy_model_version_generation(&original, "weights-a");
        let changed_revision =
            test_privacy_model_option("local-v1", "Local model", "/models/pii.gguf", "r2", 0.6);
        let changed_path =
            test_privacy_model_option("local-v1", "Local model", "/models/updated.gguf", "r1", 0.6);
        assert_ne!(
            generation,
            privacy_model_version_generation(&changed_revision, "weights-a")
        );
        assert_ne!(
            generation,
            privacy_model_version_generation(&changed_path, "weights-a")
        );
        assert_ne!(
            generation,
            privacy_model_version_generation(&original, "weights-b")
        );
    }

    #[test]
    fn privacy_model_option_edits_only_retire_removed_or_revised_versions() {
        let previous = vec![
            test_privacy_model_option("stable", "Old name", "/models/stable", "r1", 0.5),
            test_privacy_model_option("moved", "Moved", "/models/old", "r1", 0.5),
            test_privacy_model_option("revised", "Revised", "/models/revised", "r1", 0.5),
            test_privacy_model_option("removed", "Removed", "/models/gone", "r1", 0.5),
        ];
        let next = vec![
            test_privacy_model_option("stable", "New name", "/models/stable", "r1", 0.8),
            test_privacy_model_option("moved", "Moved", "/models/new", "r1", 0.5),
            test_privacy_model_option("revised", "Revised", "/models/revised", "r2", 0.5),
        ];
        assert_eq!(
            changed_privacy_model_version_ids(&previous, &next),
            vec![
                "moved".to_owned(),
                "revised".to_owned(),
                "removed".to_owned()
            ]
        );
    }

    #[test]
    fn privacy_model_spans_obey_threshold_and_safe_label_rules() {
        let span = MagpiePrivacySpan {
            start: 0,
            end: 1,
            score: 0.75,
            label: "private_person".into(),
        };
        let text = "A";
        assert!(map_model_span(text, &span, 0.8).unwrap().is_none());
        assert_eq!(
            map_model_span(text, &span, 0.0)
                .unwrap()
                .unwrap()
                .placeholder,
            "[private_person]"
        );
        let unsafe_label = MagpiePrivacySpan {
            label: "private person".into(),
            ..span
        };
        assert!(map_model_span(text, &unsafe_label, 0.0).is_err());
    }
}
