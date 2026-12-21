//! Expose enabled Magpie/OpenCode Provider package tools over local MCP.
//!
//! The endpoint is part of the already-authenticated loopback/LAN gateway.
//! Tool names are namespaced by the installed plugin id so packages cannot
//! shadow each other. Calls are dispatched only to an enabled runtime package
//! that declares the `tools` capability.

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::str::FromStr;

use crate::app_config::AppType;
use crate::mcp::gateway::{self, Rpc};
use crate::proxy::gateway_auth::{is_loopback_ip, AuthedKey, PeerAddr};
use crate::proxy::provider_plugins::{InstalledProviderPlugin, ProviderPluginCapability};
use crate::proxy::server::ProxyState;

pub const MCP_PATH: &str = "/mcp/cc-switch/plugin-tools";
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_TOOLS_PER_PLUGIN: usize = 64;
const MAX_TOOLS_TOTAL: usize = 512;
const MAX_TOOL_NAME_BYTES: usize = 128;
const MAX_TOOL_DESCRIPTION_BYTES: usize = 4096;
const MAX_TOOL_SCHEMA_BYTES: usize = 64 * 1024;
const MAX_TOOL_CONTENT_ITEMS: usize = 64;
const MAX_TOOL_TEXT_BYTES: usize = 1024 * 1024;

const NAMESPACE_SEPARATOR: &str = "::";

#[derive(Clone)]
struct ExposedTool {
    plugin_tool_name: String,
    exposed_name: String,
    description: String,
    input_schema: Value,
    reads_skills: bool,
}

fn namespaced_name(plugin_id: &str, tool_name: &str) -> String {
    format!("{plugin_id}{NAMESPACE_SEPARATOR}{tool_name}")
}

fn split_namespaced_name(name: &str) -> Option<(&str, &str)> {
    let (plugin_id, tool_name) = name.split_once(NAMESPACE_SEPARATOR)?;
    if plugin_id.is_empty() || tool_name.is_empty() {
        return None;
    }
    Some((plugin_id, tool_name))
}

fn is_runtime_tools_plugin(plugin: &InstalledProviderPlugin) -> bool {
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
}

fn key_can_access_plugin_tool(auth: &AuthedKey, plugin_id: &str, tool_name: &str) -> bool {
    auth.app_allowed("plugin-tools")
        && auth.provider_allowed(plugin_id)
        && auth.permits_model(&namespaced_name(plugin_id, tool_name))
}

fn key_can_list_plugin(auth: &AuthedKey, plugin_id: &str) -> bool {
    auth.app_allowed("plugin-tools") && auth.provider_allowed(plugin_id)
}

fn app_scope_for_path(path: &str) -> Result<Option<AppType>, ()> {
    if path == MCP_PATH {
        return Ok(None);
    }
    let suffix = path
        .strip_prefix(MCP_PATH)
        .and_then(|path| path.strip_prefix('/'))
        .ok_or(())?;
    if suffix.is_empty() || suffix.contains('/') {
        return Err(());
    }
    let app = AppType::from_str(suffix).map_err(|_| ())?;
    if matches!(app, AppType::ClaudeDesktop | AppType::OpenClaw) {
        return Err(());
    }
    Ok(Some(app))
}

