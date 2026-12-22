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
    time::{Duration, Instant},
};
use tauri::Manager;
use tokio::sync::Mutex;

const MAX_MAGPIE_HTML_BYTES: u64 = 2 * 1024 * 1024;
const MAX_MAGPIE_PAGE_OPTIONS_BYTES: usize = 64 * 1024;
const MAX_MAGPIE_SERVICE_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_MAGPIE_SERVICE_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_MAGPIE_SERVICE_HEADERS: usize = 64;
const MAX_MAGPIE_SERVICE_HEADER_BYTES: usize = 32 * 1024;
const MAX_MAGPIE_NPM_METADATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_MAGPIE_NPM_README_BYTES: usize = 96 * 1024;
static MAGPIE_PAGE_OPTIONS_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));
static MAGPIE_PAGE_PACKAGE_OPENS: LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Instant>>,
> = LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpiePreparedPagePlugin {
    pub plugin_id: String,
    pub extensions: PackageExtensions,
    /// A frontend cache key so updating a package reloads its page iframe.
    pub content_sha256: String,
    /// Resolved package icon file, if the page declares one.
    pub page_icon_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieNpmPackageDetails {
    pub name: String,
    pub version: Option<String>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub repository: Option<String>,
    pub publisher: Option<String>,
    pub readme: Option<String>,
    pub readme_truncated: bool,
}

/// Read bounded public npm metadata using CC Switch's proxy-aware client.
/// This never resolves or executes a package dependency.
#[tauri::command]
pub async fn get_magpie_npm_package_details(
    package_name: String,
) -> Result<MagpieNpmPackageDetails, String> {
    if !valid_npm_package_name(&package_name) {
        return Err("Magpie Page openPlugin needs a valid npm package name".into());
    }
    let encoded_name =
        url::form_urlencoded::byte_serialize(package_name.as_bytes()).collect::<String>();
    let url = format!("https://registry.npmjs.org/{encoded_name}");
    let client = crate::proxy::http_client::no_redirect()?;
    let response = tokio::time::timeout(
        Duration::from_secs(12),
        client
            .get(&url)
            .header(
                reqwest::header::ACCEPT,
                "application/vnd.npm.install-v1+json",
            )
            .send(),
    )
    .await
    .map_err(|_| "npm package metadata request timed out".to_owned())?
    .map_err(|_| "npm package metadata is unavailable".to_owned())?;
    if response.url().scheme() != "https" || response.url().host_str() != Some("registry.npmjs.org")
    {
        return Err("npm package metadata response used an unexpected host".into());
    }
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("npm package was not found".into());
    }
    if !response.status().is_success() {
        return Err("npm package metadata is unavailable".into());
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_MAGPIE_NPM_METADATA_BYTES as u64)
    {
        return Err("npm package metadata exceeds the 4 MiB limit".into());
    }
    let body = tokio::time::timeout(Duration::from_secs(12), async move {
        let mut response = response;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| "npm package metadata is unavailable".to_owned())?
        {
            if body.len().saturating_add(chunk.len()) > MAX_MAGPIE_NPM_METADATA_BYTES {
                return Err("npm package metadata exceeds the 4 MiB limit".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        Ok::<_, String>(body)
    })
    .await
    .map_err(|_| "npm package metadata request timed out".to_owned())??;
    let metadata: Value =
        serde_json::from_slice(&body).map_err(|_| "npm package metadata is invalid".to_owned())?;
    let latest = metadata
        .get("dist-tags")
        .and_then(|tags| tags.get("latest"))
        .and_then(Value::as_str)
        .filter(|version| semver::Version::parse(version).is_ok());
    let version = latest.and_then(|version| {
        metadata
            .get("versions")
            .and_then(|versions| versions.get(version))
    });
    let repository = |value: Option<&Value>| {
        value
            .and_then(|value| {
                value
                    .as_str()
                    .or_else(|| value.get("url").and_then(Value::as_str))
            })
            .map(str::to_owned)
    };
    let readme = metadata.get("readme").and_then(Value::as_str);
    let readme_truncated = readme.is_some_and(|text| text.len() > MAX_MAGPIE_NPM_README_BYTES);
    Ok(MagpieNpmPackageDetails {
        name: metadata
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&package_name)
            .to_owned(),
        version: latest.map(str::to_owned),
        description: version
            .and_then(|value| value.get("description"))
            .and_then(Value::as_str)
            .or_else(|| metadata.get("description").and_then(Value::as_str))
            .map(str::to_owned),
        license: version
            .and_then(|value| value.get("license"))
            .and_then(Value::as_str)
            .or_else(|| metadata.get("license").and_then(Value::as_str))
            .map(str::to_owned),
        homepage: version
            .and_then(|value| value.get("homepage"))
            .and_then(Value::as_str)
            .or_else(|| metadata.get("homepage").and_then(Value::as_str))
            .map(str::to_owned),
        repository: repository(version.and_then(|value| value.get("repository")))
            .or_else(|| repository(metadata.get("repository"))),
        publisher: version
            .and_then(|value| value.get("_npmUser"))
            .and_then(|value| value.get("name"))
            .and_then(Value::as_str)
            .or_else(|| {
                metadata
                    .get("maintainers")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                    .and_then(|item| item.get("name"))
                    .and_then(Value::as_str)
            })
            .map(str::to_owned),
        readme: readme.map(|text| text.chars().take(MAX_MAGPIE_NPM_README_BYTES).collect()),
        readme_truncated,
    })
}

/// Enumerates already-prepared, enabled Page packages without installing npm
/// dependencies or executing package-manager scripts. This is used while
/// mounting Page panels during normal navigation.
#[tauri::command]
pub async fn list_prepared_magpie_page_plugins(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<MagpiePreparedPagePlugin>, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let mut result = Vec::new();
    for (plugin_id, plugin) in registry.plugins {
        if !plugin.enabled
            || !plugin.granted_permissions.process_execution
            || !plugin
                .bundle
                .manifest
                .capabilities
                .contains(&ProviderPluginCapability::Page)
        {
            continue;
        }
        let Some(package) = plugin
            .bundle
            .manifest
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.package.as_ref())
        else {
            continue;
        };
        // A package missing from the prepared store remains absent until the
        // user explicitly runs the discovery/install action in Provider Plugins.
        let Ok(root) = package_root(&plugin_id, &package.source) else {
            continue;
        };
        let Ok(extensions) = crate::proxy::magpie_extensions::read_package_extensions(&root) else {
            continue;
        };
        if extensions.page.is_some() || !extensions.panels.is_empty() {
            let page_icon_path = extensions
                .page
                .as_ref()
                .and_then(|page| page.icon.as_ref())
                .map(|icon| icon.resolved.to_string_lossy().into_owned());
            result.push(MagpiePreparedPagePlugin {
                plugin_id,
                extensions,
                content_sha256: plugin.content_sha256,
                page_icon_path,
            });
        }
    }
    result.sort_by(|left, right| left.plugin_id.cmp(&right.plugin_id));
    Ok(result)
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

fn page_options(plugin: &InstalledProviderPlugin) -> Result<Value, String> {
    let options = plugin
        .settings_config
        .get("magpiePageOptions")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let bytes = serde_json::to_vec(&options).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_MAGPIE_PAGE_OPTIONS_BYTES {
        return Err("Magpie page options exceed the 64 KiB limit".into());
    }
    Ok(options)
}

fn valid_npm_package_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 214 || name.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return false;
    }
    let valid_part = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part.len() <= 214
            && part.bytes().all(|byte| {
                byte.is_ascii_lowercase()
                    || byte.is_ascii_digit()
                    || matches!(byte, b'.' | b'_' | b'-' | b'~')
            })
    };
    if let Some(scoped) = name.strip_prefix('@') {
        let Some((scope, package)) = scoped.split_once('/') else {
            return false;
        };
        !scope.contains('/') && !package.contains('/') && valid_part(scope) && valid_part(package)
    } else {
        !name.contains('/') && valid_part(name)
    }
}

