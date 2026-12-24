use crate::{
    app_config::{AppType, McpApps, McpServer},
    provider::Provider,
    proxy::provider_plugins::{
        ProviderPluginBundle, ProviderPluginCapability, ProviderPluginError, ProviderPluginRegistry,
    },
    services::provider::ProviderService,
    store::AppState,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPluginMagpieExtensionsDiscovery {
    pub plugin_id: String,
    pub enabled: bool,
    /// `discovered`, `noMagpieExtensions`, `noPackage`, `notPrepared`,
    /// `permissionRequired`, or `invalidManifest`. This reports metadata only
    /// and grants no runtime.
    pub status: String,
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub extensions: Option<crate::proxy::magpie_extensions::PackageExtensions>,
    pub message: Option<String>,
}

fn npm_package_name(source: &str) -> Option<&str> {
    let version_separator = source.rfind('@')?;
    let package_name = source.get(..version_separator)?;
    if package_name.is_empty() || (package_name.starts_with('@') && !package_name.contains('/')) {
        None
    } else {
        Some(package_name)
    }
}

fn valid_managed_plugin_id(plugin_id: &str) -> bool {
    Path::new(plugin_id).components().count() == 1
        && plugin_id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
        && plugin_id
            .as_bytes()
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase())
}

fn installed_package_directory(plugin_id: &str, source: &str) -> Result<PathBuf, String> {
    if !valid_managed_plugin_id(plugin_id) {
        return Err("The installed plugin identifier is invalid".to_owned());
    }
    if Path::new(source).is_absolute() {
        let selected = PathBuf::from(source)
            .canonicalize()
            .map_err(|_| "The selected local package path is unavailable".to_owned())?;
        if selected.is_dir() {
            return Ok(selected);
        }
        if selected.is_file() {
            return selected
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| "The selected package file has no parent directory".to_owned());
        }
        return Err("The selected local package path is not a file or directory".to_owned());
    }
    if !crate::proxy::provider_plugin_packages::valid_package_source(source) {
        return Err("The installed package source is invalid".to_owned());
    }
    let package_name = npm_package_name(source)
        .ok_or_else(|| "The installed npm package name is invalid".to_owned())?;
    let app_dir = crate::config::get_app_config_dir();
    let plugins_root = app_dir.join("provider-plugins");
    let plugin_root = plugins_root.join(plugin_id);
    let node_modules = plugin_root.join("npm").join("node_modules");
    let plugins_root = plugins_root
        .canonicalize()
        .map_err(|_| "The plugin installation directory is unavailable".to_owned())?;
    let plugin_root = plugin_root
        .canonicalize()
        .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
    if !plugin_root.starts_with(&plugins_root) {
        return Err("The plugin installation path escapes its managed directory".to_owned());
    }
    let node_modules = node_modules
        .canonicalize()
        .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
    if !node_modules.starts_with(&plugin_root) {
        return Err("The package installation path escapes its plugin directory".to_owned());
    }
    let target = node_modules.join(package_name);
    let target = target
        .canonicalize()
        .map_err(|_| "The package has not been prepared by its runtime".to_owned())?;
    if !target.starts_with(&node_modules) || !target.is_dir() {
        return Err("The installed package path is invalid".to_owned());
    }
    Ok(target)
}

fn discovery_error_message(error: crate::proxy::magpie_extensions::MagpieExtensionError) -> String {
    use crate::proxy::magpie_extensions::MagpieExtensionError;
    match error {
        MagpieExtensionError::ManifestTooLarge => {
            "package.json exceeds the manifest size limit".to_owned()
        }
        MagpieExtensionError::ReadManifest(_) => "package.json could not be read".to_owned(),
        MagpieExtensionError::InvalidJson(_) => "package.json is not valid JSON".to_owned(),
        MagpieExtensionError::InvalidPackageDirectory(_) => {
            "The package directory is unavailable".to_owned()
        }
        MagpieExtensionError::InvalidDescriptor { field, reason } => {
            format!("{field}: {reason}")
        }
        MagpieExtensionError::InvalidPackageFile(path) => {
            format!("Package file is missing or outside the package: {path}")
        }
    }
}

/// Inspect a package manifest for Magpie extension descriptors. When the
/// process-execution permission is already granted, this may run the approved
/// package installer to materialize an npm package. It never starts the
/// Provider host or imports the package entry point.
#[tauri::command]
pub async fn discover_provider_plugin_magpie_extensions(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<ProviderPluginMagpieExtensionsDiscovery, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let Some(plugin) = registry.plugins.get(&id) else {
        return Err("Provider plugin is not installed".to_owned());
    };
    if !valid_managed_plugin_id(&id) {
        return Err("The installed plugin identifier is invalid".to_owned());
    }
    let Some(package) = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
    else {
        return Ok(ProviderPluginMagpieExtensionsDiscovery {
            plugin_id: id,
            enabled: plugin.enabled,
            status: "noPackage".to_owned(),
            package_name: None,
            package_version: None,
            extensions: None,
            message: Some("This installation has no package directory to inspect".to_owned()),
        });
    };
    if !plugin.granted_permissions.process_execution {
        return Ok(ProviderPluginMagpieExtensionsDiscovery {
            plugin_id: id,
            enabled: plugin.enabled,
            status: "permissionRequired".to_owned(),
            package_name: None,
            package_version: None,
            extensions: None,
            message: Some(
                "Approve this plugin's process-execution permission before preparing its package"
                    .to_owned(),
            ),
        });
    }
    if let Err(error) = crate::proxy::provider_plugin_packages::prepare_package(&id, plugin).await {
        return Ok(ProviderPluginMagpieExtensionsDiscovery {
            plugin_id: id,
            enabled: plugin.enabled,
            status: "notPrepared".to_owned(),
            package_name: None,
            package_version: None,
            extensions: None,
            message: Some(format!("Package preparation failed: {error}")),
        });
    }
    let package_dir = match installed_package_directory(&id, &package.source) {
        Ok(path) => path,
        Err(message) => {
            return Ok(ProviderPluginMagpieExtensionsDiscovery {
                plugin_id: id,
                enabled: plugin.enabled,
                status: "notPrepared".to_owned(),
                package_name: None,
                package_version: None,
                extensions: None,
                message: Some(message),
            });
        }
    };
    let extensions = match crate::proxy::magpie_extensions::read_package_extensions(&package_dir) {
        Ok(extensions) => extensions,
        Err(error) => {
            return Ok(ProviderPluginMagpieExtensionsDiscovery {
                plugin_id: id,
                enabled: plugin.enabled,
                status: "invalidManifest".to_owned(),
                package_name: None,
                package_version: None,
                extensions: None,
                message: Some(discovery_error_message(error)),
            });
        }
    };
    let has_extensions = extensions.page.is_some()
        || !extensions.panels.is_empty()
        || !extensions.actions.is_empty()
        || extensions.agent.is_some()
        || extensions.middleware.is_some()
        || extensions.hooks.is_some()
        || extensions.privacy_models.is_some()
        || extensions.privacy_rules.is_some();
    Ok(ProviderPluginMagpieExtensionsDiscovery {
        plugin_id: id,
        enabled: plugin.enabled,
        status: if has_extensions {
            "discovered".to_owned()
        } else {
            "noMagpieExtensions".to_owned()
        },
        package_name: extensions.package_name.clone(),
        package_version: extensions.package_version.clone(),
        extensions: Some(extensions),
        message: None,
    })
}

