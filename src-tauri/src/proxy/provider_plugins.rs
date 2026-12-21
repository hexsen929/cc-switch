//! Versioned manifests and lifecycle planning for gateway Provider plugins.
//!
//! This module defines and validates the wire contract, lifecycle state, and
//! capability grants for gateway Provider plugins.
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

pub const PROVIDER_PLUGIN_HOST_API: &str = "1.0.0";
pub const MAX_PROVIDER_PLUGINS: usize = 64;
pub const MAX_PLUGIN_ID_BYTES: usize = 64;
pub const MAX_PLUGIN_NAME_BYTES: usize = 96;
pub const MAX_PLUGIN_DESCRIPTION_BYTES: usize = 512;
pub const MAX_PLUGIN_HOOK_BYTES: usize = 256 * 1024;
pub const MAX_PLUGIN_PACKAGE_BYTES: usize = 1024 * 1024;
pub const MAX_PLUGIN_NETWORK_ORIGINS: usize = 32;
pub const MAX_PLUGIN_SERVICES: usize = 32;
pub const MAX_PLUGIN_FETCHES_PER_HOOK: usize = 4;
pub const MAX_PLUGIN_HTTP_REQUEST_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PLUGIN_HTTP_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const PLUGIN_HOOK_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const PROVIDER_PLUGIN_REGISTRY_KEY: &str = "provider_plugin_registry_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderPluginCapability {
    Login,
    Models,
    Transport,
    Quota,
    /// OpenCode `tool` hooks exposed to clients through CC Switch's plugin MCP endpoint.
    Tools,
    /// Magpie `magpie.hooks` gateway request callbacks.
    GatewayHooks,
    /// Magpie `search[id]` web-search and page-read APIs.
    Search,
    /// Declarative Magpie `magpie.agent` wiring plugin.
    Agent,
    /// Declarative Magpie page, panel and menu-action extensions.
    Page,
    /// Magpie local privacy model and rule-pack declarations.
    Privacy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderPluginSecretScope {
    /// Credentials saved for accounts owned by this plugin id.
    PluginAccounts,
    /// Secret-valued settings explicitly declared by this plugin.
    PluginSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginPermissions {
    /// A stdio runtime executes plugin code as the current desktop user. This
    /// permission is separate from network and secret access and must be
    /// explicitly accepted before a runtime plugin can be installed.
    #[serde(default)]
    pub process_execution: bool,
    /// Transport hooks receive the complete model request body, which can
    /// contain prompts and tool arguments. This is separate from credentials.
    #[serde(default)]
    pub request_data_access: bool,
    /// Magpie hooks can inspect or modify every routed request body.
    #[serde(default)]
    pub gateway_hooks: bool,
    /// Magpie Search API hooks can receive queries, result URLs, and granted API keys.
    #[serde(default)]
    pub search: bool,
    /// Exact origins only. Wildcards, paths, credentials, queries, and fragments are rejected.
    #[serde(default)]
    pub network_origins: Vec<String>,
    /// Secrets are namespaced to this plugin. The host never grants global settings access.
    #[serde(default)]
    pub secret_scopes: BTreeSet<ProviderPluginSecretScope>,
}

/// Optional stdio JSON-RPC executable used by Magpie-style Provider plugins.
/// The program is invoked directly (never through a shell); arguments are
/// passed as separate argv entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginRuntime {
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<ProviderPluginPackage>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderPluginEngine {
    #[default]
    Node,
    Bun,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginPackage {
    /// npm package spec or an absolute local package directory/entry file.
    pub source: String,
    #[serde(default)]
    pub runtime: ProviderPluginEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default = "empty_plugin_settings")]
    pub options: serde_json::Value,
}

/// Static metadata and permissions requested by a Provider plugin package.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    /// A SemVer requirement on the host API, for example `^1.0`.
    pub api: String,
    /// Runs an external long-lived plugin host over newline-delimited
    /// JSON-RPC. Legacy bundles without this field continue to use QuickJS.
    #[serde(default)]
    pub runtime: Option<ProviderPluginRuntime>,
    #[serde(default)]
    pub description: String,
    /// API base URL used by Provider transport cards. It must use one of the
    /// exact requested network origins and is distinct from OAuth origins.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Named host services required by this plugin. These are resolved by the host,
    /// not arbitrary plugin-to-plugin imports.
    #[serde(default)]
    pub requires: BTreeSet<String>,
    /// Named services this plugin makes available to later plugins.
    #[serde(default)]
    pub provides: BTreeSet<String>,
    pub capabilities: BTreeSet<ProviderPluginCapability>,
    #[serde(default)]
    pub permissions: ProviderPluginPermissions,
    /// Declarative settings schema. The first host contract accepts JSON Schema objects.
    #[serde(default = "empty_settings_schema")]
    pub settings_schema: serde_json::Value,
}

fn empty_settings_schema() -> serde_json::Value {
    serde_json::json!({"type":"object","properties":{},"additionalProperties":false})
}

fn empty_plugin_settings() -> serde_json::Value {
    serde_json::json!({})
}

