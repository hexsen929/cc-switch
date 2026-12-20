//! Versioned manifests and lifecycle planning for gateway Provider plugins.
//!
//! This module deliberately defines the wire contract and validates installed
//! bundles without executing plugin code. The host can later load these bundles
//! behind an explicit capability and permission boundary.
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProviderPluginCapability {
    Login,
    Models,
    Transport,
    Quota,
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
    /// Exact origins only. Wildcards, paths, credentials, queries, and fragments are rejected.
    #[serde(default)]
    pub network_origins: Vec<String>,
    /// Secrets are namespaced to this plugin. The host never grants global settings access.
    #[serde(default)]
    pub secret_scopes: BTreeSet<ProviderPluginSecretScope>,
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
    #[serde(default)]
    pub description: String,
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
    /// SHA-256 of canonical serialized bundle bytes at installation time.
    pub content_sha256: String,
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
    #[error("Provider plugin requests a secret scope without account or settings capability")]
    InvalidSecretScope,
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
    #[error("Provider plugin id does not match installed package")]
    IdMismatch,
    #[error("Provider plugin downgrade is not allowed")]
    Downgrade,
    #[error("Provider plugin is required by another installed plugin")]
    RequiredByAnotherPlugin,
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
        if !self.permissions.secret_scopes.is_empty()
            && !self.capabilities.contains(&ProviderPluginCapability::Login)
            && !self
                .capabilities
                .contains(&ProviderPluginCapability::Models)
            && !self
                .capabilities
                .contains(&ProviderPluginCapability::Transport)
            && !self.capabilities.contains(&ProviderPluginCapability::Quota)
        {
            return Err(ProviderPluginError::InvalidSecretScope);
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
                    | ProviderPluginCapability::Transport
                    | ProviderPluginCapability::Quota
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
                content_sha256,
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
        let content_sha256 = bundle.content_sha256()?;
        self.plugins.insert(
            id,
            InstalledProviderPlugin {
                bundle,
                enabled,
                content_sha256,
            },
        );
        Ok(())
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), ProviderPluginError> {
        self.plugins
            .get_mut(id)
            .ok_or(ProviderPluginError::NotInstalled)?
            .enabled = enabled;
        Ok(())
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
            network_origins: if capabilities.contains(&ProviderPluginCapability::Transport) {
                vec!["https://api.example.test".into()]
            } else {
                Vec::new()
            },
            secret_scopes: if capabilities.contains(&ProviderPluginCapability::Transport) {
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
                description: "Example provider plugin".into(),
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
}
