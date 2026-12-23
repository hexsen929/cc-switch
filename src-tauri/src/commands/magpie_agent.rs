//! Tauri commands for the read-only discovery and previewable Magpie Agent adapter.

use crate::services::magpie_agent::{
    self, MagpieAgentApplyReceipt, MagpieAgentConnectInput, MagpieAgentPackageInfo,
    MagpieAgentPreview,
};
use serde::Serialize;
use std::path::PathBuf;
use tauri::State;

#[tauri::command]
pub fn get_magpie_agent_effort_preferences(
    _state: State<'_, crate::store::AppState>,
) -> Result<Vec<crate::proxy::magpie_agent_effort::MagpieAgentEffortPreference>, String> {
    Ok(crate::proxy::magpie_agent_effort::all())
}

#[tauri::command(rename_all = "camelCase")]
pub fn set_magpie_agent_effort_preference(
    _state: State<'_, crate::store::AppState>,
    preference: crate::proxy::magpie_agent_effort::MagpieAgentEffortPreference,
) -> Result<Vec<crate::proxy::magpie_agent_effort::MagpieAgentEffortPreference>, String> {
    crate::proxy::magpie_agent_effort::set(preference)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentDiscoveryResult {
    pub agents: Vec<MagpieAgentPackageInfo>,
    pub notices: Vec<String>,
}

#[tauri::command(rename_all = "camelCase")]
pub async fn discover_magpie_agent_packages(
    plugins_root: Option<String>,
) -> Result<Vec<MagpieAgentPackageInfo>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let plugins_root = plugins_root.map(PathBuf::from);
        magpie_agent::discover(plugins_root.as_deref())
    })
    .await
    .map_err(|error| format!("Magpie Agent discovery failed: {error}"))?
}

/// Discover Magpie's own installed agents and already installed CC Switch
/// Provider runtime packages. The explicit flag acknowledges that preparing a
/// missing npm package may run its lifecycle scripts under this user's account.
#[tauri::command(rename_all = "camelCase")]
pub async fn discover_provider_plugin_magpie_agents(
    state: State<'_, crate::store::AppState>,
    plugins_root: Option<String>,
    package_preparation_confirmed: bool,
) -> Result<MagpieAgentDiscoveryResult, String> {
    if !package_preparation_confirmed {
        return Err(
            "Confirm package preparation first; npm lifecycle scripts may run with this user's permissions".into(),
        );
    }
    let plugins_root = plugins_root.map(PathBuf::from);
    let mut agents = magpie_agent::discover(plugins_root.as_deref())?;
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let mut notices = Vec::new();
    for (plugin_id, plugin) in registry.plugins {
        let Some(package) = plugin
            .bundle
            .manifest
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.package.as_ref())
        else {
            continue;
        };
        if !plugin.granted_permissions.process_execution {
            notices.push(format!(
                "{} skipped: process-execution permission has not been granted.",
                plugin.bundle.manifest.name
            ));
            continue;
        }
        if !plugin
            .bundle
            .manifest
            .capabilities
            .contains(&crate::proxy::provider_plugins::ProviderPluginCapability::Agent)
        {
            continue;
        }
        if let Err(error) =
            crate::proxy::provider_plugin_packages::prepare_package(&plugin_id, &plugin).await
        {
            notices.push(format!(
                "{} package could not be prepared: {error}",
                plugin.bundle.manifest.name
            ));
            continue;
        }
        let package_dir = match crate::proxy::provider_plugin_packages::prepared_package_directory(
            &plugin_id, &plugin,
        ) {
            Ok(path) => path,
            Err(error) => {
                notices.push(format!(
                    "{} package could not be located: {error}",
                    plugin.bundle.manifest.name
                ));
                continue;
            }
        };
        if !PathBuf::from(&package.source).is_absolute() {
            notices.push(format!(
                "{} was prepared from npm. Package installation may run npm lifecycle scripts with this user's permissions.",
                plugin.bundle.manifest.name
            ));
        }
        match magpie_agent::discover_package_directory(&package_dir, &plugin_id) {
            Ok(agent) => agents.push(agent),
            Err(error) if error.contains("does not declare magpie.agent") => {}
            Err(error) => notices.push(format!(
                "{} package Agent descriptor was skipped: {error}",
                plugin.bundle.manifest.name
            )),
        }
    }
    Ok(MagpieAgentDiscoveryResult {
        agents: magpie_agent::merge_discovered_packages(agents),
        notices,
    })
}