/// Expose enabled Magpie/OpenCode package tools to one client through the authenticated local MCP gateway.
#[tauri::command]
pub async fn set_plugin_tools_mcp_for_app(
    state: tauri::State<'_, AppState>,
    app: String,
    enabled: bool,
) -> Result<(), String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    if matches!(app_type, AppType::ClaudeDesktop | AppType::OpenClaw) {
        return Err("This client does not support managed MCP servers".into());
    }
    let servers = crate::services::mcp::McpService::get_all_servers(state.inner())
        .map_err(|error| error.to_string())?;
    let managed_id = plugin_tools_mcp_id(&app_type);
    let existing = servers.get(&managed_id).cloned();
    let legacy = servers.get("cc-switch-magpie-plugin-tools").cloned();
    if enabled {
        let registry = state
            .db
            .get_provider_plugin_registry()
            .map_err(|error| error.to_string())?;
        if !registry.plugins.values().any(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .capabilities
                    .contains(&ProviderPluginCapability::Tools)
                && plugin
                    .bundle
                    .manifest
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.package.is_some())
        }) {
            return Err(
                "Install and enable a Magpie/OpenCode package that provides tools first".into(),
            );
        }
    }
    if enabled {
        let status = state.proxy_service.get_status().await?;
        let (address, port) = if status.running {
            (status.address, status.port)
        } else {
            let started = state.proxy_service.start().await?;
            (started.address, started.port)
        };
        if address
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| !ip.is_unspecified() && !crate::proxy::gateway_auth::is_loopback_ip(ip))
        {
            return Err("Managed plugin-tools MCP requires a loopback-bound gateway. For LAN clients add the URL manually with a scoped gateway key.".into());
        }
        let host = match address.parse::<std::net::IpAddr>() {
            Ok(std::net::IpAddr::V6(ip)) if ip.is_unspecified() => "[::1]".to_string(),
            Ok(std::net::IpAddr::V6(ip)) => format!("[{ip}]"),
            Ok(ip) if ip.is_unspecified() => "127.0.0.1".to_string(),
            _ => address,
        };
        let server_config = serde_json::json!({
            "type": "http",
            "url": format!("http://{host}:{port}/mcp/cc-switch/plugin-tools/{}", app_type.as_str())
        });
        let apps = McpApps::only(&app_type);
        crate::services::mcp::McpService::upsert_server(
            state.inner(),
            McpServer {
            id: managed_id.clone(),
            name: format!("CC Switch Magpie Plugin Tools ({})", app_type.as_str()),
            server: server_config,
            apps,
            description: Some("Tools exported by enabled Magpie/OpenCode plugins".into()),
            homepage: None,
            docs: Some("https://github.com/hexsen929/cc-switch/blob/feat/magpie-inspired/docs/provider-plugin-rpc-api.md".into()),
            tags: vec!["plugin-tools".into(), "magpie".into()],
            },
        )
        .map_err(|error| error.to_string())?;
    } else if existing.is_some() {
        crate::services::mcp::McpService::delete_server(state.inner(), &managed_id)
            .map_err(|error| error.to_string())?;
    }

    // Older CC Switch versions used one MCP record for every app. Preserve
    // its other app assignments while moving this app to its scoped URL.
    if let Some(mut legacy) = legacy {
        if legacy.apps.is_enabled_for(&app_type) {
            legacy.apps.set_enabled_for(&app_type, false);
            if legacy.apps.is_empty() {
                crate::services::mcp::McpService::delete_server(
                    state.inner(),
                    "cc-switch-magpie-plugin-tools",
                )
                .map_err(|error| error.to_string())?;
            } else {
                crate::services::mcp::McpService::upsert_server(state.inner(), legacy)
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    Ok(())
}

fn plugin_tools_mcp_id(app: &AppType) -> String {
    format!("cc-switch-magpie-plugin-tools-{}", app.as_str())
}

#[tauri::command]
pub async fn bind_provider_to_gateway_plugin(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: Option<String>,
    permissions_confirmed: bool,
) -> Result<(), String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    if plugin_id.is_some() && crate::proxy::providers::get_adapter(&app_type).is_none() {
        return Err("This app does not support proxy Provider plugins yet".into());
    }
    let mut provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if let Some(id) = plugin_id.as_deref() {
        let registry = state
            .db
            .get_provider_plugin_registry()
            .map_err(|error| error.to_string())?;
        let plugin = registry
            .plugins
            .get(id)
            .filter(|plugin| plugin.enabled)
            .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
        if !plugin
            .bundle
            .manifest
            .capabilities
            .contains(&ProviderPluginCapability::Transport)
        {
            return Err("Provider plugin does not provide transport".into());
        }
        if plugin.granted_permissions.network_origins.is_empty() {
            return Err("Approve at least one network origin before binding this plugin".into());
        }
        if (plugin.granted_permissions.request_data_access
            || !plugin.granted_permissions.secret_scopes.is_empty())
            && !permissions_confirmed
        {
            return Err(
                "Review and approve this plugin's access to the selected Provider settings".into(),
            );
        }
    }
    let mut granted_secret_scopes = std::collections::BTreeSet::new();
    if let Some(id) = plugin_id.as_deref() {
        if permissions_confirmed {
            let registry = state
                .db
                .get_provider_plugin_registry()
                .map_err(|error| error.to_string())?;
            if let Some(plugin) = registry.plugins.get(id) {
                granted_secret_scopes = plugin.granted_permissions.secret_scopes.clone();
            }
        }
    }
    let mut meta = provider.meta.take().unwrap_or_default();
    meta.gateway_plugin_id = plugin_id;
    meta.gateway_plugin_secret_scopes = granted_secret_scopes;
    meta.gateway_plugin_request_data_granted =
        meta.gateway_plugin_id.is_some() && permissions_confirmed;
    provider.meta = Some(meta);
    state
        .db
        .save_provider(&app_type, &provider)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn create_provider_plugin_card(
    state: tauri::State<'_, AppState>,
    app: String,
    plugin_id: String,
    mut account_settings: serde_json::Value,
    permissions_confirmed: bool,
) -> Result<String, String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    if crate::proxy::providers::get_adapter(&app_type).is_none() {
        return Err("This app does not support proxy Provider plugins yet".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    if !plugin
        .bundle
        .manifest
        .capabilities
        .contains(&ProviderPluginCapability::Transport)
    {
        return Err("Provider plugin does not provide transport".into());
    }
    if plugin.granted_permissions.network_origins.is_empty() {
        return Err("Approve at least one network origin before creating this plugin card".into());
    }
    if !account_settings.is_object() {
        return Err("Provider plugin account settings must be a JSON object".into());
    }
    if !plugin.granted_permissions.secret_scopes.is_empty() && !permissions_confirmed {
        return Err("Review and approve the plugin's access to these account settings".into());
    }
    let provider_id = format!("plugin-{plugin_id}-{}", uuid::Uuid::new_v4().simple());
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some())
    {
        account_settings["pluginAccountId"] = serde_json::Value::String(provider_id.clone());
    }
    let mut provider = Provider::with_id(
        provider_id.clone(),
        plugin.bundle.manifest.name.clone(),
        account_settings,
        None,
    );
    if let Some(provider_id) = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .and_then(|package| package.provider_id.as_ref())
    {
        provider.settings_config["pluginProviderId"] =
            serde_json::Value::String(provider_id.clone());
    }
    provider.settings_config["pluginCapabilities"] =
        serde_json::to_value(&plugin.bundle.manifest.capabilities)
            .map_err(|error| error.to_string())?;
    let mut meta = provider.meta.take().unwrap_or_default();
    meta.gateway_plugin_id = Some(plugin_id);
    meta.gateway_plugin_secret_scopes = if permissions_confirmed {
        plugin.granted_permissions.secret_scopes.clone()
    } else {
        std::collections::BTreeSet::new()
    };
    meta.gateway_plugin_request_data_granted =
        permissions_confirmed && plugin.granted_permissions.request_data_access;
    provider.meta = Some(meta);
    ProviderService::add_from_editor(state.inner(), app_type, provider, false, None)
        .map_err(|error| error.to_string())?;
    Ok(provider_id)
}

#[tauri::command]
pub async fn save_provider_plugin_account_settings(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
    account_settings: serde_json::Value,
    permissions_confirmed: bool,
) -> Result<(), String> {
    if !account_settings.is_object() {
        return Err("Provider plugin account settings must be a JSON object".into());
    }
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    let package_runtime = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some());
    if package_runtime {
        return Err("OpenCode package credentials are stored by the private plugin runtime".into());
    }
    if !plugin
        .bundle
        .manifest
        .permissions
        .secret_scopes
        .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts)
        || !plugin
            .granted_permissions
            .secret_scopes
            .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts)
        || !permissions_confirmed
    {
        return Err("Approve the plugin-owned account credential permission before saving".into());
    }
    let mut provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    if !provider.meta.as_ref().is_some_and(|meta| {
        meta.gateway_plugin_secret_scopes
            .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts)
    }) {
        return Err("This Provider card has not granted plugin account access".into());
    }
    provider.settings_config = account_settings;
    state
        .db
        .save_provider(&app_type, &provider)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn bind_provider_plugin_account(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
    plugin_provider_id: String,
    plugin_account_id: Option<String>,
    plugin_options: Option<serde_json::Value>,
) -> Result<(), String> {
    if plugin_provider_id.trim().is_empty()
        || plugin_provider_id.len() > 128
        || plugin_provider_id.chars().any(char::is_control)
    {
        return Err("OpenCode Provider id is invalid".into());
    }
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_none_or(|runtime| runtime.package.is_none())
    {
        return Err("OpenCode Provider account selection requires a package runtime".into());
    }
    let mut provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider card not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    let host = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
        .host_for(&plugin_id, plugin)
        .await
        .map_err(|error| error.to_string())?;
    let runtime_info = host
        .call("provider.providers", serde_json::json!({}))
        .await
        .map_err(|error| error.to_string())?;
    if !runtime_info
        .get("providers")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|providers| {
            providers.iter().any(|provider| {
                provider.get("id").and_then(serde_json::Value::as_str)
                    == Some(plugin_provider_id.as_str())
            })
        })
    {
        return Err("OpenCode Provider id was not discovered in this package".into());
    }
    let account_id = plugin_account_id.unwrap_or_else(|| provider.id.clone());
    if account_id != provider.id
        && !runtime_provider_accounts_include(&runtime_info, &plugin_provider_id, &account_id)
    {
        return Err("Selected private account is not available for this OpenCode Provider".into());
    }
    let current_options = provider
        .settings_config
        .get("pluginOptions")
        .and_then(serde_json::Value::as_object)
        .and_then(|options| options.get(&plugin_provider_id))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({}));
    let selected_options = plugin_options.unwrap_or(current_options);
    let selected_options =
        normalize_runtime_provider_options(&runtime_info, &plugin_provider_id, selected_options)?;
    provider.settings_config["pluginProviderId"] =
        serde_json::Value::String(plugin_provider_id.clone());
    provider.settings_config["pluginAccountId"] = serde_json::Value::String(account_id);
    if !provider
        .settings_config
        .get("pluginOptions")
        .is_some_and(serde_json::Value::is_object)
    {
        provider.settings_config["pluginOptions"] = serde_json::json!({});
    }
    provider.settings_config["pluginOptions"][&plugin_provider_id] = selected_options;
    provider.settings_config["pluginCapabilities"] =
        serde_json::to_value(&plugin.bundle.manifest.capabilities)
            .map_err(|error| error.to_string())?;
    let manager = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
    manager.invalidate(&plugin_id);
    manager.activate(&plugin_id, plugin.content_sha256.clone());
    state
        .db
        .save_provider(&app_type, &provider)
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn get_provider_plugin_registry(
    state: tauri::State<'_, AppState>,
) -> Result<ProviderPluginRegistry, String> {
    state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn install_provider_plugin(
    state: tauri::State<'_, AppState>,
    bundle: ProviderPluginBundle,
    permissions_confirmed: bool,
) -> Result<ProviderPluginRegistry, String> {
    if (bundle.manifest.permissions.process_execution
        || bundle.manifest.permissions.request_data_access
        || !bundle.manifest.permissions.network_origins.is_empty()
        || !bundle.manifest.permissions.secret_scopes.is_empty())
        && !permissions_confirmed
    {
        return Err("Review and approve this plugin's requested permissions first".into());
    }
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let id = bundle.manifest.id.clone();
    registry
        .install(bundle, false)
        .map_err(|error| error.to_string())?;
    // Install is disabled by default. Permissions are still recorded now so a
    // later enable does not silently reinterpret the manifest.
    registry
        .grant_requested_permissions(&id, permissions_confirmed)
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    Ok(registry)
}

#[tauri::command]
pub async fn set_provider_plugin_enabled(
    state: tauri::State<'_, AppState>,
    id: String,
    enabled: bool,
) -> Result<ProviderPluginRegistry, String> {
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    registry
        .set_enabled(&id, enabled)
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    let manager = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
    if enabled {
        let plugin = registry
            .plugins
            .get(&id)
            .ok_or_else(|| "Provider plugin is not installed".to_owned())?;
        manager.activate(&id, plugin.content_sha256.clone());
    } else {
        manager.invalidate(&id);
        crate::proxy::magpie_privacy_manager::stop_plugin_rule_process(&id).await;
    }
    Ok(registry)
}

/// Explicitly opt one authenticated Magpie/OpenCode account into or out of
/// automatic daily check-ins. The scheduler revalidates this grant, runtime
/// permission, provider capability and account before every vendor call.
#[tauri::command]
pub async fn set_provider_plugin_checkin_account(
    state: tauri::State<'_, AppState>,
    id: String,
    provider: String,
    account: String,
    enabled: bool,
) -> Result<ProviderPluginRegistry, String> {
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get_mut(&id)
        .filter(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| {
                        runtime.package.is_some()
                            && runtime.package.as_ref().is_some_and(|package| {
                                package
                                    .provider_id
                                    .as_deref()
                                    .is_none_or(|id| id == provider)
                            })
                    })
        })
        .ok_or_else(|| {
            "Enabled Magpie Provider package with process permission not found".to_owned()
        })?;
    if provider.trim().is_empty()
        || provider.len() > 128
        || account.trim().is_empty()
        || account.len() > 128
    {
        return Err("Magpie Provider account identifier is invalid".into());
    }
    let accounts = plugin
        .scheduled_checkin_accounts
        .entry(provider)
        .or_default();
    if enabled {
        if accounts.len() >= 256 && !accounts.contains(&account) {
            return Err("Too many Magpie accounts opted into automatic check-in".into());
        }
        accounts.insert(account);
    } else {
        accounts.remove(&account);
        if accounts.is_empty() {
            plugin
                .scheduled_checkin_accounts
                .retain(|_, accounts| !accounts.is_empty());
        }
    }
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    Ok(registry)
}