fn allow_page_open_plugin(plugin_id: &str) -> Result<(), String> {
    let mut opens = MAGPIE_PAGE_PACKAGE_OPENS
        .lock()
        .map_err(|_| "Magpie Page action limit is unavailable".to_owned())?;
    let now = Instant::now();
    if opens
        .get(plugin_id)
        .is_some_and(|previous| now.duration_since(*previous) < Duration::from_millis(1500))
    {
        return Err("Magpie Page can open one plugin sheet every 1.5 seconds".into());
    }
    if opens.len() >= 256 {
        if let Some(oldest) = opens
            .iter()
            .min_by_key(|(_, opened)| **opened)
            .map(|(plugin, _)| plugin.clone())
        {
            opens.remove(&oldest);
        }
    }
    opens.insert(plugin_id.to_owned(), now);
    Ok(())
}

fn saved_page_options(state: &AppState, plugin_id: &str) -> Result<Value, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(plugin_id)
        .ok_or_else(|| "Magpie page plugin was removed".to_owned())?;
    page_options(plugin)
}

fn page_service_port(
    extensions: &PackageExtensions,
    options: &Value,
) -> Result<Option<u16>, String> {
    if !extensions.has_host_entry {
        return Ok(None);
    }
    let Some(service) = extensions
        .page
        .as_ref()
        .and_then(|page| page.service.as_ref())
    else {
        return Ok(None);
    };
    Ok(Some(select_page_service_port(
        service.port,
        service.option.as_deref(),
        options,
    )))
}

