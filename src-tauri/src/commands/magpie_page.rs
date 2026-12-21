//! Bounded package HTML loader for the sandboxed Magpie page/panel viewer.
//!
//! The package directory is resolved from the installed plugin registry, and
//! only paths declared as `magpie.page.file` or `magpie.panels[].file` may be
//! returned. The frontend places this HTML in an iframe with scripts enabled
//! but without same-origin, navigation, forms, popups, or network access.

use crate::{
    proxy::magpie_extensions::{ActionMenu, PackageExtensions},
    store::AppState,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::Manager;

const MAX_MAGPIE_HTML_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieProviderMenuAction {
    pub id: String,
    pub title: String,
    pub titles: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieProviderActions {
    pub plugin_id: String,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub extensions: PackageExtensions,
    pub actions: Vec<MagpieProviderMenuAction>,
}

/// List only manifest-validated actions for the named, enabled plugin. This
/// command does not import plugin code or prepare an npm package. Packages
/// that have not already been prepared have no menu actions yet.
#[tauri::command]
pub async fn discover_magpie_provider_actions(
    state: tauri::State<'_, AppState>,
    plugin_id: String,
) -> Result<MagpieProviderActions, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .capabilities
                    .contains(&crate::proxy::provider_plugins::ProviderPluginCapability::Page)
        })
        .ok_or_else(|| "Magpie plugin is disabled or lacks process permission".to_owned())?;
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Magpie plugin has no package runtime".to_owned())?;
    let root = package_root(&plugin_id, &package.source)?;
    let extensions = crate::proxy::magpie_extensions::read_package_extensions(&root)
        .map_err(|error| format!("Magpie package descriptor is invalid: {error}"))?;
    let actions = provider_menu_actions(&extensions);
    Ok(MagpieProviderActions {
        plugin_id,
        package_name: extensions.package_name.clone(),
        package_version: extensions.package_version.clone(),
        extensions,
        actions,
    })
}

fn provider_menu_actions(extensions: &PackageExtensions) -> Vec<MagpieProviderMenuAction> {
    extensions
        .actions
        .iter()
        .filter(|action| action.menu == ActionMenu::Provider)
        .map(|action| MagpieProviderMenuAction {
            id: action.id.clone(),
            title: action.title.clone(),
            titles: action.titles.clone(),
        })
        .collect()
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpiePluginHtmlDocument {
    pub plugin_id: String,
    pub relative_path: String,
    pub html: String,
    /// Canonical asset directory, converted to Tauri's asset URL in the UI.
    pub asset_directory: String,
}

fn npm_package_name(source: &str) -> Option<&str> {
    let version_at = source.rfind('@')?;
    (version_at > 0).then_some(&source[..version_at])
}

fn package_root(plugin_id: &str, source: &str) -> Result<PathBuf, String> {
    if plugin_id.is_empty()
        || plugin_id.len() > 64
        || !plugin_id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
        || !plugin_id
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_lowercase)
    {
        return Err("Magpie plugin identifier is invalid".into());
    }
    let target = if Path::new(source).is_absolute() {
        PathBuf::from(source)
    } else {
        if !crate::proxy::provider_plugin_packages::valid_package_source(source) {
            return Err("Magpie plugin package source is invalid".into());
        }
        let name = npm_package_name(source)
            .ok_or_else(|| "Magpie npm package name is invalid".to_owned())?;
        let root = crate::config::get_app_config_dir()
            .join("provider-plugins")
            .join(plugin_id);
        let root = root
            .canonicalize()
            .map_err(|_| "Magpie package is not prepared".to_owned())?;
        let modules = root
            .join("npm")
            .join("node_modules")
            .canonicalize()
            .map_err(|_| "Magpie package is not prepared".to_owned())?;
        if !modules.starts_with(&root) {
            return Err("Magpie package path leaves its managed directory".into());
        }
        let target = modules
            .join(name)
            .canonicalize()
            .map_err(|_| "Magpie package is not prepared".to_owned())?;
        if !target.starts_with(&modules) {
            return Err("Magpie package path leaves node_modules".into());
        }
        target
    };
    let target = target
        .canonicalize()
        .map_err(|_| "Magpie package directory is unavailable".to_owned())?;
    if target.is_dir() {
        Ok(target)
    } else {
        target
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| "Magpie package file has no parent directory".to_owned())
    }
}

fn declared_html(extensions: &PackageExtensions, relative: &str) -> bool {
    extensions
        .page
        .as_ref()
        .is_some_and(|page| page.file.relative == relative)
        || extensions
            .panels
            .iter()
            .any(|panel| panel.file.relative == relative)
}