#[tauri::command]
pub async fn save_provider_plugin_settings(
    state: tauri::State<'_, AppState>,
    id: String,
    settings: serde_json::Value,
) -> Result<ProviderPluginRegistry, String> {
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&id)
        .ok_or_else(|| ProviderPluginError::NotInstalled.to_string())?;
    if !plugin
        .granted_permissions
        .secret_scopes
        .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginSettings)
    {
        return Err("The plugin settings permission has not been approved".into());
    }
    registry
        .set_settings(&id, settings)
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    let manager = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
    manager.invalidate(&id);
    crate::proxy::magpie_privacy_manager::stop_plugin_rule_process(&id).await;
    if registry.plugins[&id].enabled && registry.plugins[&id].granted_permissions.process_execution
    {
        manager.activate(&id, registry.plugins[&id].content_sha256.clone());
    }
    Ok(registry)
}

/// Save Magpie `privacyModels` versions in the same shape as Magpie's
/// `options.models`, without granting the package permission to edit unrelated
/// plugin settings. The selected file paths are chosen explicitly by the user.
#[tauri::command]
pub async fn save_provider_plugin_privacy_models(
    state: tauri::State<'_, AppState>,
    id: String,
    models: serde_json::Value,
) -> Result<ProviderPluginRegistry, String> {
    if !models.is_array() {
        return Err("Magpie privacy models must be a JSON array".into());
    }
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&id)
        .filter(|plugin| {
            plugin.enabled
                && plugin.granted_permissions.process_execution
                && plugin
                    .bundle
                    .manifest
                    .capabilities
                    .contains(&ProviderPluginCapability::Privacy)
                && plugin
                    .bundle
                    .manifest
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.package.is_some())
        })
        .ok_or_else(|| {
            "Enabled Magpie privacy plugin with process permission not found".to_owned()
        })?;
    let previous_settings = plugin.settings_config.clone();
    let package = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .and_then(|runtime| runtime.package.as_ref())
        .ok_or_else(|| "Magpie privacy plugin has no package".to_owned())?;
    let package_dir = installed_package_directory(&id, &package.source)?;
    let extensions = crate::proxy::magpie_extensions::read_package_extensions(&package_dir)
        .map_err(|error| error.to_string())?;
    if extensions.privacy_models.is_none() {
        return Err("The selected package does not declare magpie.privacyModels".into());
    }

    crate::proxy::magpie_privacy_manager::validate_privacy_model_options(
        &serde_json::json!({"models": models}),
    )?;
    let mut settings = plugin.settings_config.clone();
    settings["models"] = models;
    registry
        .set_settings(&id, settings.clone())
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global().invalidate(&id);
    crate::proxy::magpie_privacy_manager::invalidate_changed_plugin_model_processes(
        &id,
        &previous_settings,
        &settings,
    )
    .await;
    if registry.plugins[&id].enabled && registry.plugins[&id].granted_permissions.process_execution
    {
        crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
            .activate(&id, registry.plugins[&id].content_sha256.clone());
    }
    Ok(registry)
}