/// Source hooks shipped in the bundle. Each present hook is interpreted according
/// to the matching manifest capability. This keeps packages self-contained and makes
/// their executable surface reviewable before installation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginHooks {
    #[serde(default)]
    pub login: Option<String>,
    #[serde(default)]
    pub models: Option<String>,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default)]
    pub quota: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProviderPluginBundle {
    pub manifest: ProviderPluginManifest,
    pub hooks: ProviderPluginHooks,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledProviderPlugin {
    pub bundle: ProviderPluginBundle,
    pub enabled: bool,
    /// Effective permissions accepted by the user. Manifest permissions are
    /// requests only and are never used directly by production runtime calls.
    #[serde(default)]
    pub granted_permissions: ProviderPluginPermissions,
    /// Non-account settings owned by this plugin, validated against its schema
    /// boundary and kept separate from Provider account credentials.
    #[serde(default = "empty_plugin_settings")]
    pub settings_config: serde_json::Value,
    /// Account IDs explicitly opted into Magpie-compatible automatic daily
    /// check-ins. Empty by default so installing/enabling a package never
    /// starts vendor actions until the user opts in per account.
    #[serde(default)]
    pub scheduled_checkin_accounts: BTreeMap<String, BTreeSet<String>>,
    /// SHA-256 of canonical serialized bundle bytes at installation time.
    pub content_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_bundle: Option<ProviderPluginBundle>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPluginRegistry {
    #[serde(default)]
    pub plugins: BTreeMap<String, InstalledProviderPlugin>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderPluginState {
    Off,
    Active,
    Pending { missing_services: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPluginPlanEntry {
    pub id: String,
    pub state: ProviderPluginState,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProviderPluginError {
    #[error("invalid Provider plugin id")]
    InvalidId,
    #[error("invalid Provider plugin name or description")]
    InvalidMetadata,
    #[error("invalid semantic version or host API requirement")]
    InvalidVersion,
    #[error("Provider plugin API requirement does not match this host")]
    IncompatibleApi,
    #[error("Provider plugin has no capabilities")]
    NoCapabilities,
    #[error("Provider plugin hook does not match its declared capabilities")]
    HookCapabilityMismatch,
    #[error("Provider plugin requests an invalid or unsafe network origin")]
    InvalidNetworkOrigin,
    #[error("Provider plugin settings schema must be a bounded JSON Schema object")]
    InvalidSettingsSchema,
    #[error("Provider plugin bundle exceeds its size limit")]
    PackageTooLarge,
    #[error("Provider plugin registry is full")]
    RegistryFull,
    #[error("Provider plugin is already installed")]
    AlreadyInstalled,
    #[error("Provider plugin is not installed")]
    NotInstalled,
    #[error("Provider plugin is disabled")]
    Disabled,
    #[error("Provider plugin is waiting for required services")]
    DependencyMissing,
    #[error("Provider plugin id does not match installed package")]
    IdMismatch,
    #[error("Provider plugin downgrade is not allowed")]
    Downgrade,
    #[error("Provider plugin is required by another installed plugin")]
    RequiredByAnotherPlugin,
    #[error("Provider plugin hook is not declared")]
    HookNotFound,
    #[error("Provider plugin hook or its granted network request failed")]
    HookFailed,
    #[error("Provider plugin requests an unapproved or unsupported data grant")]
    InvalidGrant,
    #[error("Provider plugin runtime requires explicit process execution permission")]
    RuntimePermissionRequired,
}

/// Executes a declared Provider hook in a bounded QuickJS context. The only
/// host capability is a blocking HTTP request whose exact origin is declared
/// in the manifest. File, process and environment APIs are not exposed.
///
/// Hook expression contract is `(input, host) => output`. The host exposes
/// `fetch({url, method?, headers?, body?})` and returns a JSON response object.
#[cfg(test)]
fn run_hook(
    bundle: &ProviderPluginBundle,
    capability: ProviderPluginCapability,
    input: &serde_json::Value,
) -> Result<serde_json::Value, ProviderPluginError> {
    run_hook_with_permissions(bundle, capability, input, &bundle.manifest.permissions)
}

/// Execute a hook using the effective grants recorded by the host. Manifest
/// permissions are requests and production callers must not use them directly.
pub(crate) fn run_hook_with_permissions(
    bundle: &ProviderPluginBundle,
    capability: ProviderPluginCapability,
    input: &serde_json::Value,
    granted_permissions: &ProviderPluginPermissions,
) -> Result<serde_json::Value, ProviderPluginError> {
    use rquickjs::{function::Func, Context, Runtime};
    use std::io::Read;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    bundle.validate()?;
    let source = match capability {
        ProviderPluginCapability::Login => bundle.hooks.login.as_deref(),
        ProviderPluginCapability::Models => bundle.hooks.models.as_deref(),
        ProviderPluginCapability::Transport => bundle.hooks.transport.as_deref(),
        ProviderPluginCapability::Quota => bundle.hooks.quota.as_deref(),
        ProviderPluginCapability::Tools => None,
        ProviderPluginCapability::GatewayHooks => None,
        ProviderPluginCapability::Search => None,
        ProviderPluginCapability::Agent => None,
        ProviderPluginCapability::Page => None,
        ProviderPluginCapability::Privacy => None,
    }
    .ok_or(ProviderPluginError::HookNotFound)?
    .to_owned();
    let origins = granted_permissions.network_origins.clone();
    let secret_scopes = granted_permissions.secret_scopes.clone();
    let fetch_count = Arc::new(AtomicUsize::new(0));
    let mut client_builder = reqwest::blocking::Client::builder()
        .timeout(PLUGIN_HOOK_TIMEOUT / MAX_PLUGIN_FETCHES_PER_HOOK as u32)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(proxy_url) = crate::proxy::http_client::get_current_proxy_url() {
        let proxy = reqwest::Proxy::all(&proxy_url).map_err(|_| ProviderPluginError::HookFailed)?;
        client_builder = client_builder.proxy(proxy);
    }
    let client = client_builder
        .build()
        .map_err(|_| ProviderPluginError::HookFailed)?;
    let deadline = std::time::Instant::now() + PLUGIN_HOOK_TIMEOUT;
    let runtime = Runtime::new().map_err(|_| ProviderPluginError::HookFailed)?;
    runtime.set_memory_limit(16 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || std::time::Instant::now() > deadline)));
    let context = Context::full(&runtime).map_err(|_| ProviderPluginError::HookFailed)?;
    let input_json = serde_json::to_string(input).map_err(|_| ProviderPluginError::HookFailed)?;

    let output = context
        .with(|ctx| {
            let counter = fetch_count.clone();
            let allowed_origins = origins.clone();
            let granted_secret_scopes = secret_scopes.clone();
            let http = client.clone();
            ctx.globals().set(
                "__ccSwitchProviderFetch",
                Func::from(move |request_json: String| -> Result<String, rquickjs::Error> {
                    if counter.fetch_add(1, Ordering::Relaxed) >= MAX_PLUGIN_FETCHES_PER_HOOK {
                        return Err(rquickjs::Error::new_from_js_message("fetch", "request", "request limit exceeded"));
                    }
                    let request: serde_json::Value = serde_json::from_str(&request_json)
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "invalid JSON"))?;
                    let url_text = request.get("url").and_then(serde_json::Value::as_str)
                        .ok_or_else(|| rquickjs::Error::new_from_js_message("fetch", "request", "url required"))?;
                    let url = Url::parse(url_text)
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "invalid URL"))?;
                    let origin = normalize_network_origin(&url.origin().ascii_serialization())
                        .ok_or_else(|| rquickjs::Error::new_from_js_message("fetch", "request", "unsupported origin"))?;
                    if !allowed_origins.iter().any(|allowed| normalize_network_origin(allowed).as_deref() == Some(origin.as_str())) {
                        return Err(rquickjs::Error::new_from_js_message("fetch", "request", "origin not granted"));
                    }
                    let method = request.get("method").and_then(serde_json::Value::as_str).unwrap_or("GET")
                        .parse::<reqwest::Method>()
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "invalid method"))?;
                    if method != reqwest::Method::GET
                        && method != reqwest::Method::POST
                        && method != reqwest::Method::PUT
                        && method != reqwest::Method::PATCH
                        && method != reqwest::Method::DELETE
                    {
                        return Err(rquickjs::Error::new_from_js_message("fetch", "request", "method not allowed"));
                    }
                    let body = request.get("body").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
                    if body.len() > MAX_PLUGIN_HTTP_REQUEST_BYTES {
                        return Err(rquickjs::Error::new_from_js_message("fetch", "request", "body limit exceeded"));
                    }
                    let mut builder = http.request(method, url).body(body.clone());
                    if let Some(credentials) =
                        request.get("accountCredentials").and_then(serde_json::Value::as_str)
                    {
                        if !granted_secret_scopes
                            .contains(&ProviderPluginSecretScope::PluginAccounts)
                        {
                            return Err(rquickjs::Error::new_from_js_message(
                                "fetch",
                                "request",
                                "account credential scope not granted",
                            ));
                        }
                        builder = builder.header(
                            reqwest::header::AUTHORIZATION,
                            format!("Bearer {credentials}"),
                        );
                    }
                    if let Some(headers) = request.get("headers").and_then(serde_json::Value::as_object) {
                        for (name, value) in headers {
                            let value = value.as_str().ok_or_else(|| rquickjs::Error::new_from_js_message("fetch", "request", "header value must be string"))?;
                            if name.eq_ignore_ascii_case("host")
                                || name.eq_ignore_ascii_case("content-length")
                                || name.eq_ignore_ascii_case("connection")
                            {
                                return Err(rquickjs::Error::new_from_js_message("fetch", "request", "restricted header"));
                            }
                            if (name.eq_ignore_ascii_case("authorization")
                                || name.eq_ignore_ascii_case("cookie"))
                                && !granted_secret_scopes
                                    .contains(&ProviderPluginSecretScope::PluginAccounts)
                            {
                                return Err(rquickjs::Error::new_from_js_message("fetch", "request", "secret scope not granted"));
                            }
                            let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
                                .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "invalid header name"))?;
                            let value = reqwest::header::HeaderValue::from_str(value)
                                .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "invalid header value"))?;
                            builder = builder.header(name, value);
                        }
                    }
                    let response = builder.send()
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "request", "network request failed"))?;
                    let status = response.status().as_u16();
                    let headers: BTreeMap<String, String> = response.headers().iter()
                        .filter_map(|(name, value)| value.to_str().ok().map(|value| (name.as_str().to_owned(), value.to_owned())))
                        .collect();
                    let mut bytes = Vec::new();
                    response.take((MAX_PLUGIN_HTTP_RESPONSE_BYTES + 1) as u64).read_to_end(&mut bytes)
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "response", "response read failed"))?;
                    if bytes.len() > MAX_PLUGIN_HTTP_RESPONSE_BYTES {
                        return Err(rquickjs::Error::new_from_js_message("fetch", "response", "response limit exceeded"));
                    }
                    let body = String::from_utf8(bytes)
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "response", "response must be UTF-8 text"))?;
                    serde_json::to_string(&serde_json::json!({"status":status,"headers":headers,"body":body}))
                        .map_err(|_| rquickjs::Error::new_from_js_message("fetch", "response", "serialization failed"))
                }),
            )?;
            let input_arg = ctx.json_parse(input_json.as_str())?;
            let wrapper_src = format!(
                "(function(input) {{ const host = Object.freeze({{fetch: (spec) => JSON.parse(__ccSwitchProviderFetch(JSON.stringify(spec)))}}); const hook = ({source}); if (typeof hook !== 'function') throw new Error('hook must be a function'); const result = hook(input, host); if (result && typeof result.then === 'function') throw new Error('async hooks are not supported by Provider plugin API v1'); return JSON.stringify(result); }})"
            );
            let wrapper: rquickjs::Function = ctx.eval(wrapper_src)?;
            wrapper.call::<_, String>((input_arg,))
        })
        .map_err(|_| ProviderPluginError::HookFailed)?;
    serde_json::from_str(&output).map_err(|_| ProviderPluginError::HookFailed)
}

