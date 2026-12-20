use crate::{
    app_config::AppType,
    provider::Provider,
    proxy::provider_plugins::{
        ProviderPluginBundle, ProviderPluginCapability, ProviderPluginError, ProviderPluginRegistry,
    },
    services::provider::ProviderService,
    store::AppState,
};
use std::str::FromStr;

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
    account_settings: serde_json::Value,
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
    let mut provider = Provider::with_id(
        provider_id.clone(),
        plugin.bundle.manifest.name.clone(),
        account_settings,
        None,
    );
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
    if !enabled {
        crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global().invalidate(&id);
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
    if let (Some(app), Some(provider_id)) = (app, provider_id) {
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
            != Some(id.as_str())
        {
            return Err("Provider card is not bound to this plugin".into());
        }
        input["providerId"] = serde_json::Value::String(provider.id.clone());
        input["providerName"] = serde_json::Value::String(provider.name.clone());
        let granted_scopes = provider
            .meta
            .as_ref()
            .map(|meta| &meta.gateway_plugin_secret_scopes);
        if plugin
            .granted_permissions
            .secret_scopes
            .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts)
            && granted_scopes.is_some_and(|scopes| {
                scopes.contains(
                    &crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginAccounts,
                )
            })
        {
            input["accountCredentials"] = provider.settings_config.clone();
        }
    }
    if plugin
        .granted_permissions
        .secret_scopes
        .contains(&crate::proxy::provider_plugins::ProviderPluginSecretScope::PluginSettings)
    {
        input["pluginSettings"] = plugin.settings_config.clone();
    }
    invoke_plugin_lifecycle(plugin, capability, input).await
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
                    Some("cancel") => "provider.cancel",
                    _ => "provider.authorize",
                }
            }
            ProviderPluginCapability::Models => "provider.models",
            ProviderPluginCapability::Transport => "provider.fetch",
            ProviderPluginCapability::Quota => "provider.usage",
        };
        let host = crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
            .host_for(&plugin.bundle.manifest.id, &plugin)
            .map_err(|error| error.to_string())?;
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
    let card_scopes = provider
        .meta
        .as_ref()
        .map(|meta| &meta.gateway_plugin_secret_scopes);
    if plugin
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