#[tauri::command]
pub async fn probe_provider_plugin_privacy_model(
    state: tauri::State<'_, AppState>,
    id: String,
    model_id: String,
) -> Result<crate::proxy::magpie_privacy_plugins::MagpiePrivacyHello, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    crate::proxy::magpie_privacy_manager::probe_plugin_privacy_model(&id, &model_id, &registry)
        .await
}

#[tauri::command]
pub async fn update_provider_plugin(
    state: tauri::State<'_, AppState>,
    bundle: ProviderPluginBundle,
    permissions_confirmed: bool,
) -> Result<ProviderPluginRegistry, String> {
    if (bundle.manifest.permissions.process_execution
        || bundle.manifest.permissions.request_data_access
        || !bundle.manifest.permissions.network_origins.is_empty()
        || !bundle.manifest.permissions.secret_scopes.is_empty())
        && !permissions_confirmed
    {
        return Err("Review and approve this plugin's requested permissions first".into());
    }
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let id = bundle.manifest.id.clone();
    registry.update(bundle).map_err(|error| error.to_string())?;
    registry
        .grant_requested_permissions(&id, permissions_confirmed)
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global().invalidate(&id);
    crate::proxy::magpie_privacy_manager::stop_plugin_rule_process(&id).await;
    let manager = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
    if registry.plugins[&id].enabled && registry.plugins[&id].granted_permissions.process_execution
    {
        manager.activate(&id, registry.plugins[&id].content_sha256.clone());
    }
    Ok(registry)
}