impl ProviderPluginManifest {
    pub fn validate(&self) -> Result<(), ProviderPluginError> {
        if !valid_id(&self.id) {
            return Err(ProviderPluginError::InvalidId);
        }
        if self.name.trim().is_empty()
            || self.name.len() > MAX_PLUGIN_NAME_BYTES
            || self.description.len() > MAX_PLUGIN_DESCRIPTION_BYTES
            || self.name.chars().any(char::is_control)
            || self.description.chars().any(char::is_control)
        {
            return Err(ProviderPluginError::InvalidMetadata);
        }
        Version::parse(&self.version).map_err(|_| ProviderPluginError::InvalidVersion)?;
        let api = VersionReq::parse(&self.api).map_err(|_| ProviderPluginError::InvalidVersion)?;
        let host = Version::parse(PROVIDER_PLUGIN_HOST_API)
            .expect("the compile-time Provider plugin API is valid SemVer");
        if !api.matches(&host) {
            return Err(ProviderPluginError::IncompatibleApi);
        }
        if self.capabilities.is_empty() {
            return Err(ProviderPluginError::NoCapabilities);
        }
        if let Some(runtime) = &self.runtime {
            if let Some(package) = &runtime.package {
                if !runtime.command.is_empty()
                    || !runtime.args.is_empty()
                    || !crate::proxy::provider_plugin_packages::valid_package_source(
                        &package.source,
                    )
                    || !package.options.is_object()
                    || serde_json::to_vec(&package.options)
                        .is_ok_and(|bytes| bytes.len() > 64 * 1024)
                    || package.provider_id.as_ref().is_some_and(|id| {
                        id.is_empty() || id.len() > 128 || id.chars().any(char::is_control)
                    })
                {
                    return Err(ProviderPluginError::InvalidMetadata);
                }
                if !std::path::Path::new(&package.source).is_absolute()
                    && !self
                        .permissions
                        .network_origins
                        .iter()
                        .any(|origin| origin == "https://registry.npmjs.org")
                {
                    return Err(ProviderPluginError::InvalidNetworkOrigin);
                }
            } else if runtime.command.trim().is_empty()
                || runtime.command.len() > 4096
                || runtime.command.chars().any(char::is_control)
                || !std::path::Path::new(&runtime.command).is_absolute()
                || runtime.args.len() > 64
                || runtime
                    .args
                    .iter()
                    .any(|arg| arg.len() > 4096 || arg.chars().any(char::is_control))
            {
                return Err(ProviderPluginError::InvalidMetadata);
            }
            if !self.permissions.process_execution {
                return Err(ProviderPluginError::RuntimePermissionRequired);
            }
        } else if self.permissions.process_execution {
            return Err(ProviderPluginError::InvalidGrant);
        }
        if self.requires.len() > MAX_PLUGIN_SERVICES
            || self.provides.len() > MAX_PLUGIN_SERVICES
            || self
                .requires
                .iter()
                .chain(self.provides.iter())
                .any(|service| !valid_service_name(service))
        {
            return Err(ProviderPluginError::InvalidMetadata);
        }
        if self.permissions.network_origins.len() > MAX_PLUGIN_NETWORK_ORIGINS
            || self
                .permissions
                .network_origins
                .iter()
                .any(|origin| normalize_network_origin(origin).is_none())
        {
            return Err(ProviderPluginError::InvalidNetworkOrigin);
        }
        let normalized_origins: Option<BTreeSet<String>> = self
            .permissions
            .network_origins
            .iter()
            .map(|origin| normalize_network_origin(origin))
            .collect();
        if normalized_origins
            .as_ref()
            .is_some_and(|origins| origins.len() != self.permissions.network_origins.len())
        {
            return Err(ProviderPluginError::InvalidNetworkOrigin);
        }
        if self
            .capabilities
            .contains(&ProviderPluginCapability::Transport)
        {
            if !self.permissions.request_data_access {
                return Err(ProviderPluginError::InvalidGrant);
            }
            let Some(base_url) = self.base_url.as_deref() else {
                return Err(ProviderPluginError::InvalidNetworkOrigin);
            };
            let Ok(base_url) = Url::parse(base_url) else {
                return Err(ProviderPluginError::InvalidNetworkOrigin);
            };
            if !base_url.username().is_empty()
                || base_url.password().is_some()
                || base_url.query().is_some()
                || base_url.fragment().is_some()
            {
                return Err(ProviderPluginError::InvalidNetworkOrigin);
            }
            let origin = normalize_network_origin(&base_url.origin().ascii_serialization());
            if origin.is_none()
                || !normalized_origins
                    .as_ref()
                    .is_some_and(|origins| origins.contains(origin.as_ref().unwrap()))
            {
                return Err(ProviderPluginError::InvalidNetworkOrigin);
            }
        }
        if !self.settings_schema.is_object()
            || serde_json::to_vec(&self.settings_schema).is_ok_and(|bytes| bytes.len() > 64 * 1024)
            || !self
                .settings_schema
                .get("type")
                .is_some_and(|kind| kind == "object")
        {
            return Err(ProviderPluginError::InvalidSettingsSchema);
        }
        Ok(())
    }
}