/// Load a declared Magpie page or panel without exposing arbitrary filesystem
/// reads to the frontend. The package must already be enabled and approved.
#[tauri::command]
pub async fn load_magpie_plugin_html(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    plugin_id: String,
    relative_path: String,
) -> Result<MagpiePluginHtmlDocument, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .capabilities
                    .contains(&crate::proxy::provider_plugins::ProviderPluginCapability::Page)
        })
        .ok_or_else(|| {
            "Magpie plugin is disabled or not approved for package execution".to_owned()
        })?;
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Magpie plugin has no package runtime".to_owned())?;

    let root = package_root(&plugin_id, &package.source)?;
    let extensions = crate::proxy::magpie_extensions::read_package_extensions(&root)
        .map_err(|error| format!("Magpie package descriptor is invalid: {error}"))?;
    if !declared_html(&extensions, &relative_path) {
        return Err("Requested HTML is not a declared Magpie page or panel".into());
    }
    let descriptor = extensions
        .page
        .iter()
        .map(|page| &page.file)
        .chain(extensions.panels.iter().map(|panel| &panel.file))
        .find(|file| file.relative == relative_path)
        .ok_or_else(|| "Magpie page or panel file was not found".to_owned())?;
    let file = descriptor
        .resolved
        .canonicalize()
        .map_err(|_| "Magpie page or panel file is unavailable".to_owned())?;
    if !file.starts_with(&root) || !file.is_file() {
        return Err("Magpie page or panel file leaves its package".into());
    }
    let metadata = std::fs::metadata(&file)
        .map_err(|_| "Magpie page or panel file is unavailable".to_owned())?;
    if metadata.len() > MAX_MAGPIE_HTML_BYTES {
        return Err("Magpie page or panel HTML exceeds 2 MiB".into());
    }
    let bytes = std::fs::read(&file)
        .map_err(|_| "Magpie page or panel file could not be read".to_owned())?;
    if bytes.len() as u64 > MAX_MAGPIE_HTML_BYTES {
        return Err("Magpie page or panel HTML exceeds 2 MiB".into());
    }
    let html = String::from_utf8(bytes)
        .map_err(|_| "Magpie page or panel HTML is not UTF-8".to_owned())?;

    // The asset scope allows only this installed package's files. A sandboxed
    // iframe receives no same-origin privilege, while its relative CSS and JS
    // resources can still be loaded from the package's asset URL.
    app.asset_protocol_scope()
        .allow_directory(&root, true)
        .map_err(|error| format!("Could not allow Magpie package assets: {error}"))?;

    let asset_directory = file
        .parent()
        .ok_or_else(|| "Magpie page or panel file has no parent directory".to_owned())?;
    Ok(MagpiePluginHtmlDocument {
        plugin_id,
        relative_path,
        html,
        asset_directory: asset_directory.to_string_lossy().into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::magpie_extensions::{
        ActionDescriptor, PackageFile, PageDescriptor, PanelDescriptor,
    };
    use std::collections::BTreeMap;

    fn file(relative: &str) -> PackageFile {
        PackageFile {
            relative: relative.into(),
            resolved: PathBuf::from("/package").join(relative),
        }
    }

    #[test]
    fn only_manifest_declared_page_and_panel_html_can_be_loaded() {
        let extensions = PackageExtensions {
            package_name: None,
            package_version: None,
            has_host_entry: false,
            page: Some(PageDescriptor {
                title: "Page".into(),
                titles: BTreeMap::new(),
                file: file("ui/index.html"),
                icon: None,
                replaces: None,
                service: None,
                keep_alive: false,
            }),
            panels: vec![PanelDescriptor {
                slot: "provider".into(),
                title: "Panel".into(),
                titles: BTreeMap::new(),
                file: file("ui/provider.html"),
            }],
            actions: Vec::new(),
            agent: None,
            privacy_models: None,
            privacy_rules: None,
        };
        assert!(declared_html(&extensions, "ui/index.html"));
        assert!(declared_html(&extensions, "ui/provider.html"));
        assert!(!declared_html(&extensions, "package.json"));
        assert!(!declared_html(&extensions, "../outside.html"));
    }

    #[test]
    fn npm_package_name_keeps_scope_and_drops_only_the_version() {
        assert_eq!(npm_package_name("@scope/name@1.2.3"), Some("@scope/name"));
        assert_eq!(npm_package_name("name@1.2.3"), Some("name"));
        assert_eq!(npm_package_name("@scope/name"), None);
        assert_eq!(npm_package_name("name"), None);
    }

    #[test]
    fn provider_action_discovery_excludes_agent_menu_actions() {
        let extensions = PackageExtensions {
            package_name: None,
            package_version: None,
            has_host_entry: false,
            page: None,
            panels: Vec::new(),
            actions: vec![
                ActionDescriptor {
                    id: "provider-action".into(),
                    menu: ActionMenu::Provider,
                    title: "Provider action".into(),
                    titles: Default::default(),
                },
                ActionDescriptor {
                    id: "agent-action".into(),
                    menu: ActionMenu::Agent,
                    title: "Agent action".into(),
                    titles: Default::default(),
                },
            ],
            agent: None,
            privacy_models: None,
            privacy_rules: None,
        };
        let actions = provider_menu_actions(&extensions);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "provider-action");
    }
}