#[tauri::command]
pub async fn rollback_provider_plugin(
    state: tauri::State<'_, AppState>,
    id: String,
    permissions_confirmed: bool,
) -> Result<ProviderPluginRegistry, String> {
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    registry
        .rollback(&id, permissions_confirmed)
        .map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    let manager = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global();
    manager.invalidate(&id);
    crate::proxy::magpie_privacy_manager::stop_plugin_rule_process(&id).await;
    if registry.plugins[&id].enabled && registry.plugins[&id].granted_permissions.process_execution
    {
        manager.activate(&id, registry.plugins[&id].content_sha256.clone());
    }
    Ok(registry)
}

#[tauri::command]
pub async fn remove_provider_plugin(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<ProviderPluginRegistry, String> {
    let mut registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    registry.remove(&id).map_err(|error| error.to_string())?;
    state
        .db
        .set_provider_plugin_registry(&registry)
        .map_err(|error| error.to_string())?;
    crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global().invalidate(&id);
    crate::proxy::magpie_privacy_manager::stop_plugin_rule_process(&id).await;
    Ok(registry)
}

#[tauri::command]
pub async fn invoke_provider_plugin_hook(
    state: tauri::State<'_, AppState>,
    id: String,
    capability: ProviderPluginCapability,
    mut input: serde_json::Value,
    app: Option<String>,
    provider_id: Option<String>,
) -> Result<serde_json::Value, String> {
    if !input.is_object() {
        return Err("Provider plugin input must be a JSON object".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| ProviderPluginError::NotInstalled.to_string())?;
    let package_runtime = plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some());
    let selected_provider = match (app.as_deref(), provider_id.as_deref()) {
        (Some(app), Some(provider_id)) => {
            let app_type = AppType::from_str(app).map_err(|error| error.to_string())?;
            let provider = state
                .db
                .get_provider_by_id(provider_id, &app_type)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "Provider not found".to_owned())?;
            if provider
                .meta
                .as_ref()
                .and_then(|meta| meta.gateway_plugin_id.as_deref())
                != Some(id.as_str())
            {
                return Err("Provider card is not bound to this plugin".into());
            }
            input["providerId"] = serde_json::Value::String(provider.id.clone());
            input["providerName"] = serde_json::Value::String(provider.name.clone());
            if package_runtime {
                let runtime_provider = provider
                    .settings_config
                    .get("pluginProviderId")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        "Select an OpenCode Provider for this account card".to_owned()
                    })?;
                input["account"] = provider
                    .settings_config
                    .get("pluginAccountId")
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::String(provider.id.clone()));
                input["provider"] = serde_json::Value::String(runtime_provider.to_owned());
                input["providerOptions"] = provider
                    .settings_config
                    .get("pluginOptions")
                    .and_then(serde_json::Value::as_object)
                    .and_then(|options| options.get(runtime_provider))
                    .filter(|options| options.is_object())
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
            } else {
                let granted_scopes = provider
                    .meta
                    .as_ref()
                    .map(|meta| &meta.gateway_plugin_secret_scopes);
                if plugin.granted_permissions.secret_scopes.contains(
                    &crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts,
                ) && granted_scopes.is_some_and(|scopes| {
                    scopes.contains(
                        &crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts,
                    )
                }) {
                    input["accountCredentials"] = provider.settings_config.clone();
                }
            }
            Some((app_type, provider))
        }
        (None, None) => None,
        _ => return Err("Provider app and card must be supplied together".into()),
    };
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_none_or(|runtime| runtime.package.is_none())
        && plugin
            .granted_permissions
            .secret_scopes
            .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginSettings)
    {
        input["pluginSettings"] = plugin.settings_config.clone();
    }
    let operation = input
        .get("operation")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_owned();
    let result = invoke_plugin_lifecycle(plugin.clone(), capability, input).await?;
    if package_runtime && capability == ProviderPluginCapability::Login {
        if let Some((app_type, mut provider)) = selected_provider.clone() {
            match operation.as_str() {
                "callback" | "apiKey" | "import" | "refresh" => {
                    provider.settings_config["pluginAccountManaged"] = serde_json::Value::Bool(true)
                }
                "logout" => {
                    provider.settings_config["pluginAccountManaged"] =
                        serde_json::Value::Bool(false)
                }
                _ => return Ok(result),
            }
            state
                .db
                .save_provider(&app_type, &provider)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(result)
}

async fn invoke_plugin_lifecycle(
    plugin: crate::proxy::provider_plugins::InstalledProviderPlugin,
    capability: ProviderPluginCapability,
    input: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if plugin.bundle.manifest.runtime.is_some() {
        let method = match capability {
            ProviderPluginCapability::Login => {
                match input.get("operation").and_then(serde_json::Value::as_str) {
                    Some("callback") => "provider.callback",
                    Some("apiKey") => "provider.apiKey",
                    Some("import") => "provider.import",
                    Some("logout") => "provider.logout",
                    Some("refresh") => "provider.refresh",
                    Some("checkin") => "provider.checkin",
                    Some("calls") => "provider.calls",
                    Some("keepAlive") => "provider.keepAlive",
                    Some("cancel") => "provider.cancel",
                    _ => "provider.authorize",
                }
            }
            ProviderPluginCapability::Models => "provider.models",
            ProviderPluginCapability::Transport => "provider.fetch",
            ProviderPluginCapability::Quota => "provider.usage",
            ProviderPluginCapability::Tools => {
                return Err("Provider tools are exposed through the plugin MCP server".into())
            }
            ProviderPluginCapability::GatewayHooks => {
                return Err("Gateway hooks run automatically on routed requests".into())
            }
            ProviderPluginCapability::Search => {
                return Err("Search APIs run through the Web Search MCP integration".into())
            }
            ProviderPluginCapability::Agent => {
                return Err(
                    "Magpie Agent descriptors run through the Agent configuration connector".into(),
                )
            }
            ProviderPluginCapability::Page => {
                return Err(
                    "Magpie pages and actions run through their isolated UI adapters".into(),
                )
            }
            ProviderPluginCapability::Privacy => {
                return Err(
                    "Magpie privacy helpers run through the privacy filter integration".into(),
                )
            }
        };
        let host = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
            .host_for(&plugin.bundle.manifest.id, &plugin)
            .await
            .map_err(|error| error.to_string())?;
        if capability == ProviderPluginCapability::Transport {
            return Err("Streaming transport is only called by the gateway".into());
        }
        return host
            .call(method, input)
            .await
            .map_err(|error| error.to_string());
    }
    tokio::task::spawn_blocking(move || {
        crate::proxy::provider_plugins::run_hook_with_permissions(
            &plugin.bundle,
            capability,
            &input,
            &plugin.granted_permissions,
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| format!("Provider plugin worker failed: {error}"))?
}

#[tauri::command]
pub async fn get_provider_plugin_runtime_info(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<serde_json::Value, String> {
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    let host = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
        .host_for(&id, &plugin)
        .await
        .map_err(|error| error.to_string())?;
    host.call("provider.providers", serde_json::json!({}))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn refresh_provider_plugin_native_search_capability(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
) -> Result<bool, String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    let input = plugin_hook_input(&plugin, &provider);
    let output = invoke_plugin_lifecycle(plugin, ProviderPluginCapability::Models, input).await?;
    let searches = provider_plugin_searches(&output).unwrap_or(false);
    let mut updated = provider;
    updated.settings_config["pluginSearches"] = serde_json::Value::Bool(searches);
    state
        .db
        .save_provider(&app_type, &updated)
        .map_err(|error| error.to_string())?;
    Ok(searches)
}

fn normalize_plugin_quota(
    plugin_id: &str,
    output: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if output.get("tiers").is_none() {
        return Ok(output);
    }
    let actions = output
        .get("actions")
        .and_then(serde_json::Value::as_array)
        .map(|actions| {
            let mut seen = std::collections::BTreeSet::new();
            actions
                .iter()
                .filter_map(|action| {
                    let id = action.get("id")?.as_str()?.trim();
                    let label = action.get("label")?.as_str()?.trim();
                    if id.is_empty()
                        || id.len() > 40
                        || !id.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-'))
                        || label.is_empty()
                        || label.len() > 40
                        || !seen.insert(id.to_owned())
                    {
                        return None;
                    }
                    Some(serde_json::json!({
                        "id": id,
                        "label": label,
                        "confirm": action.get("confirm").and_then(serde_json::Value::as_str).map(|value| value.chars().take(300).collect::<String>()),
                    }))
                })
                .take(4)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut quota: crate::services::subscription::SubscriptionQuota =
        serde_json::from_value(output).map_err(|_| {
            "Provider plugin quota must use the standard SubscriptionQuota shape".to_owned()
        })?;
    if quota.tiers.len() > 64
        || quota.tiers.iter().any(|tier| {
            tier.name.trim().is_empty()
                || tier.name.len() > 64
                || !tier.utilization.is_finite()
                || !(0.0..=100.0).contains(&tier.utilization)
        })
    {
        return Err("Provider plugin returned an invalid quota tier".into());
    }
    quota.tool = plugin_id.to_owned();
    if quota.queried_at.is_none() {
        quota.queried_at = Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        );
    }
    let mut normalized = serde_json::to_value(quota)
        .map_err(|_| "Provider plugin quota could not be stored".to_owned())?;
    if !actions.is_empty() {
        normalized["actions"] = serde_json::Value::Array(actions);
    }
    Ok(normalized)
}

fn plugin_hook_input(
    plugin: &crate::proxy::provider_plugins::InstalledProviderPlugin,
    provider: &Provider,
) -> serde_json::Value {
    let mut input = serde_json::json!({
        "providerId": provider.id,
        "providerName": provider.name,
    });
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some())
    {
        input["account"] = provider
            .settings_config
            .get("pluginAccountId")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::String(provider.id.clone()));
        if let Some(runtime_provider) = provider
            .settings_config
            .get("pluginProviderId")
            .and_then(serde_json::Value::as_str)
        {
            input["provider"] = serde_json::Value::String(runtime_provider.to_owned());
            input["providerOptions"] = provider
                .settings_config
                .get("pluginOptions")
                .and_then(serde_json::Value::as_object)
                .and_then(|options| options.get(runtime_provider))
                .filter(|options| options.is_object())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
        }
    }
    let card_scopes = provider
        .meta
        .as_ref()
        .map(|meta| &meta.gateway_plugin_secret_scopes);
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_none_or(|runtime| runtime.package.is_none())
        && plugin
            .granted_permissions
            .secret_scopes
            .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts)
        && card_scopes.is_some_and(|scopes| {
            scopes.contains(
                &crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts,
            )
        })
    {
        input["accountCredentials"] = provider.settings_config.clone();
    }
    if plugin
        .granted_permissions
        .secret_scopes
        .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginSettings)
    {
        input["pluginSettings"] = plugin.settings_config.clone();
    }
    input
}

fn normalize_runtime_provider_options(
    runtime_info: &serde_json::Value,
    provider_id: &str,
    options: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let values = options
        .as_object()
        .ok_or_else(|| "Magpie Provider options must be a JSON object".to_owned())?;
    if values.len() > 16 {
        return Err("Magpie Provider options exceed the supported limit".into());
    }
    let provider = runtime_info
        .get("providers")
        .and_then(serde_json::Value::as_array)
        .and_then(|providers| {
            providers.iter().find(|provider| {
                provider.get("id").and_then(serde_json::Value::as_str) == Some(provider_id)
            })
        })
        .ok_or_else(|| "OpenCode Provider id was not discovered in this package".to_owned())?;
    let declared = provider
        .get("options")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut normalized = serde_json::Map::new();
    for (key, value) in values {
        if !value.is_boolean()
            || !declared
                .iter()
                .any(|option| option.get("key").and_then(serde_json::Value::as_str) == Some(key))
        {
            return Err(format!("Unknown or invalid Magpie Provider option: {key}"));
        }
        normalized.insert(key.clone(), value.clone());
    }
    Ok(serde_json::Value::Object(normalized))
}

fn runtime_provider_accounts_include(
    runtime_info: &serde_json::Value,
    provider_id: &str,
    account_id: &str,
) -> bool {
    runtime_info
        .get("providers")
        .and_then(serde_json::Value::as_array)
        .and_then(|providers| {
            providers.iter().find(|provider| {
                provider.get("id").and_then(serde_json::Value::as_str) == Some(provider_id)
            })
        })
        .and_then(|provider| provider.get("accounts"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|accounts| {
            accounts.iter().any(|account| {
                account.get("id").and_then(serde_json::Value::as_str) == Some(account_id)
                    && account
                        .get("authenticated")
                        .and_then(serde_json::Value::as_bool)
                        == Some(true)
            })
        })
}

#[tauri::command]
pub async fn refresh_provider_plugin_models(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    if !plugin
        .bundle
        .manifest
        .capabilities
        .contains(&ProviderPluginCapability::Models)
    {
        return Err("Provider plugin does not provide models".into());
    }
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some())
        && provider
            .settings_config
            .get("pluginProviderId")
            .and_then(serde_json::Value::as_str)
            .is_none()
    {
        return Err("Select an OpenCode Provider for this account card".into());
    }
    let input = plugin_hook_input(&plugin, &provider);
    let output = invoke_plugin_lifecycle(plugin, ProviderPluginCapability::Models, input).await?;
    let searches = provider_plugin_searches(&output);
    let models = output.get("models").cloned().unwrap_or(output);
    let models = models
        .as_array()
        .ok_or_else(|| "Provider models hook must return an array or {models: []}".to_owned())?;
    if models.len() > 512
        || models.iter().any(|model| {
            !model.is_object()
                || model
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .is_none_or(|id| id.is_empty() || id.len() > 256)
        })
    {
        return Err("Provider models hook returned an invalid model catalog".into());
    }
    let mut updated = provider;
    updated.settings_config["pluginModels"] =
        serde_json::Value::Array(persisted_plugin_models(models));
    if let Some(searches) = searches {
        updated.settings_config["pluginSearches"] = serde_json::Value::Bool(searches);
    } else if let Some(config) = updated.settings_config.as_object_mut() {
        config.remove("pluginSearches");
    }
    state
        .db
        .save_provider(&app_type, &updated)
        .map_err(|error| error.to_string())?;
    Ok(serde_json::Value::Array(models.clone()))
}

fn persisted_plugin_models(models: &[serde_json::Value]) -> Vec<serde_json::Value> {
    models
        .iter()
        .map(|model| {
            let mut persisted = model.clone();
            if let Some(object) = persisted.as_object_mut() {
                // Magpie load and pushed tag reports are live host
                // annotations. Load expires after five minutes, and pushed
                // tags reset when the host restarts. Preserve the plugin's
                // originally listed tag so tag: null can restore it later.
                object.remove("load");
                if let Some(listed_tag) = object
                    .remove("__ccSwitchMagpieListedTag")
                    .and_then(|value| value.as_str().map(str::to_owned))
                {
                    if listed_tag.is_empty() {
                        object.remove("tag");
                    } else {
                        object.insert("tag".into(), serde_json::Value::String(listed_tag));
                    }
                }
            }
            persisted
        })
        .collect()
}

fn provider_plugin_searches(output: &serde_json::Value) -> Option<bool> {
    output.get("searches").and_then(serde_json::Value::as_bool)
}

#[tauri::command]
pub async fn refresh_provider_plugin_quota(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
) -> Result<serde_json::Value, String> {
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    if !plugin
        .bundle
        .manifest
        .capabilities
        .contains(&ProviderPluginCapability::Quota)
    {
        return Err("Provider plugin does not provide quota".into());
    }
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_some_and(|runtime| runtime.package.is_some())
        && provider
            .settings_config
            .get("pluginProviderId")
            .and_then(serde_json::Value::as_str)
            .is_none()
    {
        return Err("Select an OpenCode Provider for this account card".into());
    }
    let input = plugin_hook_input(&plugin, &provider);
    let output = invoke_plugin_lifecycle(plugin, ProviderPluginCapability::Quota, input).await?;
    let output = normalize_plugin_quota(&plugin_id, output)?;
    let mut updated = provider;
    updated.settings_config["pluginQuota"] = output.clone();
    state
        .db
        .save_provider(&app_type, &updated)
        .map_err(|error| error.to_string())?;
    Ok(output)
}

#[tauri::command]
pub async fn run_provider_plugin_account_action(
    state: tauri::State<'_, AppState>,
    app: String,
    provider_id: String,
    plugin_id: String,
    action_id: String,
) -> Result<serde_json::Value, String> {
    if action_id.is_empty()
        || action_id.len() > 40
        || !action_id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-')
    {
        return Err("Plugin account action id is invalid".into());
    }
    let app_type = AppType::from_str(&app).map_err(|error| error.to_string())?;
    let provider = state
        .db
        .get_provider_by_id(&provider_id, &app_type)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Provider not found".to_owned())?;
    if provider
        .meta
        .as_ref()
        .and_then(|meta| meta.gateway_plugin_id.as_deref())
        != Some(plugin_id.as_str())
    {
        return Err("Provider card is not bound to this plugin".into());
    }
    let registered_action = provider
        .settings_config
        .get("pluginQuota")
        .and_then(|quota| quota.get("actions"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|actions| {
            actions.iter().any(|action| {
                action.get("id").and_then(serde_json::Value::as_str) == Some(action_id.as_str())
            })
        });
    if !registered_action {
        return Err("This action was not offered by the latest quota result".into());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&plugin_id)
        .filter(|plugin| plugin.enabled)
        .cloned()
        .ok_or_else(|| "Provider plugin is not installed and enabled".to_owned())?;
    if plugin
        .bundle
        .manifest
        .runtime
        .as_ref()
        .is_none_or(|runtime| runtime.package.is_none())
    {
        return Err("Magpie actions require an OpenCode-compatible package runtime".into());
    }
    let runtime_provider = provider
        .settings_config
        .get("pluginProviderId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "Select the plugin Provider for this account card first".to_owned())?;
    let host = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
        .host_for(&plugin_id, &plugin)
        .await
        .map_err(|error| error.to_string())?;
    let mut action_input = plugin_hook_input(&plugin, &provider);
    action_input["provider"] = serde_json::Value::String(runtime_provider.to_owned());
    action_input["id"] = serde_json::Value::String(action_id);
    let result = host
        .call("provider.action", action_input)
        .await
        .map_err(|error| error.to_string())?;
    let message = result
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if message.len() > 300 {
        return Err("Plugin action message exceeds its limit".into());
    }
    if let Some(url) = result.get("url").and_then(serde_json::Value::as_str) {
        let parsed = url::Url::parse(url).map_err(|_| "Plugin action URL is invalid")?;
        if parsed.scheme() != "https:" || parsed.username() != "" || parsed.password().is_some() {
            return Err("Plugin action URLs must be HTTPS and contain no credentials".into());
        }
    }
    Ok(result)
}

#[cfg(test)]
mod provider_plugin_quota_tests {
    use super::normalize_plugin_quota;
    use serde_json::json;

    #[test]
    fn normalizes_standard_plugin_quota_for_the_shared_quota_view() {
        let quota = normalize_plugin_quota(
            "example-provider",
            json!({
                "tool": "ignored",
                "credentialStatus": "valid",
                "success": true,
                "tiers": [{"name": "five_hour", "utilization": 42.0, "resetsAt": null}],
                "extraUsage": null,
                "error": null
            }),
        )
        .unwrap();
        assert_eq!(quota["tool"], "example-provider");
        assert_eq!(quota["tiers"][0]["utilization"], 42.0);
        assert!(quota["queriedAt"].as_i64().is_some());
    }

    #[test]
    fn rejects_invalid_plugin_quota_tiers() {
        assert!(normalize_plugin_quota(
            "example-provider",
            json!({
                "tool": "example-provider",
                "credentialStatus": "valid",
                "success": true,
                "tiers": [{"name": "five_hour", "utilization": 120.0, "resetsAt": null}],
                "extraUsage": null,
                "error": null
            }),
        )
        .is_err());
    }
}

#[cfg(test)]
mod provider_plugin_model_catalog_tests {
    use super::{persisted_plugin_models, provider_plugin_searches};
    use serde_json::json;

    #[test]
    fn removes_live_annotations_but_keeps_the_plugin_listed_tag() {
        assert_eq!(
            persisted_plugin_models(&[json!({
                "id": "model",
                "reasoning": true,
                "load": 72,
                "tag": "live override",
                "__ccSwitchMagpieListedTag": "listed tag"
            })]),
            [json!({"id":"model", "reasoning":true,"tag":"listed tag"})]
        );
    }

    #[test]
    fn does_not_keep_a_live_tag_when_the_model_was_listed_without_one() {
        assert_eq!(
            persisted_plugin_models(&[json!({
                "id": "model",
                "load": 72,
                "tag": "live override",
                "__ccSwitchMagpieListedTag": ""
            })]),
            [json!({"id":"model"})]
        );
    }

    #[test]
    fn preserves_only_the_plugins_declared_native_search_flag() {
        assert_eq!(
            provider_plugin_searches(&json!({"models": [], "searches": true})),
            Some(true)
        );
        assert_eq!(
            provider_plugin_searches(&json!({"models": [], "searches": false})),
            Some(false)
        );
        assert_eq!(provider_plugin_searches(&json!({"models": []})), None);
    }
}

#[cfg(test)]
mod magpie_provider_option_tests {
    use super::normalize_runtime_provider_options;
    use serde_json::json;

    #[test]
    fn validates_and_keeps_declared_boolean_provider_options() {
        let info = json!({
            "providers": [{
                "id": "example",
                "options": [
                    { "key": "freeOnly", "default": false },
                    { "key": "fast", "default": true }
                ]
            }]
        });
        assert_eq!(
            normalize_runtime_provider_options(
                &info,
                "example",
                json!({"freeOnly": true, "fast": false})
            )
            .unwrap(),
            json!({"freeOnly": true, "fast": false})
        );
        assert!(
            normalize_runtime_provider_options(&info, "example", json!({"unknown": true})).is_err()
        );
        assert!(
            normalize_runtime_provider_options(&info, "example", json!({"freeOnly": "true"}))
                .is_err()
        );
    }
}

#[cfg(test)]
mod magpie_plugin_tools_mcp_tests {
    use super::plugin_tools_mcp_id;
    use crate::app_config::AppType;

    #[test]
    fn managed_plugin_tools_servers_have_one_id_per_canonical_client() {
        assert_eq!(
            plugin_tools_mcp_id(&AppType::Codex),
            "cc-switch-magpie-plugin-tools-codex"
        );
        assert_ne!(
            plugin_tools_mcp_id(&AppType::Claude),
            plugin_tools_mcp_id(&AppType::Codex)
        );
    }
}