impl ProviderPluginBundle {
    pub fn validate(&self) -> Result<(), ProviderPluginError> {
        self.manifest.validate()?;
        if self
            .manifest
            .capabilities
            .contains(&ProviderPluginCapability::Tools)
            && self
                .manifest
                .runtime
                .as_ref()
                .is_none_or(|runtime| runtime.package.is_none())
        {
            return Err(ProviderPluginError::HookCapabilityMismatch);
        }
        if self
            .manifest
            .capabilities
            .contains(&ProviderPluginCapability::GatewayHooks)
            && (self
                .manifest
                .runtime
                .as_ref()
                .is_none_or(|runtime| runtime.package.is_none())
                || !self.manifest.permissions.gateway_hooks)
        {
            return Err(ProviderPluginError::HookCapabilityMismatch);
        }
        if self
            .manifest
            .capabilities
            .contains(&ProviderPluginCapability::Search)
            && self
                .manifest
                .runtime
                .as_ref()
                .is_none_or(|runtime| runtime.package.is_none())
        {
            return Err(ProviderPluginError::HookCapabilityMismatch);
        }
        if self
            .manifest
            .capabilities
            .contains(&ProviderPluginCapability::Search)
            && !self.manifest.permissions.search
        {
            return Err(ProviderPluginError::InvalidGrant);
        }
        for (capability, hook) in [
            (ProviderPluginCapability::Login, &self.hooks.login),
            (ProviderPluginCapability::Models, &self.hooks.models),
            (ProviderPluginCapability::Transport, &self.hooks.transport),
            (ProviderPluginCapability::Quota, &self.hooks.quota),
        ] {
            match (self.manifest.capabilities.contains(&capability), hook) {
                (true, Some(source)) if !source.trim().is_empty() => {
                    if source.len() > MAX_PLUGIN_HOOK_BYTES || source.chars().any(|ch| ch == '\0') {
                        return Err(ProviderPluginError::PackageTooLarge);
                    }
                }
                (true, None) if self.manifest.runtime.is_some() => {}
                (false, None) => {}
                _ => return Err(ProviderPluginError::HookCapabilityMismatch),
            }
        }
        let size = serde_json::to_vec(self)
            .map_err(|_| ProviderPluginError::PackageTooLarge)?
            .len();
        if size > MAX_PLUGIN_PACKAGE_BYTES {
            return Err(ProviderPluginError::PackageTooLarge);
        }
        let needs_network = self.manifest.capabilities.iter().any(|capability| {
            matches!(
                capability,
                ProviderPluginCapability::Login
                    | ProviderPluginCapability::Models
                    | ProviderPluginCapability::Transport
                    | ProviderPluginCapability::Quota
                    | ProviderPluginCapability::GatewayHooks
                    | ProviderPluginCapability::Search
            )
        });
        if needs_network && self.manifest.permissions.network_origins.is_empty() {
            return Err(ProviderPluginError::InvalidNetworkOrigin);
        }
        Ok(())
    }

