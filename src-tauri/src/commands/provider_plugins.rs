use crate::{
    app_config::{AppType, McpServer},
    provider::Provider,
    proxy::provider_plugins::{
        ProviderPluginBundle, ProviderPluginCapability, ProviderPluginError, ProviderPluginRegistry,
    },
    services::provider::ProviderService,
    store::AppState,
};
use std::str::FromStr;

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
    let existing = crate::services::mcp::McpService::get_all_servers(state.inner())
        .map_err(|error| error.to_string())?
        .get("cc-switch-magpie-plugin-tools")
        .cloned();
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
    } else if existing.is_none() {
        return Ok(());
    }
    let previous_server = existing.as_ref().map(|server| server.server.clone());
    let server_config = if enabled {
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
        serde_json::json!({
            "type": "http",
            "url": format!("http://{host}:{port}/mcp/cc-switch/plugin-tools")
        })
    } else if let Some(server) = previous_server {
        server
    } else {
        return Ok(());
    };
    let mut apps = existing
        .as_ref()
        .map(|server| server.apps.clone())
        .unwrap_or_default();
    apps.set_enabled_for(&app_type, enabled);
    crate::services::mcp::McpService::upsert_server(
        state.inner(),
        McpServer {
            id: "cc-switch-magpie-plugin-tools".into(),
            name: "CC Switch Magpie Plugin Tools".into(),
            server: server_config,
            apps,
            description: Some("Tools exported by enabled Magpie/OpenCode plugins".into()),
            homepage: None,
            docs: Some("https://github.com/hexsen929/cc-switch/blob/feat/magpie-inspired/docs/provider-plugin-rpc-api.md".into()),
            tags: vec!["plugin-tools".into(), "magpie".into()],
        },
    )
    .map_err(|error| error.to_string())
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
    }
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
    if registry.plugins[&id].enabled && registry.plugins[&id].granted_permissions.process_execution
    {
        manager.activate(&id, registry.plugins[&id].content_sha256.clone());
    }
    Ok(registry)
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
        if let Some((app_type, mut provider)) = selected_provider {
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

fn normalize_plugin_quota(
    plugin_id: &str,
    output: serde_json::Value,
) -> Result<serde_json::Value, String> {
    if output.get("tiers").is_none() {
        return Ok(output);
    }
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
    serde_json::to_value(quota).map_err(|_| "Provider plugin quota could not be stored".into())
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
    updated.settings_config["pluginModels"] = serde_json::Value::Array(models.clone());
    state
        .db
        .save_provider(&app_type, &updated)
        .map_err(|error| error.to_string())?;
    Ok(serde_json::Value::Array(models.clone()))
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