fn select_page_service_port(default_port: u16, option: Option<&str>, settings: &Value) -> u16 {
    option
        .and_then(|key| settings.get(key))
        .and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
        })
        .filter(|port| (1..=u16::MAX as u64).contains(port))
        .map(|port| port as u16)
        .unwrap_or(default_port)
}

fn validate_page_service_url(raw: &str, port: u16) -> Result<reqwest::Url, String> {
    let url =
        reqwest::Url::parse(raw).map_err(|_| "Magpie page service URL is invalid".to_owned())?;
    let loopback = url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("127.0.0.1")
            || host.eq_ignore_ascii_case("::1")
            || host.eq_ignore_ascii_case("[::1]")
    });
    if url.scheme() != "http"
        || !loopback
        || url.port_or_known_default() != Some(port)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("Magpie page service requests must stay on the declared loopback port".into());
    }
    Ok(url)
}

async fn start_page_service_host(
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
) -> Result<(), String> {
    crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
        .host_for(plugin_id, plugin)
        .await
        .map(|_| ())
        .map_err(|error| format!("Could not start the Magpie page service host: {error}"))
}

async fn proxy_page_service_request(
    state: &AppState,
    plugin_id: &str,
    plugin: &InstalledProviderPlugin,
    extensions: &PackageExtensions,
    params: &Value,
) -> Result<Value, String> {
    let options = saved_page_options(state, plugin_id)?;
    let port = page_service_port(extensions, &options)?
        .ok_or_else(|| "Magpie Page did not declare a local service".to_owned())?;
    let raw_url = params
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| "Magpie page service request needs a URL".to_owned())?;
    if raw_url.len() > 8192 {
        return Err("Magpie page service URL exceeds 8 KiB".into());
    }
    let url = validate_page_service_url(raw_url, port)?;
    let method_text = params
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("GET");
    if method_text.len() > 16 {
        return Err("Magpie page service method is too long".into());
    }
    let method = reqwest::Method::from_bytes(method_text.as_bytes())
        .map_err(|_| "Magpie page service method is invalid".to_owned())?;
    if !matches!(
        method.as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
    ) {
        return Err("Magpie page service method is not allowed".into());
    }
    let encoded_body = params
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if encoded_body.len()
        > MAX_MAGPIE_SERVICE_REQUEST_BYTES
            .saturating_mul(4)
            .div_ceil(3)
            + 4
    {
        return Err("Magpie page service request exceeds 2 MiB".into());
    }
    let body = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded_body)
        .map_err(|_| "Magpie page service body is not valid base64".to_owned())?;
    if body.len() > MAX_MAGPIE_SERVICE_REQUEST_BYTES {
        return Err("Magpie page service request exceeds 2 MiB".into());
    }

    let headers = params
        .get("headers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if headers.len() > MAX_MAGPIE_SERVICE_HEADERS {
        return Err("Magpie page service request has too many headers".into());
    }
    let mut request_headers = reqwest::header::HeaderMap::new();
    let mut header_bytes = 0usize;
    for (name, value) in headers {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "Magpie page service request has an invalid header name".to_owned())?;
        if matches!(
            name.as_str(),
            "host" | "content-length" | "connection" | "transfer-encoding" | "cookie"
        ) {
            continue;
        }
        let value = value
            .as_str()
            .ok_or_else(|| "Magpie page service header values must be strings".to_owned())?;
        header_bytes = header_bytes.saturating_add(name.as_str().len() + value.len());
        if header_bytes > MAX_MAGPIE_SERVICE_HEADER_BYTES {
            return Err("Magpie page service request headers exceed 32 KiB".into());
        }
        request_headers.insert(
            name,
            reqwest::header::HeaderValue::from_str(value).map_err(|_| {
                "Magpie page service request has an invalid header value".to_owned()
            })?,
        );
    }

    // Starting the already approved package host gives Magpie's main entry
    // point the opportunity to bind its declared 127.0.0.1 service. Requests
    // below are separately pinned to the manifest's exact loopback port.
    start_page_service_host(plugin_id, plugin).await?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(2))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|_| "Could not create a bounded Magpie page service client".to_owned())?;
    let response = client
        .request(method, url)
        .headers(request_headers)
        .body(body)
        .send()
        .await
        .map_err(|_| "Magpie page service request failed".to_owned())?;
    let status = response.status().as_u16();
    let response_headers = response
        .headers()
        .iter()
        .filter(|(name, _)| {
            !matches!(
                name.as_str(),
                "set-cookie"
                    | "www-authenticate"
                    | "proxy-authenticate"
                    | "connection"
                    | "transfer-encoding"
                    | "content-length"
            )
        })
        .take(MAX_MAGPIE_SERVICE_HEADERS)
        .filter_map(|(name, value)| {
            value
                .to_str()
                .ok()
                .map(|value| (name.as_str().to_owned(), Value::String(value.to_owned())))
        })
        .collect::<serde_json::Map<String, Value>>();
    let mut stream = response.bytes_stream();
    let mut response_body = Vec::new();
    use futures::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| "Magpie page service response failed".to_owned())?;
        if response_body.len().saturating_add(chunk.len()) > MAX_MAGPIE_SERVICE_RESPONSE_BYTES {
            return Err("Magpie page service response exceeds 4 MiB".into());
        }
        response_body.extend_from_slice(&chunk);
    }
    Ok(json!({
        "status": status,
        "headers": response_headers,
        "body": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, response_body),
    }))
}