    pub fn content_sha256(&self) -> Result<String, ProviderPluginError> {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).map_err(|_| ProviderPluginError::PackageTooLarge)?;
        Ok(Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect())
    }
}

impl ProviderPluginRegistry {
    pub fn validate(&self) -> Result<(), ProviderPluginError> {
        if self.plugins.len() > MAX_PROVIDER_PLUGINS {
            return Err(ProviderPluginError::RegistryFull);
        }
        for (id, plugin) in &self.plugins {
            if id != &plugin.bundle.manifest.id {
                return Err(ProviderPluginError::IdMismatch);
            }
            plugin.bundle.validate()?;
            if plugin.content_sha256 != plugin.bundle.content_sha256()? {
                return Err(ProviderPluginError::InvalidMetadata);
            }
            if plugin
                .granted_permissions
                .network_origins
                .iter()
                .any(|origin| {
                    !plugin
                        .bundle
                        .manifest
                        .permissions
                        .network_origins
                        .contains(origin)
                })
                || !plugin
                    .granted_permissions
                    .secret_scopes
                    .is_subset(&plugin.bundle.manifest.permissions.secret_scopes)
                || (plugin.granted_permissions.process_execution
                    && !plugin.bundle.manifest.permissions.process_execution)
                || (plugin.granted_permissions.request_data_access
                    && !plugin.bundle.manifest.permissions.request_data_access)
            {
                return Err(ProviderPluginError::InvalidGrant);
            }
            if !plugin.settings_config.is_object()
                || serde_json::to_vec(&plugin.settings_config)
                    .is_ok_and(|bytes| bytes.len() > 64 * 1024)
            {
                return Err(ProviderPluginError::InvalidSettingsSchema);
            }
        }
        Ok(())
    }

    pub fn install(
        &mut self,
        bundle: ProviderPluginBundle,
        enabled: bool,
    ) -> Result<(), ProviderPluginError> {
        bundle.validate()?;
        let id = bundle.manifest.id.clone();
        if self.plugins.contains_key(&id) {
            return Err(ProviderPluginError::AlreadyInstalled);
        }
        if self.plugins.len() >= MAX_PROVIDER_PLUGINS {
            return Err(ProviderPluginError::RegistryFull);
        }
        let content_sha256 = bundle.content_sha256()?;
        self.plugins.insert(
            id,
            InstalledProviderPlugin {
                bundle,
                enabled,
                granted_permissions: ProviderPluginPermissions::default(),
                settings_config: serde_json::json!({}),
                scheduled_checkin_accounts: BTreeMap::new(),
                content_sha256,
                previous_bundle: None,
            },
        );
        Ok(())
    }

    pub fn update(&mut self, bundle: ProviderPluginBundle) -> Result<(), ProviderPluginError> {
        bundle.validate()?;
        let id = bundle.manifest.id.clone();
        let old = self
            .plugins
            .get(&id)
            .ok_or(ProviderPluginError::NotInstalled)?;
        let old_version = Version::parse(&old.bundle.manifest.version)
            .map_err(|_| ProviderPluginError::InvalidVersion)?;
        let new_version = Version::parse(&bundle.manifest.version)
            .map_err(|_| ProviderPluginError::InvalidVersion)?;
        if new_version < old_version {
            return Err(ProviderPluginError::Downgrade);
        }
        let enabled = old.enabled;
        let settings_config =
            if old.bundle.manifest.settings_schema == bundle.manifest.settings_schema {
                old.settings_config.clone()
            } else {
                serde_json::json!({})
            };
        // Preserve only previously accepted permissions that the new version
        // still requests. New origins or scopes need fresh user consent.
        let granted_permissions = ProviderPluginPermissions {
            process_execution: old.granted_permissions.process_execution
                && bundle.manifest.permissions.process_execution,
            request_data_access: old.granted_permissions.request_data_access
                && bundle.manifest.permissions.request_data_access,
            gateway_hooks: old.granted_permissions.gateway_hooks
                && bundle.manifest.permissions.gateway_hooks,
            search: old.granted_permissions.search && bundle.manifest.permissions.search,
            network_origins: old
                .granted_permissions
                .network_origins
                .iter()
                .filter(|origin| bundle.manifest.permissions.network_origins.contains(origin))
                .cloned()
                .collect(),
            secret_scopes: old
                .granted_permissions
                .secret_scopes
                .intersection(&bundle.manifest.permissions.secret_scopes)
                .copied()
                .collect(),
        };
        let content_sha256 = bundle.content_sha256()?;
        let previous_bundle = Some(old.bundle.clone());
        self.plugins.insert(
            id,
            InstalledProviderPlugin {
                bundle,
                enabled,
                granted_permissions,
                settings_config,
                scheduled_checkin_accounts: old.scheduled_checkin_accounts.clone(),
                content_sha256,
                previous_bundle,
            },
        );
        Ok(())
    }