fn validate_tool_entry(plugin_id: &str, value: &Value) -> Option<ExposedTool> {
    let tool_name = value.get("name")?.as_str()?.trim();
    if tool_name.is_empty()
        || tool_name.len() > MAX_TOOL_NAME_BYTES
        || tool_name.chars().any(char::is_control)
    {
        return None;
    }
    let input_schema = value.get("inputSchema")?;
    if !input_schema.is_object()
        || serde_json::to_vec(input_schema)
            .ok()
            .is_none_or(|schema| schema.len() > MAX_TOOL_SCHEMA_BYTES)
    {
        return None;
    }
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(MAX_TOOL_DESCRIPTION_BYTES)
        .collect::<String>();
    Some(ExposedTool {
        plugin_tool_name: tool_name.to_owned(),
        exposed_name: namespaced_name(plugin_id, tool_name),
        description,
        input_schema: input_schema.clone(),
        reads_skills: value
            .get("readsSkills")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn exposed_tool_value(tool: &ExposedTool) -> Value {
    json!({
        "name": tool.exposed_name,
        "description": tool.description,
        "inputSchema": tool.input_schema,
    })
}

async fn plugin_tools(
    state: &ProxyState,
    auth: Option<&AuthedKey>,
    plugin_filter: Option<&str>,
) -> Vec<ExposedTool> {
    let registry = match state.db.get_provider_plugin_registry() {
        Ok(registry) => registry,
        Err(error) => {
            log::warn!("[plugin-tools] Could not read plugin registry: {error}");
            return Vec::new();
        }
    };
    let mut output = Vec::new();
    for (plugin_id, plugin) in registry.plugins {
        if plugin_filter.is_some_and(|filter| filter != plugin_id)
            || !is_runtime_tools_plugin(&plugin)
            || auth.is_some_and(|key| !key_can_list_plugin(key, &plugin_id))
        {
            continue;
        }
        let host = match crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
            .host_for(&plugin_id, &plugin)
            .await
        {
            Ok(host) => host,
            Err(error) => {
                log::warn!("[plugin-tools] Could not start plugin {plugin_id}: {error}");
                continue;
            }
        };
        let result = match host.call("plugin.tools.list", json!({})).await {
            Ok(result) => result,
            Err(error) => {
                log::warn!("[plugin-tools] Tool listing failed for plugin {plugin_id}: {error}");
                continue;
            }
        };
        let Some(tools) = result.get("tools").and_then(Value::as_array) else {
            log::warn!("[plugin-tools] Plugin {plugin_id} returned an invalid tools/list result");
            continue;
        };
        let mut names = HashSet::new();
        for tool in tools.iter().take(MAX_TOOLS_PER_PLUGIN) {
            let Some(tool) = validate_tool_entry(&plugin_id, tool) else {
                continue;
            };
            if !names.insert(tool.plugin_tool_name.clone())
                || auth.is_some_and(|key| {
                    !key_can_access_plugin_tool(key, &plugin_id, &tool.plugin_tool_name)
                })
            {
                continue;
            }
            output.push(tool);
            if output.len() >= MAX_TOOLS_TOTAL {
                return output;
            }
        }
    }
    output
}

fn tool_call_result(raw: Value) -> Value {
    let is_error = raw.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let fallback;
    let content = match raw.get("content").and_then(Value::as_array) {
        Some(content) => content,
        None => {
            let text = raw.as_str().map(str::to_owned).unwrap_or_else(|| {
                if raw.is_null() {
                    String::new()
                } else {
                    serde_json::to_string(&raw).unwrap_or_else(|_| "Plugin tool result".into())
                }
            });
            fallback = vec![json!({"type":"text","text":text})];
            &fallback
        }
    };
    let mut normalized = Vec::new();
    for item in content.iter().take(MAX_TOOL_CONTENT_ITEMS) {
        if item.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        let safe_text = text.chars().take(MAX_TOOL_TEXT_BYTES).collect::<String>();
        normalized.push(json!({"type":"text","text":safe_text}));
    }
    if normalized.is_empty() {
        normalized.push(json!({"type":"text","text":""}));
    }
    json!({"content":normalized,"isError":is_error})
}

pub async fn handle_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [("allow", "POST")],
        "Use MCP Streamable HTTP POST",
    )
        .into_response()
}

pub async fn handle_mcp(State(state): State<ProxyState>, request: Request) -> Response {
    let app_scope = match app_scope_for_path(request.uri().path()) {
        Ok(app_scope) => app_scope,
        Err(()) => return StatusCode::NOT_FOUND.into_response(),
    };
    if request.headers().contains_key("origin") {
        return (
            StatusCode::FORBIDDEN,
            "Plugin-tools MCP accepts native agent clients",
        )
            .into_response();
    }
    let auth = request.extensions().get::<AuthedKey>().cloned();
    let loopback = request
        .extensions()
        .get::<PeerAddr>()
        .map(|peer| is_loopback_ip(peer.0.ip()))
        .unwrap_or(true);
    if !loopback {
        if !state.db.get_lan_share_enabled().unwrap_or(false) {
            return StatusCode::FORBIDDEN.into_response();
        }
        if auth.is_none() {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    let Rpc { id, method, params } = match gateway::parse(request, VERSIONS).await {
        Ok(rpc) => rpc,
        Err(response) => return response,
    };
    match method.as_str() {
        "initialize" => gateway::success(
            id,
            gateway::initialize(
                &params,
                VERSIONS,
                "cc-switch-magpie-plugin-tools",
                "Tools exported by enabled Magpie/OpenCode Provider plugins. Tool names use plugin-id::tool-name.",
            ),
        ),
        "ping" => gateway::success(id, json!({})),
        "tools/list" => {
            if auth
                .as_ref()
                .is_some_and(|key| !key.app_allowed("plugin-tools"))
            {
                return gateway::error(id, -32003, "Gateway key does not permit plugin tools");
            }
            let tools = plugin_tools(&state, auth.as_ref(), None).await;
            gateway::success(
                id,
                json!({"tools":tools.iter().map(exposed_tool_value).collect::<Vec<_>>() }),
            )
        }
        "tools/call" => {
            let exposed_name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let Some((plugin_id, tool_name)) = split_namespaced_name(exposed_name) else {
                return gateway::error(id, -32602, "Tool name must be plugin-id::tool-name");
            };
            if let Some(key) = auth.as_ref() {
                if !key_can_access_plugin_tool(key, plugin_id, tool_name) {
                    return gateway::error(id, -32003, "Gateway key does not permit this plugin tool");
                }
            }
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return gateway::error(id, -32602, "Tool arguments must be an object");
            }
            let allowed = plugin_tools(&state, auth.as_ref(), Some(plugin_id)).await;
            let Some(allowed_tool) = allowed
                .iter()
                .find(|tool| tool.plugin_tool_name == tool_name)
            else {
                return gateway::error(id, -32602, "Unknown or unavailable plugin tool");
            };
            let registry = match state.db.get_provider_plugin_registry() {
                Ok(registry) => registry,
                Err(_) => return gateway::error(id, -32603, "Plugin registry is unavailable"),
            };
            let Some(plugin) = registry.plugins.get(plugin_id) else {
                return gateway::error(id, -32602, "Plugin is not installed");
            };
            if !is_runtime_tools_plugin(plugin) {
                return gateway::error(id, -32602, "Plugin tools are disabled");
            }
            let host = match crate::proxy::provider_plugin_rpc::ProviderPluginRuntimeManager::global()
                .host_for(plugin_id, plugin)
                .await
            {
                Ok(host) => host,
                Err(_) => return gateway::success(id, tool_call_result(json!({
                    "content":[{"type":"text","text":"Plugin tool runtime is unavailable"}],
                    "isError":true
                }))),
            };
            let context = params.get("context").filter(|value| value.is_object()).cloned();
            // `arguments` matches OpenCode's tool hook API. `args` is kept as
            // the concise Magpie bridge field for hosts which implement it.
            let mut rpc_params = json!({
                "name":tool_name,
                "args":args.clone(),
                "arguments":args,
            });
            if let Some(context) = context {
                rpc_params["context"] = context;
            }
            // Library skills are device-local. Even a scoped LAN key can
            // invoke tools, but it cannot use an app path to read this host's
            // local Skill library.
            if allowed_tool.reads_skills && loopback {
                if let Some(app) = app_scope.as_ref() {
                    match crate::services::skill::SkillService::plugin_tool_skills(
                        state.db.as_ref(),
                        app,
                    ) {
                        Ok((skills_root, skills)) => {
                            rpc_params["skillsRoot"] = json!(skills_root);
                            rpc_params["skills"] = serde_json::to_value(skills)
                                .unwrap_or_else(|_| json!([]));
                        }
                        Err(error) => {
                            rpc_params["skillsError"] = json!(error.to_string());
                        }
                    }
                }
            }
            match host.call("plugin.tools.call", rpc_params).await {
                Ok(result) => gateway::success(id, tool_call_result(result)),
                Err(_) => gateway::success(id, tool_call_result(json!({
                    "content":[{"type":"text","text":"Plugin tool call failed"}],
                    "isError":true
                }))),
            }
        }
        _ => gateway::error(id, -32601, "Method not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::MCP_PATH;
    use super::{
        app_scope_for_path, is_runtime_tools_plugin, key_can_access_plugin_tool, namespaced_name,
        split_namespaced_name, tool_call_result, validate_tool_entry,
    };
    use crate::proxy::gateway_auth::AuthedKey;
    use crate::proxy::provider_plugins::{
        InstalledProviderPlugin, ProviderPluginCapability, ProviderPluginPermissions,
    };
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn namespaces_tool_names_without_ambiguity() {
        let full = namespaced_name("@scope/plugin", "search__fast");
        assert_eq!(
            split_namespaced_name(&full),
            Some(("@scope/plugin", "search__fast"))
        );
        assert_eq!(split_namespaced_name("missing-separator"), None);
        assert_eq!(split_namespaced_name("plugin::"), None);
    }

    #[test]
    fn app_scope_paths_are_exact_and_reject_unsupported_clients() {
        assert!(app_scope_for_path(MCP_PATH).unwrap().is_none());
        assert_eq!(
            app_scope_for_path("/mcp/cc-switch/plugin-tools/codex").unwrap(),
            Some(crate::app_config::AppType::Codex)
        );
        assert!(app_scope_for_path("/mcp/cc-switch/plugin-tools/codex/extra").is_err());
        assert!(app_scope_for_path("/mcp/cc-switch/plugin-tools/claude-desktop").is_err());
        assert!(app_scope_for_path("/other").is_err());
    }

    #[test]
    fn rejects_malformed_or_unbounded_tool_metadata() {
        let valid = json!({
            "name":"search",
            "description":"Search",
            "inputSchema":{"type":"object","properties":{}}
        });
        assert_eq!(
            validate_tool_entry("provider-one", &valid)
                .unwrap()
                .exposed_name,
            "provider-one::search"
        );
        let skills = validate_tool_entry(
            "provider-one",
            &json!({
                "name":"skill-aware",
                "inputSchema":{"type":"object","properties":{}},
                "readsSkills":true
            }),
        )
        .expect("valid tool");
        assert!(skills.reads_skills);
        assert!(validate_tool_entry("provider-one", &json!({"name":"bad"})).is_none());
    }

    #[test]
    fn sanitizes_tool_call_output_to_bounded_text_content() {
        let output = tool_call_result(json!({
            "isError":false,
            "content":[
                {"type":"text","text":"ok"},
                {"type":"image","data":"ignored"}
            ]
        }));
        assert_eq!(output["content"], json!([{"type":"text","text":"ok"}]));
        assert_eq!(output["isError"], false);
    }

    #[test]
    fn excludes_non_runtime_or_disabled_plugins() {
        let plugin = InstalledProviderPlugin {
            bundle: crate::proxy::provider_plugins::ProviderPluginBundle {
                manifest: crate::proxy::provider_plugins::ProviderPluginManifest {
                    id: "tool-plugin".into(),
                    name: "Tool plugin".into(),
                    version: "1.0.0".into(),
                    api: "^1.0".into(),
                    runtime: Some(crate::proxy::provider_plugins::ProviderPluginRuntime {
                        command: "node".into(),
                        args: vec![],
                        package: Some(crate::proxy::provider_plugins::ProviderPluginPackage {
                            source: "tool-plugin@1.0.0".into(),
                            runtime: crate::proxy::provider_plugins::ProviderPluginEngine::Node,
                            provider_id: None,
                            options: json!({}),
                        }),
                    }),
                    description: String::new(),
                    base_url: None,
                    requires: BTreeSet::new(),
                    provides: BTreeSet::new(),
                    capabilities: BTreeSet::from([ProviderPluginCapability::Tools]),
                    permissions: ProviderPluginPermissions::default(),
                    settings_schema: json!({"type":"object","properties":{},"additionalProperties":false}),
                },
                hooks: Default::default(),
            },
            enabled: true,
            granted_permissions: ProviderPluginPermissions {
                process_execution: true,
                ..Default::default()
            },
            settings_config: json!({}),
            scheduled_checkin_accounts: BTreeMap::new(),
            previous_bundle: None,
            content_sha256: "hash".into(),
        };
        assert!(is_runtime_tools_plugin(&plugin));
        let mut disabled = plugin.clone();
        disabled.enabled = false;
        assert!(!is_runtime_tools_plugin(&disabled));
        let mut ungranted = plugin;
        ungranted.granted_permissions.process_execution = false;
        assert!(!is_runtime_tools_plugin(&ungranted));
    }

    #[test]
    fn honors_tool_scopes_on_remote_keys() {
        let key = AuthedKey {
            id: "k".into(),
            name: "test".into(),
            allowed_apps: vec!["plugin-tools".into()],
            allowed_providers: vec!["tool-plugin".into()],
            allowed_models: vec!["tool-plugin::search".into()],
            limit_window: String::new(),
            limit_tokens: None,
            limit_cost_usd: None,
        };
        assert!(key_can_access_plugin_tool(&key, "tool-plugin", "search"));
        assert!(!key_can_access_plugin_tool(&key, "other", "search"));
        assert!(!key_can_access_plugin_tool(&key, "tool-plugin", "write"));
    }
}