/// A single, permission-checked bridge endpoint for the sandboxed Magpie
/// Page. It deliberately exposes only the supported options and read APIs.
#[tauri::command]
pub async fn magpie_page_call(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    plugin_id: String,
    method: String,
    params: Value,
) -> Result<Value, String> {
    let (plugin, _root, extensions) = load_enabled_page_package(state.inner(), &plugin_id)?;
    match method.as_str() {
        "hello" => {
            let options = saved_page_options(state.inner(), &plugin_id)?;
            let service_url = match page_service_port(&extensions, &options)? {
                Some(port) => {
                    start_page_service_host(&plugin_id, &plugin).await?;
                    format!("http://127.0.0.1:{port}/")
                }
                None => String::new(),
            };
            Ok(json!({
                "context": {},
                "service": service_url,
                "visible": true,
                "dark": false,
                "lang": crate::tray::tray_language(),
                "tokens": {},
                "wall": false,
            }))
        }
        "options.get" => page_options(&plugin),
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
            load_enabled_page_package(state.inner(), &plugin_id)?;
            let mut registry = state
                .db
                .get_provider_plugin_registry()
                .map_err(|error| error.to_string())?;
            let current = registry
                .plugins
                .get_mut(&plugin_id)
                .filter(|plugin| plugin.enabled && plugin.granted_permissions.process_execution)
                .ok_or_else(|| {
                    "Magpie page plugin was removed or disabled while saving options".to_owned()
                })?;
            current.settings_config["magpiePageOptions"] = options.clone();
            state
                .db
                .set_provider_plugin_registry(&registry)
                .map_err(|error| error.to_string())?;
            let runtime = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
            runtime.invalidate(&plugin_id);
            runtime.activate(
                &plugin_id,
                registry.plugins[&plugin_id].content_sha256.clone(),
            );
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
        "service.fetch" => {
            proxy_page_service_request(state.inner(), &plugin_id, &plugin, &extensions, &params)
                .await
        }
        "plugin.open" => {
            let name = params
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| "Magpie Page openPlugin needs a package name".to_owned())?;
            if !valid_npm_package_name(name) {
                return Err("Magpie Page openPlugin needs a valid npm package name".into());
            }
            allow_page_open_plugin(&plugin_id)?;
            let url = format!("https://www.npmjs.com/package/{name}");
            crate::host_open::open_url(&app, &url)
                .map_err(|_| "Could not open the npm package page".to_owned())?;
            Ok(json!({"opened": true}))
        }
        "image.copy" | "image.save" => {
            crate::commands::magpie_page_image::handle(app.clone(), &method, &params)
                .await?
                .ok_or_else(|| "Magpie page image operation is unavailable".to_owned())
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
    fn page_service_option_uses_only_a_valid_declared_port() {
        let settings = json!({"servicePort": "4123", "badPort": 70000});
        assert_eq!(
            select_page_service_port(3477, Some("servicePort"), &settings),
            4123
        );
        assert_eq!(
            select_page_service_port(3477, Some("badPort"), &settings),
            3477
        );
        assert_eq!(select_page_service_port(3477, None, &settings), 3477);
    }

    #[test]
    fn page_service_urls_are_pinned_to_the_declared_loopback_port() {
        assert!(validate_page_service_url("http://127.0.0.1:3477/api", 3477).is_ok());
        assert!(validate_page_service_url("http://127.0.0.1:3478/api", 3477).is_err());
        assert!(validate_page_service_url("https://127.0.0.1:3477/api", 3477).is_err());
        assert!(validate_page_service_url("http://example.test:3477/api", 3477).is_err());
        assert!(validate_page_service_url("http://user@127.0.0.1:3477/api", 3477).is_err());
    }

    #[test]
    fn npm_package_names_are_bounded_and_cannot_inject_an_external_url() {
        assert!(valid_npm_package_name("package"));
        assert!(valid_npm_package_name("@scope/package-name"));
        assert!(!valid_npm_package_name("@scope"));
        assert!(!valid_npm_package_name("@scope/package/extra"));
        assert!(!valid_npm_package_name("../../outside"));
        assert!(!valid_npm_package_name("https://example.test"));
        assert!(!valid_npm_package_name("Uppercase"));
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