    pub fn rollback(
        &mut self,
        id: &str,
        permissions_confirmed: bool,
    ) -> Result<(), ProviderPluginError> {
        let current = self
            .plugins
            .get(id)
            .ok_or(ProviderPluginError::NotInstalled)?;
        let bundle = current
            .previous_bundle
            .clone()
            .ok_or(ProviderPluginError::InvalidVersion)?;
        bundle.validate()?;
        let old_grants = &current.granted_permissions;
        let requested = &bundle.manifest.permissions;
        let permission_expansion = (requested.process_execution && !old_grants.process_execution)
            || (requested.request_data_access && !old_grants.request_data_access)
            || (requested.gateway_hooks && !old_grants.gateway_hooks)
            || (requested.search && !old_grants.search)
            || requested
                .network_origins
                .iter()
                .any(|origin| !old_grants.network_origins.contains(origin))
            || !requested.secret_scopes.is_subset(&old_grants.secret_scopes);
        if permission_expansion && !permissions_confirmed {
            return Err(ProviderPluginError::InvalidGrant);
        }
        let granted_permissions = if permissions_confirmed {
            requested.clone()
        } else {
            ProviderPluginPermissions {
                process_execution: old_grants.process_execution && requested.process_execution,
                request_data_access: old_grants.request_data_access
                    && requested.request_data_access,
                gateway_hooks: old_grants.gateway_hooks && requested.gateway_hooks,
                search: old_grants.search && requested.search,
                network_origins: old_grants
                    .network_origins
                    .iter()
                    .filter(|origin| requested.network_origins.contains(origin))
                    .cloned()
                    .collect(),
                secret_scopes: old_grants
                    .secret_scopes
                    .intersection(&requested.secret_scopes)
                    .copied()
                    .collect(),
            }
        };
        let restored = InstalledProviderPlugin {
            content_sha256: bundle.content_sha256()?,
            previous_bundle: Some(current.bundle.clone()),
            bundle,
            enabled: current.enabled,
            granted_permissions,
            settings_config: current.settings_config.clone(),
            scheduled_checkin_accounts: current.scheduled_checkin_accounts.clone(),
        };
        self.plugins.insert(id.to_owned(), restored);
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), ProviderPluginError> {
        self.plugins
            .get_mut(id)
            .ok_or(ProviderPluginError::NotInstalled)?
            .enabled = enabled;
        Ok(())
    }

    /// Store user-approved permissions, restricted to the package request.
    pub fn grant_requested_permissions(
        &mut self,
        id: &str,
        approved: bool,
    ) -> Result<(), ProviderPluginError> {
        let plugin = self
            .plugins
            .get_mut(id)
            .ok_or(ProviderPluginError::NotInstalled)?;
        plugin.granted_permissions = if approved {
            plugin.bundle.manifest.permissions.clone()
        } else {
            ProviderPluginPermissions::default()
        };
        Ok(())
    }

    pub fn set_settings(
        &mut self,
        id: &str,
        settings: serde_json::Value,
    ) -> Result<(), ProviderPluginError> {
        if !settings.is_object()
            || serde_json::to_vec(&settings).is_ok_and(|bytes| bytes.len() > 64 * 1024)
        {
            return Err(ProviderPluginError::InvalidSettingsSchema);
        }
        let plugin = self
            .plugins
            .get_mut(id)
            .ok_or(ProviderPluginError::NotInstalled)?;
        plugin.settings_config = settings;
        Ok(())
    }

    /// Runs one declared hook only for an installed and enabled plugin.
    /// Callers must pass only plugin-scoped settings/account material here.
    pub fn run_hook(
        &self,
        id: &str,
        capability: ProviderPluginCapability,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, ProviderPluginError> {
        let plugin = self
            .plugins
            .get(id)
            .ok_or(ProviderPluginError::NotInstalled)?;
        if !plugin.enabled {
            return Err(ProviderPluginError::Disabled);
        }
        let state = self
            .plan([
                "core".to_owned(),
                "settings".to_owned(),
                "providers".to_owned(),
                "gateway".to_owned(),
            ])
            .into_iter()
            .find(|entry| entry.id == id)
            .map(|entry| entry.state);
        if state != Some(ProviderPluginState::Active) {
            return Err(ProviderPluginError::DependencyMissing);
        }
        run_hook_with_permissions(
            &plugin.bundle,
            capability,
            input,
            &plugin.granted_permissions,
        )
    }

    pub fn remove(&mut self, id: &str) -> Result<InstalledProviderPlugin, ProviderPluginError> {
        if self
            .plugins
            .values()
            .any(|plugin| plugin.enabled && plugin.bundle.manifest.requires.contains(id))
        {
            return Err(ProviderPluginError::RequiredByAnotherPlugin);
        }
        self.plugins
            .remove(id)
            .ok_or(ProviderPluginError::NotInstalled)
    }

    /// Reconcile the enabled set without executing code. Plugins activate only when
    /// their requested services are available from core or an active plugin.
    pub fn plan(
        &self,
        core_services: impl IntoIterator<Item = String>,
    ) -> Vec<ProviderPluginPlanEntry> {
        let mut services: BTreeSet<String> = core_services.into_iter().collect();
        let mut states = BTreeMap::new();
        for (id, plugin) in &self.plugins {
            if !plugin.enabled {
                states.insert(id.clone(), ProviderPluginState::Off);
            }
        }
        let mut unresolved: BTreeSet<String> = self
            .plugins
            .iter()
            .filter(|(_, plugin)| plugin.enabled)
            .map(|(id, _)| id.clone())
            .collect();
        loop {
            let ready: Vec<String> = unresolved
                .iter()
                .filter(|id| {
                    self.plugins[*id]
                        .bundle
                        .manifest
                        .requires
                        .iter()
                        .all(|requirement| services.contains(requirement))
                })
                .cloned()
                .collect();
            if ready.is_empty() {
                break;
            }
            for id in ready {
                unresolved.remove(&id);
                let plugin = &self.plugins[&id];
                services.extend(plugin.bundle.manifest.provides.iter().cloned());
                states.insert(id, ProviderPluginState::Active);
            }
        }
        for id in unresolved {
            let plugin = &self.plugins[&id];
            let missing_services = plugin
                .bundle
                .manifest
                .requires
                .difference(&services)
                .cloned()
                .collect();
            states.insert(id, ProviderPluginState::Pending { missing_services });
        }
        states
            .into_iter()
            .map(|(id, state)| ProviderPluginPlanEntry { id, state })
            .collect()
    }
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_PLUGIN_ID_BYTES
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, b'-' | b'_'))
}

fn valid_service_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'.' | b'-' | b'_'))
}

