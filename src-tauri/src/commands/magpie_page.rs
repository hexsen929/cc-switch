//! Bounded package HTML loader for the sandboxed Magpie page/panel viewer.
//!
//! The package directory is resolved from the installed plugin registry, and
//! only paths declared as `magpie.page.file` or `magpie.panels[].file` may be
//! returned. The frontend places this HTML in an iframe with scripts enabled
//! but without same-origin, navigation, forms, popups, or network access.

use crate::{
    app_config::AppType,
    proxy::{
        magpie_extensions::{ActionMenu, PackageExtensions, MAGPIE_PAGE_READS},
        provider_plugins::{InstalledProviderPlugin, ProviderPluginCapability},
    },
    store::AppState,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    str::FromStr,
    sync::{Arc, LazyLock},
};
use tauri::Manager;
use tokio::sync::Mutex;

const MAX_MAGPIE_HTML_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MAGPIE_PAGE_OPTIONS_BYTES: usize = 64 * 1024;
const MAGPIE_PAGE_OPTIONS_KEY: &str = "magpie_page_options_v1";
static MAGPIE_PAGE_OPTIONS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieProviderMenuAction {
    pub id: String,
    pub title: String,
    pub titles: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentMenuAction {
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
    pub agent_actions: Vec<MagpieAgentMenuAction>,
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
    let agent_actions = agent_menu_actions(&extensions);
    Ok(MagpieProviderActions {
        plugin_id,
        package_name: extensions.package_name.clone(),
        package_version: extensions.package_version.clone(),
        extensions,
        actions,
        agent_actions,
    })
}

fn load_enabled_page_package(
    state: &AppState,
    plugin_id: &str,
) -> Result<(InstalledProviderPlugin, PathBuf, PackageExtensions), String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(plugin_id)
        .filter(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .capabilities
                    .contains(&ProviderPluginCapability::Page)
        })
        .cloned()
        .ok_or_else(|| "Magpie page plugin is disabled or not approved".to_owned())?;
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Magpie page plugin has no package runtime".to_owned())?;
    let root = package_root(plugin_id, &package.source)?;
    let extensions = crate::proxy::magpie_extensions::read_package_extensions(&root)
        .map_err(|error| format!("Magpie page descriptor is invalid: {error}"))?;
    if extensions.page.is_none() && extensions.panels.is_empty() {
        return Err("Magpie package has no Page or Panel declaration".into());
    }
    Ok((plugin, root, extensions))
}

fn page_options_key(plugin_id: &str) -> String {
    format!("{MAGPIE_PAGE_OPTIONS_KEY}:{plugin_id}")
}

fn decode_page_options(raw: Option<String>) -> Result<Value, String> {
    let Some(raw) = raw else {
        return Ok(json!({}));
    };
    if raw.len() > MAX_MAGPIE_PAGE_OPTIONS_BYTES {
        return Err("Magpie page options exceed the 64 KiB limit".into());
    }
    let options: Value = serde_json::from_str(&raw)
        .map_err(|_| "Stored Magpie page options are invalid JSON".to_owned())?;
    if !options.is_object() {
        return Err("Stored Magpie page options must be an object".into());
    }
    Ok(options)
}

/// A single, permission-checked bridge endpoint for the sandboxed Magpie
/// Page. It deliberately exposes only the supported options and read APIs.
#[tauri::command]
pub async fn magpie_page_call(
    state: tauri::State<'_, AppState>,
    plugin_id: String,
    method: String,
    params: Value,
) -> Result<Value, String> {
    let (plugin, _root, extensions) = load_enabled_page_package(state.inner(), &plugin_id)?;
    match method.as_str() {
        "options.get" => {
            let raw = state
                .db
                .get_setting(&page_options_key(&plugin_id))
                .map_err(|error| error.to_string())?;
            decode_page_options(raw)
        }
        "options.set" => {
            let options = params
                .get("options")
                .filter(|value| value.is_object())
                .ok_or_else(|| "Magpie page options must be a JSON object".to_owned())?;
            if serde_json::to_vec(options)
                .map_err(|error| error.to_string())?
                .len()
                > MAX_MAGPIE_PAGE_OPTIONS_BYTES
            {
                return Err("Magpie page options exceed the 64 KiB limit".into());
            }
            let _guard = MAGPIE_PAGE_OPTIONS_LOCK.lock().await;
            if !load_enabled_page_package(state.inner(), &plugin_id)?
                .0
                .enabled
            {
                return Err("Magpie page plugin was disabled while saving options".into());
            }
            let serialized = serde_json::to_string(options).map_err(|error| error.to_string())?;
            state
                .db
                .set_setting(&page_options_key(&plugin_id), &serialized)
                .map_err(|error| error.to_string())?;
            Ok(options.clone())
        }
        "read" => {
            let read = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "Magpie Page read needs a name".to_owned())?;
            if !MAGPIE_PAGE_READS.contains(&read)
                || !extensions.permissions.iter().any(|p| p == read)
            {
                return Err(format!(
                    "Magpie page package has not requested the read {read:?}"
                ));
            }
            let read_params = params
                .get("params")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({}));
            read_magpie_page_data(state.db.clone(), read.to_owned(), read_params).await
        }
        _ => {
            let _ = plugin;
            Err("Magpie Page API method is unavailable in this host".into())
        }
    }
}