async fn validated_package_root(
    state: &State<'_, crate::store::AppState>,
    input: &mut MagpieAgentConnectInput,
) -> Result<(), String> {
    let servers = crate::services::mcp::McpService::get_all_servers(state.inner())
        .map_err(|error| format!("Could not read the managed MCP Library: {error}"))?;
    let enabled_servers = servers
        .into_values()
        .filter(|server| !server.apps.is_empty())
        .collect::<Vec<_>>();
    if enabled_servers.len() > 512 {
        return Err("The managed MCP Library exceeds the Magpie Agent projection limit".into());
    }
    input.library_mcp_servers = enabled_servers
        .into_iter()
        .map(
            |server| crate::services::magpie_agent::MagpieAgentLibraryMcpServerInput {
                id: server.id,
                server: server.server,
                enabled_apps: server
                    .apps
                    .enabled_apps()
                    .into_iter()
                    .map(|app| app.as_str().to_owned())
                    .collect(),
            },
        )
        .collect();
    if input.library_skill_ids.len() > 128 {
        return Err("Too many Skills were selected for this Magpie Agent".into());
    }
    let installed_skills = state
        .db
        .get_all_installed_skills()
        .map_err(|error| format!("Could not read managed Skills: {error}"))?;
    input.library_skills = input
        .library_skill_ids
        .iter()
        .filter_map(|id| installed_skills.get(id))
        .map(
            |skill| crate::services::magpie_agent::MagpieAgentLibrarySkillInput {
                id: skill.id.clone(),
                directory: skill.directory.clone(),
            },
        )
        .collect();
    if input.provider_plugin_id.trim().is_empty() {
        if !input.package_root.trim().is_empty() {
            return Err("A package root can only be used for a CC Switch Provider plugin".into());
        }
        return Ok(());
    }
    let registry = state
        .db
        .get_provider_plugin_registry()
        .map_err(|error| error.to_string())?;
    let plugin = registry
        .plugins
        .get(&input.provider_plugin_id)
        .ok_or_else(|| "Selected CC Switch Provider plugin is no longer installed".to_owned())?;
    if !plugin.granted_permissions.process_execution {
        return Err("Selected Provider plugin no longer has process-execution permission".into());
    }
    if !plugin
        .bundle
        .manifest
        .capabilities
        .contains(&crate::proxy::provider_plugins::ProviderPluginCapability::Agent)
    {
        return Err(
            "Selected Provider plugin is no longer approved for Magpie Agent integration".into(),
        );
    }
    let expected = crate::proxy::provider_plugin_packages::prepared_package_directory(
        &input.provider_plugin_id,
        plugin,
    )?;
    let selected = PathBuf::from(input.package_root.trim())
        .canonicalize()
        .map_err(|error| format!("Cannot resolve selected Provider package: {error}"))?;
    if selected != expected {
        return Err(
            "Selected Agent package path does not match the installed Provider plugin".into(),
        );
    }
    input.package_root = expected.to_string_lossy().into_owned();
    Ok(())
}

#[tauri::command(rename_all = "camelCase")]
pub async fn preview_magpie_agent_config(
    state: State<'_, crate::store::AppState>,
    mut input: MagpieAgentConnectInput,
) -> Result<MagpieAgentPreview, String> {
    validated_package_root(&state, &mut input).await?;
    tauri::async_runtime::spawn_blocking(move || magpie_agent::preview(&input))
        .await
        .map_err(|error| format!("Magpie Agent preview failed: {error}"))?
}

#[tauri::command(rename_all = "camelCase")]
pub async fn apply_magpie_agent_config(
    state: State<'_, crate::store::AppState>,
    mut input: MagpieAgentConnectInput,
    plan_token: String,
) -> Result<MagpieAgentApplyReceipt, String> {
    validated_package_root(&state, &mut input).await?;
    tauri::async_runtime::spawn_blocking(move || magpie_agent::apply(&input, &plan_token))
        .await
        .map_err(|error| format!("Magpie Agent apply failed: {error}"))?
}

#[tauri::command(rename_all = "camelCase")]
pub async fn launch_magpie_agent(
    state: State<'_, crate::store::AppState>,
    mut input: MagpieAgentConnectInput,
) -> Result<(), String> {
    validated_package_root(&state, &mut input).await?;
    let plan = tauri::async_runtime::spawn_blocking(move || magpie_agent::launch_plan(&input))
        .await
        .map_err(|error| format!("Magpie Agent launch plan failed: {error}"))??;
    crate::commands::terminal_launch::launch_magpie_agent_in_terminal(&plan)
}

#[tauri::command(rename_all = "camelCase")]
pub async fn rollback_magpie_agent_config(receipt: MagpieAgentApplyReceipt) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || magpie_agent::rollback(&receipt))
        .await
        .map_err(|error| format!("Magpie Agent rollback failed: {error}"))?
}