fn normalize_network_origin(value: &str) -> Option<String> {
    let parsed = Url::parse(value).ok()?;
    if parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !matches!(parsed.path(), "" | "/")
    {
        return None;
    }
    let host = parsed.host_str()?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || parsed.host().is_some_and(|host| {
            matches!(host, url::Host::Ipv4(ip) if ip.is_loopback())
                || matches!(host, url::Host::Ipv6(ip) if ip.is_loopback())
        });
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return None;
    }
    let mut origin = format!("{}://{}", parsed.scheme(), parsed.host_str()?);
    if let Some(port) = parsed.port() {
        origin.push(':');
        origin.push_str(&port.to_string());
    }
    Some(origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn package(
        id: &str,
        version: &str,
        capabilities: &[ProviderPluginCapability],
    ) -> ProviderPluginBundle {
        let capabilities: BTreeSet<_> = capabilities.iter().copied().collect();
        let permissions = ProviderPluginPermissions {
            process_execution: false,
            request_data_access: capabilities.contains(&ProviderPluginCapability::Transport),
            gateway_hooks: false,
            search: capabilities.contains(&ProviderPluginCapability::Search),
            network_origins: if capabilities.iter().any(|capability| {
                matches!(
                    capability,
                    ProviderPluginCapability::Login
                        | ProviderPluginCapability::Models
                        | ProviderPluginCapability::Transport
                        | ProviderPluginCapability::Quota
                )
            }) {
                vec!["https://api.example.test".into()]
            } else {
                Vec::new()
            },
            secret_scopes: if capabilities.iter().any(|capability| {
                matches!(
                    capability,
                    ProviderPluginCapability::Login
                        | ProviderPluginCapability::Models
                        | ProviderPluginCapability::Transport
                        | ProviderPluginCapability::Quota
                )
            }) {
                BTreeSet::from([ProviderPluginSecretScope::PluginAccounts])
            } else {
                BTreeSet::new()
            },
        };
        ProviderPluginBundle {
            manifest: ProviderPluginManifest {
                id: id.into(),
                name: "Example Provider".into(),
                version: version.into(),
                api: "^1.0".into(),
                runtime: None,
                description: "Example provider plugin".into(),
                base_url: capabilities
                    .contains(&ProviderPluginCapability::Transport)
                    .then(|| "https://api.example.test/v1".into()),
                requires: BTreeSet::new(),
                provides: BTreeSet::new(),
                capabilities: capabilities.clone(),
                permissions,
                settings_schema: empty_settings_schema(),
            },
            hooks: ProviderPluginHooks {
                login: capabilities
                    .contains(&ProviderPluginCapability::Login)
                    .then(|| "(account, context) => account".into()),
                models: capabilities
                    .contains(&ProviderPluginCapability::Models)
                    .then(|| "(account, context) => []".into()),
                transport: capabilities
                    .contains(&ProviderPluginCapability::Transport)
                    .then(|| "(request, context) => request".into()),
                quota: None,
            },
        }
    }

    #[test]
    fn scheduled_checkin_opt_ins_default_off_and_survive_updates() {
        let mut registry = ProviderPluginRegistry::default();
        registry
            .install(
                package(
                    "example-provider",
                    "1.0.0",
                    &[ProviderPluginCapability::Login],
                ),
                true,
            )
            .unwrap();
        assert!(registry.plugins["example-provider"]
            .scheduled_checkin_accounts
            .is_empty());

        registry
            .plugins
            .get_mut("example-provider")
            .unwrap()
            .scheduled_checkin_accounts
            .entry("provider-a".into())
            .or_default()
            .insert("account-a".into());
        registry
            .update(package(
                "example-provider",
                "1.1.0",
                &[ProviderPluginCapability::Login],
            ))
            .unwrap();
        assert_eq!(
            registry.plugins["example-provider"].scheduled_checkin_accounts["provider-a"],
            BTreeSet::from(["account-a".to_owned()])
        );

        let mut stored = serde_json::to_value(&registry.plugins["example-provider"]).unwrap();
        stored
            .as_object_mut()
            .unwrap()
            .remove("scheduledCheckinAccounts");
        let old: InstalledProviderPlugin = serde_json::from_value(stored).unwrap();
        assert!(old.scheduled_checkin_accounts.is_empty());
    }

    #[test]
    fn provider_hook_runs_in_quickjs_with_json_input() {
        let mut plugin = package(
            "example-provider",
            "1.0.0",
            &[ProviderPluginCapability::Models],
        );
        plugin.hooks.models = Some("(input, host) => [{id: input.account + '-model'}]".into());
        assert_eq!(
            run_hook(
                &plugin,
                ProviderPluginCapability::Models,
                &json!({"account":"demo"})
            )
            .unwrap(),
            json!([{"id":"demo-model"}])
        );
    }

    #[test]
    fn provider_hook_cannot_fetch_an_ungranted_origin() {
        let mut plugin = package(
            "example-provider",
            "1.0.0",
            &[ProviderPluginCapability::Transport],
        );
        plugin.hooks.transport =
            Some("(input, host) => host.fetch({url:'https://not-granted.example/data'})".into());
        assert_eq!(
            run_hook(&plugin, ProviderPluginCapability::Transport, &json!({})),
            Err(ProviderPluginError::HookFailed)
        );
    }

    #[test]
    fn disabled_provider_plugins_do_not_execute_hooks() {
        let mut registry = ProviderPluginRegistry::default();
        registry
            .install(
                package(
                    "example-provider",
                    "1.0.0",
                    &[ProviderPluginCapability::Models],
                ),
                false,
            )
            .unwrap();
        assert_eq!(
            registry.run_hook(
                "example-provider",
                ProviderPluginCapability::Models,
                &json!({"account":"demo"})
            ),
            Err(ProviderPluginError::Disabled)
        );
    }

    #[test]
    fn validates_host_api_capabilities_and_exact_origins() {
        let mut plugin = package(
            "example-provider",
            "1.0.0",
            &[ProviderPluginCapability::Transport],
        );
        assert!(plugin.validate().is_ok());
        plugin.manifest.api = "^2.0".into();
        assert_eq!(plugin.validate(), Err(ProviderPluginError::IncompatibleApi));
        plugin.manifest.api = "^1.0".into();
        plugin.manifest.permissions.network_origins = vec!["https://api.example.test/path".into()];
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::InvalidNetworkOrigin)
        );
        plugin.manifest.permissions.network_origins = vec!["https://user:pass@example.test".into()];
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::InvalidNetworkOrigin)
        );
        plugin.manifest.permissions.network_origins = vec!["https://api.example.test".into()];
        plugin.manifest.base_url = Some("https://user:pass@api.example.test/v1?token=x".into());
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::InvalidNetworkOrigin)
        );
    }

    #[test]
    fn rejects_http_except_loopback_and_requires_hooks_for_capabilities() {
        let mut plugin = package(
            "example-provider",
            "1.0.0",
            &[ProviderPluginCapability::Transport],
        );
        plugin.manifest.permissions.network_origins = vec!["http://api.example.test".into()];
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::InvalidNetworkOrigin)
        );
        plugin.manifest.permissions.network_origins = vec!["http://127.0.0.1:8080".into()];
        plugin.manifest.base_url = Some("http://127.0.0.1:8080/v1".into());
        assert!(plugin.validate().is_ok());
        plugin.hooks.transport = None;
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::HookCapabilityMismatch)
        );
    }

    #[test]
    fn registry_preserves_enable_state_on_update_and_rejects_downgrade() {
        let mut registry = ProviderPluginRegistry::default();
        registry
            .install(
                package(
                    "example-provider",
                    "1.0.0",
                    &[ProviderPluginCapability::Transport],
                ),
                true,
            )
            .unwrap();
        registry
            .update(package(
                "example-provider",
                "1.1.0",
                &[ProviderPluginCapability::Transport],
            ))
            .unwrap();
        assert!(registry.plugins["example-provider"].enabled);
        assert_eq!(
            registry.update(package(
                "example-provider",
                "1.0.1",
                &[ProviderPluginCapability::Transport]
            )),
            Err(ProviderPluginError::Downgrade)
        );
        assert_eq!(
            registry
                .remove("example-provider")
                .unwrap()
                .bundle
                .manifest
                .version,
            "1.1.0"
        );
    }

    #[test]
    fn manifest_permissions_are_requests_until_explicitly_granted() {
        let mut registry = ProviderPluginRegistry::default();
        registry
            .install(
                package(
                    "example-provider",
                    "1.0.0",
                    &[ProviderPluginCapability::Transport],
                ),
                true,
            )
            .unwrap();
        assert!(registry.plugins["example-provider"]
            .granted_permissions
            .network_origins
            .is_empty());

        registry
            .grant_requested_permissions("example-provider", true)
            .unwrap();
        assert_eq!(
            registry.plugins["example-provider"]
                .granted_permissions
                .network_origins,
            vec!["https://api.example.test"]
        );
        registry.validate().unwrap();
    }

    #[test]
    fn update_keeps_only_old_grants_that_new_manifest_still_requests() {
        let mut registry = ProviderPluginRegistry::default();
        registry
            .install(
                package(
                    "example-provider",
                    "1.0.0",
                    &[ProviderPluginCapability::Transport],
                ),
                true,
            )
            .unwrap();
        registry
            .grant_requested_permissions("example-provider", true)
            .unwrap();
        let mut updated = package(
            "example-provider",
            "1.1.0",
            &[ProviderPluginCapability::Transport],
        );
        updated
            .manifest
            .permissions
            .network_origins
            .push("https://login.example.test".into());
        registry.update(updated).unwrap();
        assert_eq!(
            registry.plugins["example-provider"]
                .granted_permissions
                .network_origins,
            vec!["https://api.example.test"]
        );
        registry
            .grant_requested_permissions("example-provider", true)
            .unwrap();
        assert_eq!(
            registry.plugins["example-provider"]
                .granted_permissions
                .network_origins
                .len(),
            2
        );
    }

    #[test]
    fn lifecycle_plan_resolves_core_and_plugin_services_without_running_code() {
        let mut registry = ProviderPluginRegistry::default();
        let mut source = package("source", "1.0.0", &[ProviderPluginCapability::Models]);
        source.hooks = ProviderPluginHooks {
            models: Some("(account) => []".into()),
            ..Default::default()
        };
        source
            .manifest
            .provides
            .insert("provider.models.source".into());
        registry.install(source, true).unwrap();
        let mut transport = package("transport", "1.0.0", &[ProviderPluginCapability::Transport]);
        transport
            .manifest
            .requires
            .insert("provider.models.source".into());
        registry.install(transport, true).unwrap();
        let plan = registry.plan(["core.providers".into()]);
        assert_eq!(
            plan.iter()
                .find(|entry| entry.id == "source")
                .unwrap()
                .state,
            ProviderPluginState::Active
        );
        assert_eq!(
            plan.iter()
                .find(|entry| entry.id == "transport")
                .unwrap()
                .state,
            ProviderPluginState::Active
        );
    }

    #[test]
    fn settings_schema_must_be_an_object_schema() {
        let mut plugin = package(
            "example-provider",
            "1.0.0",
            &[ProviderPluginCapability::Transport],
        );
        plugin.manifest.settings_schema = json!({"type":"string"});
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::InvalidSettingsSchema)
        );
    }

    #[test]
    fn runtime_packages_require_process_grant_and_may_implement_capabilities_over_rpc() {
        let mut plugin = package(
            "runtime-provider",
            "1.0.0",
            &[
                ProviderPluginCapability::Login,
                ProviderPluginCapability::Models,
            ],
        );
        plugin.manifest.runtime = Some(ProviderPluginRuntime {
            command: if cfg!(windows) {
                r"C:\provider-plugin-host.exe".into()
            } else {
                "/usr/bin/provider-plugin-host".into()
            },
            args: vec!["--stdio".into()],
            package: None,
        });
        plugin.manifest.permissions.process_execution = false;
        plugin.hooks.login = None;
        plugin.hooks.models = None;
        assert_eq!(
            plugin.validate(),
            Err(ProviderPluginError::RuntimePermissionRequired)
        );

        plugin.manifest.permissions.process_execution = true;
        assert!(plugin.validate().is_ok());

        plugin.manifest.runtime = None;
        assert_eq!(plugin.validate(), Err(ProviderPluginError::InvalidGrant));
    }
}