async fn read_magpie_page_data(
    db: Arc<crate::database::Database>,
    read: String,
    params: Value,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || match read.as_str() {
        "providers:list" => {
            let mut providers = Vec::new();
            for app in AppType::all() {
                for provider in db
                    .get_all_providers(&app)
                    .map_err(|error| error.to_string())?
                    .values()
                {
                    providers.push(json!({"id": provider.id, "name": provider.name}));
                }
            }
            providers.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .cmp(&b["name"].as_str())
                    .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
            });
            Ok(Value::Array(providers))
        }
        "usage:summary" => read_usage_summary(&db, &params),
        "usage:day" => read_usage_day(&db, &params),
        _ => Err("Magpie Page read is unavailable".to_owned()),
    })
    .await
    .map_err(|error| format!("Magpie Page read task failed: {error}"))?
}

fn page_window(start: i64, end: i64) -> Result<(i64, i64), String> {
    if start < 0 || end < start {
        return Err("Magpie Page usage date range is invalid".into());
    }
    Ok((start, end))
}

fn usage_day_bounds(date: chrono::NaiveDate) -> Result<(i64, i64), String> {
    use chrono::{Local, NaiveTime, TimeZone};
    let next = date
        .succ_opt()
        .ok_or_else(|| "Magpie Page date is outside the supported range".to_owned())?;
    let start_naive = date.and_time(NaiveTime::MIN);
    let end_naive = next
        .and_time(NaiveTime::MIN)
        .checked_sub_signed(chrono::Duration::seconds(1))
        .ok_or_else(|| "Magpie Page date is outside the supported range".to_owned())?;
    let start = Local
        .from_local_datetime(&start_naive)
        .earliest()
        .ok_or_else(|| "Magpie Page local date could not be resolved".to_owned())?
        .timestamp();
    let end = Local
        .from_local_datetime(&end_naive)
        .latest()
        .ok_or_else(|| "Magpie Page local date could not be resolved".to_owned())?
        .timestamp();
    page_window(start, end)
}

fn read_usage_summary(db: &crate::database::Database, params: &Value) -> Result<Value, String> {
    use chrono::{Duration, Local, NaiveTime, TimeZone};
    let period = params
        .get("period")
        .and_then(Value::as_str)
        .unwrap_or("today");
    let days = match period {
        "today" => 1,
        "7d" => 7,
        "30d" => 30,
        _ => return Err("Magpie usage summary period must be today, 7d, or 30d".into()),
    };
    let today = Local::now().date_naive();
    let from = today
        .checked_sub_signed(Duration::days(days - 1))
        .ok_or_else(|| "Magpie Page summary range is invalid".to_owned())?;
    let start = Local
        .from_local_datetime(&from.and_time(NaiveTime::MIN))
        .earliest()
        .ok_or_else(|| "Magpie Page local date could not be resolved".to_owned())?
        .timestamp();
    let end = Local::now().timestamp();
    let summary = db
        .get_usage_summary(Some(start), Some(end), None, None, None)
        .map_err(|error| error.to_string())?;
    let models = db
        .get_model_stats(Some(start), Some(end), None, None, None)
        .map_err(|error| error.to_string())?
        .into_iter()
        .take(20)
        .map(|model| {
            json!({
                "model": model.model,
                "calls": model.request_count,
                "input": 0,
                "output": model.total_tokens,
                "cost": model.total_cost.parse::<f64>().unwrap_or(0.0),
            })
        })
        .collect::<Vec<_>>();
    let errors = (summary.total_requests as f64 * (1.0 - summary.success_rate as f64 / 100.0))
        .round()
        .max(0.0) as u64;
    Ok(json!({
        "period": period,
        "since": start,
        "calls": summary.total_requests,
        "errors": errors,
        "input": summary.total_input_tokens,
        "output": summary.total_output_tokens,
        "cacheRead": summary.total_cache_read_tokens,
        "cacheWrite": summary.total_cache_creation_tokens,
        "cost": summary.total_cost.parse::<f64>().unwrap_or(0.0),
        "models": models,
    }))
}

fn read_usage_day(db: &crate::database::Database, params: &Value) -> Result<Value, String> {
    use chrono::{Duration, Local};
    let today = Local::now().date_naive();
    let date = params
        .get("date")
        .and_then(Value::as_str)
        .filter(|date| !date.is_empty())
        .map(|date| chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d"))
        .transpose()
        .map_err(|_| "Magpie usage day date must use YYYY-MM-DD".to_owned())?
        .unwrap_or(today);
    if date > today {
        return Err("Magpie usage day cannot be in the future".into());
    }
    let date_text = date.format("%Y-%m-%d").to_string();
    let from_param = params.get("from").and_then(Value::as_str).unwrap_or("");
    let from_date = if from_param.is_empty() || from_param == date_text {
        date
    } else if from_param == "all" {
        db.get_first_usage_date(None, None, None)
            .map_err(|error| error.to_string())?
            .and_then(|value| chrono::NaiveDate::parse_from_str(&value, "%Y-%m-%d").ok())
            .unwrap_or(date)
            .min(date)
    } else {
        chrono::NaiveDate::parse_from_str(from_param, "%Y-%m-%d")
            .map_err(|_| "Magpie usage day from must use YYYY-MM-DD or all".to_owned())?
    };
    if from_date > date {
        return Err("Magpie usage day from date is after date".into());
    }
    let (start, _) = usage_day_bounds(from_date)?;
    let (_, end) = usage_day_bounds(date)?;
    let all = db
        .get_usage_summary(Some(start), Some(end), None, None, None)
        .map_err(|error| error.to_string())?;
    let by_app = db
        .get_usage_summary_by_app(Some(start), Some(end), None, None)
        .map_err(|error| error.to_string())?;
    let mut agents = Vec::new();
    for item in by_app.into_iter().take(12) {
        let app = AppType::from_str(&item.app_type).ok();
        let name = app
            .as_ref()
            .map(AppType::display_name)
            .unwrap_or(&item.app_type);
        let models = db
            .get_model_stats(Some(start), Some(end), Some(&item.app_type), None, None)
            .map_err(|error| error.to_string())?
            .into_iter()
            .take(12)
            .map(|model| {
                json!({
                    "model": model.model,
                    "provider": "",
                    "providerName": "",
                    "icon": "generic",
                    "calls": model.request_count,
                    "errors": 0,
                    "input": 0,
                    "output": model.total_tokens,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "reasoning": 0,
                    "cost": model.total_cost.parse::<f64>().unwrap_or(0.0),
                    "unpriced": 0,
                    "cacheUnknown": 0,
                })
            })
            .collect::<Vec<_>>();
        let summary = &item.summary;
        agents.push(json!({
            "id": item.app_type,
            "name": name,
            "icon": "generic",
            "calls": summary.total_requests,
            "errors": (summary.total_requests as f64 * (1.0 - summary.success_rate as f64 / 100.0)).round().max(0.0) as u64,
            "input": summary.total_input_tokens,
            "output": summary.total_output_tokens,
            "cacheRead": summary.total_cache_read_tokens,
            "cacheWrite": summary.total_cache_creation_tokens,
            "reasoning": 0,
            "cost": summary.total_cost.parse::<f64>().unwrap_or(0.0),
            "unpriced": 0,
            "cacheUnknown": 0,
            "models": models,
        }));
    }
    let errors = (all.total_requests as f64 * (1.0 - all.success_rate as f64 / 100.0))
        .round()
        .max(0.0) as u64;
    let days = if from_date == date {
        vec![json!({
            "date": date_text,
            "calls": all.total_requests,
            "tokens": all.real_total_tokens,
            "cost": all.total_cost.parse::<f64>().unwrap_or(0.0),
        })]
    } else {
        let daily = db
            .get_daily_trends(Some(start), Some(end), None, None, None)
            .map_err(|error| error.to_string())?;
        daily
            .into_iter()
            .filter(|day| !day.date.is_empty())
            .map(|day| {
                json!({
                    "date": day.date,
                    "calls": day.request_count,
                    "tokens": day.total_tokens,
                    "cost": day.total_cost.parse::<f64>().unwrap_or(0.0),
                })
            })
            .collect()
    };
    let days_before = date
        .checked_sub_signed(Duration::days(1))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_else(|| date_text.clone());
    Ok(json!({
        "from": from_date.format("%Y-%m-%d").to_string(),
        "date": date_text,
        "today": today.format("%Y-%m-%d").to_string(),
        "calls": all.total_requests,
        "errors": errors,
        "input": all.total_input_tokens,
        "output": all.total_output_tokens,
        "cacheRead": all.total_cache_read_tokens,
        "cacheWrite": all.total_cache_creation_tokens,
        "reasoning": 0,
        "cost": all.total_cost.parse::<f64>().unwrap_or(0.0),
        "unpriced": 0,
        "cacheUnknown": 0,
        "agents": agents,
        "days": days,
        "icons": {},
        "currency": "USD",
        "rate": 0,
        "daysBefore": days_before,
    }))
}

fn agent_menu_actions(extensions: &PackageExtensions) -> Vec<MagpieAgentMenuAction> {
    extensions
        .actions
        .iter()
        .filter(|action| action.menu == ActionMenu::Agent)
        .map(|action| MagpieAgentMenuAction {
            id: action.id.clone(),
            title: action.title.clone(),
            titles: action.titles.clone(),
        })
        .collect()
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
            permissions: Vec::new(),
            middleware: None,
            hooks: None,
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
            permissions: Vec::new(),
            middleware: None,
            hooks: None,
            agent: None,
            privacy_models: None,
            privacy_rules: None,
        };
        let actions = provider_menu_actions(&extensions);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].id, "provider-action");
        let agent_actions = agent_menu_actions(&extensions);
        assert_eq!(agent_actions.len(), 1);
        assert_eq!(agent_actions[0].id, "agent-action");
    }
}
