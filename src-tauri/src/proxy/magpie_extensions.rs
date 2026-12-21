//! Bounded discovery and validation of Magpie community-package extensions.
//!
//! This module only reads `package.json` and resolves declared package files.
//! It does not execute code, start services, create web views, or grant the
//! extension any access to CC Switch state. Runtime adapters can consume the
//! validated descriptors while keeping their own permission and lifecycle
//! policies.

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};

use serde::Serialize;
use serde_json::Value;
use thiserror::Error;

pub const MAX_PACKAGE_JSON_BYTES: usize = 256 * 1024;
pub const MAX_PAGE_PANELS: usize = 8;
pub const MAX_PAGE_ACTIONS: usize = 8;
pub const MAX_PRIVACY_CATEGORIES: usize = 64;

/// Magpie's page bridge reads that contain no API keys, credentials, or
/// account identifiers. Unknown permission names are ignored as Magpie does.
pub const MAGPIE_PAGE_READS: [&str; 3] = ["usage:summary", "usage:day", "providers:list"];

const MAX_PACKAGE_NAME_BYTES: usize = 256;
const MAX_TITLE_BYTES: usize = 256;
const MAX_PATH_BYTES: usize = 1024;
const MAX_LAUNCHER_ARGS: usize = 64;
const MAX_LAUNCHER_ARG_BYTES: usize = 4096;
const MAX_TOTAL_LAUNCHER_ARG_BYTES: usize = 16 * 1024;
const MAX_LOCALIZED_ENTRIES: usize = 16;
const MAX_ACTION_ID_BYTES: usize = 40;
const MAX_CATEGORY_ID_BYTES: usize = 64;
const MAX_PRIVACY_LABEL_BYTES: usize = 24;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MagpieExtensionError {
    #[error("package.json exceeds the 262144-byte manifest limit")]
    ManifestTooLarge,
    #[error("could not read package.json: {0}")]
    ReadManifest(String),
    #[error("package.json is not a JSON object: {0}")]
    InvalidJson(String),
    #[error("package directory is unavailable: {0}")]
    InvalidPackageDirectory(String),
    #[error("invalid Magpie extension descriptor at {field}: {reason}")]
    InvalidDescriptor { field: String, reason: String },
    #[error("declared package file is unavailable or outside the package: {0}")]
    InvalidPackageFile(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageExtensions {
    pub package_name: Option<String>,
    pub package_version: Option<String>,
    pub has_host_entry: bool,
    pub page: Option<PageDescriptor>,
    pub panels: Vec<PanelDescriptor>,
    pub actions: Vec<ActionDescriptor>,
    /// Read-only Magpie Page APIs requested in `magpie.permissions`.
    pub permissions: Vec<String>,
    /// Declarative gateway middleware and asynchronous hook entry files.
    pub middleware: Option<PackageFile>,
    pub hooks: Option<PackageFile>,
    pub agent: Option<PackageFile>,
    pub privacy_models: Option<PrivacyModelsDescriptor>,
    pub privacy_rules: Option<PrivacyRulesDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageFile {
    /// The manifest spelling, normalized to slash-separated relative form.
    pub relative: String,
    /// Canonical path inside the package, ready for a later adapter to open.
    #[serde(skip)]
    pub resolved: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDescriptor {
    pub title: String,
    pub titles: BTreeMap<String, String>,
    pub file: PackageFile,
    pub icon: Option<PackageFile>,
    pub replaces: Option<String>,
    pub service: Option<PageServiceDescriptor>,
    pub keep_alive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageServiceDescriptor {
    pub port: u16,
    pub option: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelDescriptor {
    pub slot: String,
    pub title: String,
    pub titles: BTreeMap<String, String>,
    pub file: PackageFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionDescriptor {
    pub id: String,
    pub menu: ActionMenu,
    pub title: String,
    pub titles: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionMenu {
    Provider,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyModelsDescriptor {
    pub launcher: PluginLauncher,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyRulesDescriptor {
    pub launcher: PluginLauncher,
    pub name: LocalizedText,
    pub summary: LocalizedText,
    pub categories: Vec<PrivacyCategoryDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLauncher {
    /// Original command token. A bare executable name is resolved by the
    /// eventual runtime's controlled PATH. Magpie privacy models may also
    /// name an absolute external executable. Other path-like commands must
    /// resolve to a regular file inside this package.
    pub command: String,
    pub package_file: Option<PackageFile>,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyCategoryDescriptor {
    pub id: String,
    pub name: LocalizedText,
    pub summary: LocalizedText,
    pub label: String,
    pub enabled_by_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalizedText {
    /// Language tags are kept as declared. Runtime display code should apply
    /// its own deterministic locale fallback policy.
    pub values: BTreeMap<String, String>,
}

/// Read a package's `package.json` with a hard size limit, then validate all
/// Magpie extension descriptors found in its `magpie` object.
pub fn read_package_extensions(
    package_dir: impl AsRef<Path>,
) -> Result<PackageExtensions, MagpieExtensionError> {
    let root = package_dir
        .as_ref()
        .canonicalize()
        .map_err(|error| MagpieExtensionError::InvalidPackageDirectory(error.to_string()))?;
    let manifest_path = root.join("package.json");
    let manifest_real = manifest_path
        .canonicalize()
        .map_err(|error| MagpieExtensionError::ReadManifest(error.to_string()))?;
    if !manifest_real.starts_with(&root)
        || !manifest_real
            .metadata()
            .is_ok_and(|metadata| metadata.is_file())
    {
        return Err(MagpieExtensionError::InvalidPackageFile(
            "package.json".to_owned(),
        ));
    }
    let file = File::open(&manifest_real)
        .map_err(|error| MagpieExtensionError::ReadManifest(error.to_string()))?;
    let mut bytes = Vec::with_capacity(8192);
    file.take((MAX_PACKAGE_JSON_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| MagpieExtensionError::ReadManifest(error.to_string()))?;
    if bytes.len() > MAX_PACKAGE_JSON_BYTES {
        return Err(MagpieExtensionError::ManifestTooLarge);
    }
    parse_package_extensions(root, &bytes)
}

/// Parse and validate a bounded package manifest against its package folder.
///
/// Declared assets must already exist, be regular files, and resolve beneath
/// the canonical package directory. `./` prefixes are accepted, while parent
/// traversal, absolute paths, Windows separators, and escaping symlinks are
/// rejected on every host platform.
pub fn parse_package_extensions(
    package_dir: impl AsRef<Path>,
    bytes: &[u8],
) -> Result<PackageExtensions, MagpieExtensionError> {
    if bytes.len() > MAX_PACKAGE_JSON_BYTES {
        return Err(MagpieExtensionError::ManifestTooLarge);
    }
    let root = package_dir
        .as_ref()
        .canonicalize()
        .map_err(|error| MagpieExtensionError::InvalidPackageDirectory(error.to_string()))?;
    if !root.is_dir() {
        return Err(MagpieExtensionError::InvalidPackageDirectory(
            "path is not a directory".to_owned(),
        ));
    }
    let document: Value = serde_json::from_slice(bytes)
        .map_err(|error| MagpieExtensionError::InvalidJson(error.to_string()))?;
    let top = document.as_object().ok_or_else(|| {
        MagpieExtensionError::InvalidJson("top-level value must be an object".to_owned())
    })?;
    let package_name = optional_bounded_string(top.get("name"), "name", MAX_PACKAGE_NAME_BYTES)?;
    let package_version =
        optional_bounded_string(top.get("version"), "version", MAX_PACKAGE_NAME_BYTES)?;
    let has_host_entry = top
        .get("main")
        .and_then(Value::as_str)
        .is_some_and(|main| !main.trim().is_empty())
        || top.get("exports").is_some_and(|exports| !exports.is_null());

    let Some(magpie) = top.get("magpie") else {
        return Ok(PackageExtensions {
            package_name,
            package_version,
            has_host_entry,
            page: None,
            panels: Vec::new(),
            actions: Vec::new(),
            permissions: Vec::new(),
            middleware: None,
            hooks: None,
            agent: None,
            privacy_models: None,
            privacy_rules: None,
        });
    };
    if magpie.is_null() {
        return Ok(PackageExtensions {
            package_name,
            package_version,
            has_host_entry,
            page: None,
            panels: Vec::new(),
            actions: Vec::new(),
            permissions: Vec::new(),
            middleware: None,
            hooks: None,
            agent: None,
            privacy_models: None,
            privacy_rules: None,
        });
    }
    let magpie = magpie
        .as_object()
        .ok_or_else(|| invalid("magpie", "must be an object"))?;

    let page = magpie
        .get("page")
        .filter(|value| !value.is_null())
        .map(|value| parse_page(&root, value))
        .transpose()?;
    let panels = parse_panels(&root, magpie.get("panels"))?;
    let actions = parse_actions(magpie.get("actions"), page.is_some())?;
    let permissions = parse_page_permissions(magpie.get("permissions"))?;
    let middleware = magpie
        .get("middleware")
        .filter(|value| !value.is_null())
        .or_else(|| magpie.get("gateway"))
        .filter(|value| !value.is_null())
        .map(|value| resolve_script_file(&root, value, "magpie.middleware", false))
        .transpose()?;
    let hooks = magpie
        .get("hooks")
        .filter(|value| !value.is_null())
        .map(|value| resolve_script_file(&root, value, "magpie.hooks", true))
        .transpose()?;
    let agent = magpie
        .get("agent")
        .filter(|value| !value.is_null())
        .map(|value| {
            let relative = value
                .as_str()
                .ok_or_else(|| invalid("magpie.agent", "must be a package-relative file path"))?;
            resolve_package_file(&root, relative, "magpie.agent")
        })
        .transpose()?;

    let privacy_models = magpie
        .get("privacyModels")
        .filter(|value| !value.is_null())
        .map(|value| parse_privacy_models(&root, value))
        .transpose()?;
    let privacy_rules = magpie
        .get("privacyRules")
        .filter(|value| !value.is_null())
        .map(|value| parse_privacy_rules(&root, value))
        .transpose()?;
    Ok(PackageExtensions {
        package_name,
        package_version,
        has_host_entry,
        page,
        panels,
        actions,
        permissions,
        middleware,
        hooks,
        agent,
        privacy_models,
        privacy_rules,
    })
}

fn resolve_script_file(
    root: &Path,
    value: &Value,
    field: &str,
    allow_typescript: bool,
) -> Result<PackageFile, MagpieExtensionError> {
    let path = value
        .as_str()
        .ok_or_else(|| invalid(field, "must be a package-relative script path"))?;
    let file = resolve_package_file(root, path, field)?;
    let extension = file
        .relative
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let valid = matches!(extension.as_str(), "js" | "mjs")
        || (allow_typescript && matches!(extension.as_str(), "ts" | "mts"));
    if !valid {
        return Err(invalid(
            field,
            "must point to a JavaScript or TypeScript module",
        ));
    }
    Ok(file)
}

fn parse_page(root: &Path, value: &Value) -> Result<PageDescriptor, MagpieExtensionError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("magpie.page", "must be an object"))?;
    let title = optional_string(object.get("title"), "magpie.page.title", MAX_TITLE_BYTES)?;
    let titles = parse_localized_map(object.get("titles"), "magpie.page.titles", MAX_TITLE_BYTES)?;
    let file = resolve_html_file(root, object.get("file"), "magpie.page.file")?;
    let icon = object
        .get("icon")
        .filter(|value| !value.is_null())
        .map(|value| {
            let path = value
                .as_str()
                .ok_or_else(|| invalid("magpie.page.icon", "must be a relative file path"))?;
            let icon = resolve_package_file(root, path, "magpie.page.icon")?;
            let page_parent = file
                .resolved
                .parent()
                .ok_or_else(|| MagpieExtensionError::InvalidPackageFile(path.to_owned()))?;
            if !icon.resolved.starts_with(page_parent) {
                return Err(MagpieExtensionError::InvalidPackageFile(path.to_owned()));
            }
            Ok(icon)
        })
        .transpose()?;
    let replaces = object
        .get("replaces")
        .filter(|value| !value.is_null())
        .map(|value| {
            let replacement = value
                .as_str()
                .ok_or_else(|| invalid("magpie.page.replaces", "must be a string"))?
                .trim();
            if !matches!(replacement, "sessions" | "library" | "routing" | "usage") {
                return Err(invalid("magpie.page.replaces", "unsupported built-in page"));
            }
            Ok(replacement.to_owned())
        })
        .transpose()?;
    let service = object
        .get("service")
        .filter(|value| !value.is_null())
        .map(parse_page_service)
        .transpose()?;
    let keep_alive = match object.get("keepAlive") {
        None => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(invalid("magpie.page.keepAlive", "must be a boolean")),
    };
    Ok(PageDescriptor {
        title,
        titles,
        file,
        icon,
        replaces,
        service,
        keep_alive,
    })
}

fn parse_page_service(value: &Value) -> Result<PageServiceDescriptor, MagpieExtensionError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("magpie.page.service", "must be an object"))?;
    let port = object
        .get("port")
        .and_then(Value::as_u64)
        .filter(|port| (1..=u16::MAX as u64).contains(port))
        .ok_or_else(|| {
            invalid(
                "magpie.page.service.port",
                "must be an integer from 1 to 65535",
            )
        })? as u16;
    let option = object
        .get("option")
        .filter(|value| !value.is_null())
        .map(|value| {
            let option = value
                .as_str()
                .ok_or_else(|| invalid("magpie.page.service.option", "must be a string"))?
                .trim();
            validate_text(option, "magpie.page.service.option", 64, false)?;
            Ok(option.to_owned())
        })
        .transpose()?;
    Ok(PageServiceDescriptor { port, option })
}

fn parse_panels(
    root: &Path,
    value: Option<&Value>,
) -> Result<Vec<PanelDescriptor>, MagpieExtensionError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let panels = value
        .as_array()
        .ok_or_else(|| invalid("magpie.panels", "must be an array"))?;
    if panels.len() > MAX_PAGE_PANELS {
        return Err(invalid("magpie.panels", "contains too many panel entries"));
    }
    let mut output = Vec::with_capacity(panels.len());
    for (index, panel) in panels.iter().enumerate() {
        let field = format!("magpie.panels[{index}]");
        let object = panel
            .as_object()
            .ok_or_else(|| invalid(&field, "must be an object"))?;
        let slot = bounded_string(object.get("slot"), &format!("{field}.slot"), 32)?;
        if !matches!(slot.as_str(), "agents" | "usage" | "settings" | "provider") {
            return Err(invalid(&format!("{field}.slot"), "unsupported panel slot"));
        }
        let title = optional_string(
            object.get("title"),
            &format!("{field}.title"),
            MAX_TITLE_BYTES,
        )?;
        let titles = parse_localized_map(
            object.get("titles"),
            &format!("{field}.titles"),
            MAX_TITLE_BYTES,
        )?;
        let file = resolve_html_file(root, object.get("file"), &format!("{field}.file"))?;
        output.push(PanelDescriptor {
            slot,
            title,
            titles,
            file,
        });
    }
    Ok(output)
}

fn parse_actions(
    value: Option<&Value>,
    has_page: bool,
) -> Result<Vec<ActionDescriptor>, MagpieExtensionError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let actions = value
        .as_array()
        .ok_or_else(|| invalid("magpie.actions", "must be an array"))?;
    if actions.len() > MAX_PAGE_ACTIONS {
        return Err(invalid(
            "magpie.actions",
            "contains too many action entries",
        ));
    }
    if !actions.is_empty() && !has_page {
        return Err(invalid("magpie.actions", "requires a page descriptor"));
    }
    let mut output = Vec::with_capacity(actions.len());
    for (index, action) in actions.iter().enumerate() {
        let field = format!("magpie.actions[{index}]");
        let object = action
            .as_object()
            .ok_or_else(|| invalid(&field, "must be an object"))?;
        let id = bounded_string(
            object.get("id"),
            &format!("{field}.id"),
            MAX_ACTION_ID_BYTES,
        )?;
        if !valid_action_id(&id) || output.iter().any(|entry: &ActionDescriptor| entry.id == id) {
            return Err(invalid(
                &format!("{field}.id"),
                "invalid or duplicate action id",
            ));
        }
        let menu = match bounded_string(object.get("menu"), &format!("{field}.menu"), 16)?.as_str()
        {
            "provider" => ActionMenu::Provider,
            "agent" => ActionMenu::Agent,
            _ => {
                return Err(invalid(
                    &format!("{field}.menu"),
                    "must be provider or agent",
                ))
            }
        };
        let title = optional_string(
            object.get("title"),
            &format!("{field}.title"),
            MAX_TITLE_BYTES,
        )?;
        let titles = parse_localized_map(
            object.get("titles"),
            &format!("{field}.titles"),
            MAX_TITLE_BYTES,
        )?;
        output.push(ActionDescriptor {
            id,
            menu,
            title,
            titles,
        });
    }
    Ok(output)
}

fn parse_page_permissions(value: Option<&Value>) -> Result<Vec<String>, MagpieExtensionError> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let permissions = value
        .as_array()
        .ok_or_else(|| invalid("magpie.permissions", "must be an array of strings"))?;
    let mut output = Vec::new();
    for (index, permission) in permissions.iter().enumerate() {
        let permission = permission
            .as_str()
            .ok_or_else(|| invalid(&format!("magpie.permissions[{index}]"), "must be a string"))?;
        if MAGPIE_PAGE_READS.contains(&permission)
            && !output.iter().any(|known| known == permission)
        {
            output.push(permission.to_owned());
        }
    }
    Ok(output)
}

fn parse_privacy_models(
    root: &Path,
    value: &Value,
) -> Result<PrivacyModelsDescriptor, MagpieExtensionError> {
    let launcher = parse_launcher(root, value, "magpie.privacyModels", false)?;
    Ok(PrivacyModelsDescriptor { launcher })
}

fn parse_privacy_rules(
    root: &Path,
    value: &Value,
) -> Result<PrivacyRulesDescriptor, MagpieExtensionError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid("magpie.privacyRules", "must be an object"))?;
    let launcher = parse_launcher(root, value, "magpie.privacyRules", true)?;
    let name = parse_localized_text(object.get("name"), "magpie.privacyRules.name", true)?;
    let summary = parse_localized_text(object.get("summary"), "magpie.privacyRules.summary", true)?;
    let categories = object
        .get("categories")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("magpie.privacyRules.categories", "must be an array"))?;
    if categories.is_empty() || categories.len() > MAX_PRIVACY_CATEGORIES {
        return Err(invalid(
            "magpie.privacyRules.categories",
            "must contain between 1 and 64 categories",
        ));
    }
    let mut output = Vec::with_capacity(categories.len());
    for (index, category) in categories.iter().enumerate() {
        let field = format!("magpie.privacyRules.categories[{index}]");
        let object = category
            .as_object()
            .ok_or_else(|| invalid(&field, "must be an object"))?;
        let id = bounded_string(
            object.get("id"),
            &format!("{field}.id"),
            MAX_CATEGORY_ID_BYTES,
        )?;
        if !valid_category_id(&id)
            || output
                .iter()
                .any(|entry: &PrivacyCategoryDescriptor| entry.id == id)
        {
            return Err(invalid(
                &format!("{field}.id"),
                "invalid or duplicate category id",
            ));
        }
        let label = bounded_string(
            object.get("label"),
            &format!("{field}.label"),
            MAX_PRIVACY_LABEL_BYTES,
        )?;
        if !valid_privacy_label(&label)
            || output
                .iter()
                .any(|entry: &PrivacyCategoryDescriptor| entry.label == label)
        {
            return Err(invalid(
                &format!("{field}.label"),
                "invalid or duplicate privacy span label",
            ));
        }
        let name = parse_localized_text(object.get("name"), &format!("{field}.name"), false)?;
        let summary =
            parse_localized_text(object.get("summary"), &format!("{field}.summary"), true)?;
        let enabled_by_default = match object.get("on") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid(&format!("{field}.on"), "must be a boolean")),
        };
        output.push(PrivacyCategoryDescriptor {
            id,
            name,
            summary,
            label,
            enabled_by_default,
        });
    }
    Ok(PrivacyRulesDescriptor {
        launcher,
        name,
        summary,
        categories: output,
    })
}

fn parse_launcher(
    root: &Path,
    value: &Value,
    field: &str,
    require_package_command: bool,
) -> Result<PluginLauncher, MagpieExtensionError> {
    let object = value
        .as_object()
        .ok_or_else(|| invalid(field, "must be an object"))?;
    let command = bounded_string(object.get("command"), &format!("{field}.command"), 256)?;
    if command.trim().is_empty() {
        return Err(invalid(&format!("{field}.command"), "must not be empty"));
    }
    let is_windows_drive_path = command.as_bytes().get(1) == Some(&b':');
    let is_absolute_external = command.starts_with('/') || is_windows_drive_path;
    if require_package_command && is_absolute_external {
        return Err(invalid(
            &format!("{field}.command"),
            "privacyRules launcher must be package-relative",
        ));
    }
    let package_file = if is_absolute_external && !require_package_command {
        None
    } else if command.contains('/')
        || command.contains('\\')
        || command.starts_with('.')
        || require_package_command
    {
        Some(resolve_package_file(
            root,
            &command,
            &format!("{field}.command"),
        )?)
    } else {
        None
    };
    let args = match object.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(args)) => {
            if args.len() > MAX_LAUNCHER_ARGS {
                return Err(invalid(
                    &format!("{field}.args"),
                    "contains too many arguments",
                ));
            }
            let mut total = 0usize;
            let mut output = Vec::with_capacity(args.len());
            for (index, arg) in args.iter().enumerate() {
                let arg = arg.as_str().ok_or_else(|| {
                    invalid(&format!("{field}.args[{index}]"), "must be a string")
                })?;
                validate_text(
                    arg,
                    &format!("{field}.args[{index}]"),
                    MAX_LAUNCHER_ARG_BYTES,
                    true,
                )?;
                total = total.saturating_add(arg.len());
                if total > MAX_TOTAL_LAUNCHER_ARG_BYTES {
                    return Err(invalid(
                        &format!("{field}.args"),
                        "total argument data is too large",
                    ));
                }
                output.push(arg.to_owned());
            }
            output
        }
        Some(_) => {
            return Err(invalid(
                &format!("{field}.args"),
                "must be an array of strings",
            ))
        }
    };
    Ok(PluginLauncher {
        command,
        package_file,
        args,
    })
}

fn resolve_html_file(
    root: &Path,
    value: Option<&Value>,
    field: &str,
) -> Result<PackageFile, MagpieExtensionError> {
    let path = value
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(field, "must be a package-relative HTML path"))?;
    let file = resolve_package_file(root, path, field)?;
    if !file.relative.to_ascii_lowercase().ends_with(".html") {
        return Err(MagpieExtensionError::InvalidPackageFile(path.to_owned()));
    }
    Ok(file)
}

fn resolve_package_file(
    root: &Path,
    raw: &str,
    field: &str,
) -> Result<PackageFile, MagpieExtensionError> {
    let path = raw.trim();
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.chars().any(char::is_control)
        || path.contains('\\')
        || path.starts_with('/')
        || path.as_bytes().get(1) == Some(&b':')
    {
        return Err(invalid(field, "must be a safe package-relative file path"));
    }
    let relative = Path::new(path);
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(invalid(
            field,
            "parent traversal and absolute paths are forbidden",
        ));
    }
    let cleaned = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            Component::CurDir => None,
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if cleaned.is_empty() {
        return Err(invalid(field, "must name a file"));
    }
    let joined = root.join(Path::new(&cleaned));
    let resolved = joined
        .canonicalize()
        .map_err(|_| MagpieExtensionError::InvalidPackageFile(path.to_owned()))?;
    if !resolved.starts_with(root) || !resolved.metadata().is_ok_and(|metadata| metadata.is_file())
    {
        return Err(MagpieExtensionError::InvalidPackageFile(path.to_owned()));
    }
    Ok(PackageFile {
        relative: cleaned,
        resolved,
    })
}

fn parse_localized_map(
    value: Option<&Value>,
    field: &str,
    max_value_bytes: usize,
) -> Result<BTreeMap<String, String>, MagpieExtensionError> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(BTreeMap::new()),
        Some(Value::Object(values)) => {
            if values.len() > MAX_LOCALIZED_ENTRIES {
                return Err(invalid(field, "contains too many language entries"));
            }
            let mut output = BTreeMap::new();
            for (language, value) in values {
                validate_text(language, field, 16, true)?;
                let text = value
                    .as_str()
                    .ok_or_else(|| invalid(field, "language values must be strings"))?;
                validate_text(text, field, max_value_bytes, true)?;
                if !language.trim().is_empty() && !text.trim().is_empty() {
                    output.insert(language.trim().to_owned(), text.trim().to_owned());
                }
            }
            Ok(output)
        }
        Some(_) => Err(invalid(field, "must be an object of language strings")),
    }
}

fn parse_localized_text(
    value: Option<&Value>,
    field: &str,
    optional: bool,
) -> Result<LocalizedText, MagpieExtensionError> {
    match value.filter(|value| !value.is_null()) {
        None if optional => Ok(LocalizedText::default()),
        None => Err(invalid(field, "is required")),
        Some(Value::String(text)) => {
            validate_text(text, field, MAX_TITLE_BYTES, optional)?;
            if text.trim().is_empty() && !optional {
                return Err(invalid(field, "must not be empty"));
            }
            Ok(LocalizedText {
                values: if text.trim().is_empty() {
                    BTreeMap::new()
                } else {
                    BTreeMap::from([("en".to_owned(), text.trim().to_owned())])
                },
            })
        }
        Some(Value::Object(values)) => {
            let values =
                parse_localized_map(Some(&Value::Object(values.clone())), field, MAX_TITLE_BYTES)?;
            if values.is_empty() && !optional {
                return Err(invalid(field, "must contain a non-empty localized string"));
            }
            Ok(LocalizedText { values })
        }
        Some(_) => Err(invalid(
            field,
            "must be a string or object of language strings",
        )),
    }
}

fn optional_bounded_string(
    value: Option<&Value>,
    field: &str,
    max_bytes: usize,
) -> Result<Option<String>, MagpieExtensionError> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(value) => bounded_string(Some(value), field, max_bytes).map(Some),
    }
}

fn bounded_string(
    value: Option<&Value>,
    field: &str,
    max_bytes: usize,
) -> Result<String, MagpieExtensionError> {
    let value = value
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(field, "must be a string"))?
        .trim();
    validate_text(value, field, max_bytes, false)?;
    Ok(value.to_owned())
}

fn optional_string(
    value: Option<&Value>,
    field: &str,
    max_bytes: usize,
) -> Result<String, MagpieExtensionError> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(String::new()),
        Some(value) => {
            let text = value
                .as_str()
                .ok_or_else(|| invalid(field, "must be a string"))?
                .trim();
            validate_text(text, field, max_bytes, true)?;
            Ok(text.to_owned())
        }
    }
}

fn validate_text(
    value: &str,
    field: &str,
    max_bytes: usize,
    allow_empty: bool,
) -> Result<(), MagpieExtensionError> {
    if value.len() > max_bytes
        || value.chars().any(char::is_control)
        || (!allow_empty && value.trim().is_empty())
    {
        return Err(invalid(
            field,
            "empty, oversized, or contains control characters",
        ));
    }
    Ok(())
}

fn valid_action_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_ACTION_ID_BYTES
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn valid_category_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_CATEGORY_ID_BYTES
        && (value.as_bytes()[0].is_ascii_lowercase() || value.as_bytes()[0].is_ascii_digit())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
}

fn valid_privacy_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PRIVACY_LABEL_BYTES
        && value.as_bytes()[0].is_ascii_uppercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn invalid(field: &str, reason: &str) -> MagpieExtensionError {
    MagpieExtensionError::InvalidDescriptor {
        field: field.to_owned(),
        reason: reason.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn package() -> tempfile::TempDir {
        let dir = tempdir().expect("temporary package directory");
        std::fs::create_dir_all(dir.path().join("page")).expect("page folder");
        std::fs::create_dir_all(dir.path().join("bin")).expect("bin folder");
        std::fs::create_dir_all(dir.path().join("gateway")).expect("gateway folder");
        std::fs::write(dir.path().join("page/index.html"), "<!doctype html>").expect("page file");
        std::fs::write(dir.path().join("page/icon.svg"), "<svg/>").expect("icon file");
        std::fs::write(dir.path().join("page/panel.html"), "<p>panel</p>").expect("panel file");
        std::fs::write(dir.path().join("bin/privacy"), "launcher").expect("launcher file");
        std::fs::write(
            dir.path().join("gateway/middleware.js"),
            "export default {}",
        )
        .expect("middleware file");
        std::fs::write(dir.path().join("gateway/hooks.ts"), "export default {}")
            .expect("hooks file");
        dir
    }

    fn parse(dir: &Path, manifest: Value) -> Result<PackageExtensions, MagpieExtensionError> {
        parse_package_extensions(dir, manifest.to_string().as_bytes())
    }

    #[test]
    fn parses_page_panels_actions_agent_and_privacy_descriptors_together() {
        let dir = package();
        let parsed = parse(
            dir.path(),
            json!({
                "name":"@magpie-community/sample",
                "version":"1.2.3",
                "main":"service.mjs",
                "magpie":{
                    "page":{"title":"Sample","titles":{"zh":"示例"},"file":"./page/index.html","icon":"page/icon.svg","replaces":"usage","service":{"port":3499,"option":"port"},"keepAlive":true},
                    "panels":[{"slot":"agents","title":"Agent details","file":"page/panel.html"}],
                    "actions":[{"id":"inspect","menu":"provider","title":"Inspect"}],
                    "permissions":["usage:summary","unknown:read","providers:list","usage:summary"],
                    "middleware":"./gateway/middleware.js",
                    "hooks":"./gateway/hooks.ts",
                    "agent":"./bin/privacy",
                    "privacyRules":{"command":"./bin/privacy","args":["--stdio"],"name":{"en":"Privacy","zh":"隐私"},"categories":[{"id":"mail","name":"Email","label":"EMAIL","on":true}]}
                }
            }),
        )
        .expect("manifest should parse");
        assert_eq!(
            parsed.package_name.as_deref(),
            Some("@magpie-community/sample")
        );
        assert!(parsed.has_host_entry);
        let page = parsed.page.expect("page descriptor");
        assert_eq!(page.file.relative, "page/index.html");
        assert_eq!(
            page.icon.expect("icon descriptor").relative,
            "page/icon.svg"
        );
        assert_eq!(page.replaces.as_deref(), Some("usage"));
        assert_eq!(page.service.unwrap().port, 3499);
        assert!(page.keep_alive);
        assert_eq!(parsed.panels[0].slot, "agents");
        assert_eq!(parsed.actions[0].menu, ActionMenu::Provider);
        assert_eq!(
            parsed.middleware.as_ref().unwrap().relative,
            "gateway/middleware.js"
        );
        assert_eq!(parsed.hooks.as_ref().unwrap().relative, "gateway/hooks.ts");
        assert_eq!(
            parsed.permissions,
            vec!["usage:summary".to_owned(), "providers:list".to_owned()]
        );
        assert_eq!(parsed.agent.unwrap().relative, "bin/privacy");
        assert_eq!(parsed.privacy_rules.unwrap().categories[0].label, "EMAIL");
        assert!(parsed.privacy_models.is_none());
    }

    #[test]
    fn ignores_unknown_page_reads_and_rejects_non_string_entries() {
        let dir = package();
        assert!(parse(
            dir.path(),
            json!({"magpie":{"permissions":["provider:secret","usage:day"]}}),
        )
        .is_ok());
        assert!(parse(
            dir.path(),
            json!({"magpie":{"permissions":["usage:day", 1]}}),
        )
        .is_err());
        assert!(parse(dir.path(), json!({"magpie":{"permissions":"usage:day"}}),).is_err());
    }

    #[test]
    fn legacy_gateway_alias_is_exposed_as_middleware() {
        let dir = package();
        let parsed = parse(
            dir.path(),
            json!({"magpie":{"gateway":"./gateway/middleware.js"}}),
        )
        .unwrap();
        assert_eq!(
            parsed.middleware.as_ref().unwrap().relative,
            "gateway/middleware.js"
        );
    }

    #[test]
    fn parses_privacy_models_launcher_without_rules() {
        let dir = package();
        let parsed = parse(
            dir.path(),
            json!({"magpie":{"privacyModels":{"command":"./bin/privacy","args":["--stdio"]}}}),
        )
        .expect("privacy model manifest");
        let launcher = parsed.privacy_models.unwrap().launcher;
        assert_eq!(launcher.command, "./bin/privacy");
        assert_eq!(launcher.package_file.unwrap().relative, "bin/privacy");
        assert_eq!(launcher.args, vec!["--stdio".to_owned()]);
        assert!(!parsed.has_host_entry);
    }

    #[test]
    fn accepts_bare_launcher_names_but_path_like_launchers_must_be_in_package() {
        let dir = package();
        let parsed = parse(
            dir.path(),
            json!({"magpie":{"privacyModels":{"command":"privacy-filter"}}}),
        )
        .expect("PATH command token");
        assert!(parsed
            .privacy_models
            .unwrap()
            .launcher
            .package_file
            .is_none());
        for command in ["../outside", "./missing"] {
            let result = parse(
                dir.path(),
                json!({"magpie":{"privacyModels":{"command":command}}}),
            );
            assert!(result.is_err(), "command {command} must be refused");
        }
        for command in ["/usr/bin/python", "C:/Windows/system32/cmd.exe"] {
            let result = parse(
                dir.path(),
                json!({"magpie":{"privacyModels":{"command":command}}}),
            )
            .expect("Magpie privacyModels may use an absolute command");
            assert!(result
                .privacy_models
                .unwrap()
                .launcher
                .package_file
                .is_none());
        }
    }

    #[test]
    fn rejects_parent_traversal_absolute_paths_and_non_html_pages() {
        let dir = package();
        for path in [
            "../outside.html",
            "/tmp/page.html",
            "C:/page.html",
            "page\\index.html",
            "page/icon.svg",
        ] {
            let result = parse(
                dir.path(),
                json!({"magpie":{"page":{"title":"bad","file":path}}}),
            );
            assert!(result.is_err(), "path {path} must be refused");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/passwd", dir.path().join("page/escape.html"))
                .expect("create escaping symlink");
            let result = parse(
                dir.path(),
                json!({"magpie":{"page":{"title":"bad","file":"page/escape.html"}}}),
            );
            assert!(result.is_err(), "escaping symlinks must be refused");
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_package_manifest_symlink_that_escapes_package() {
        let dir = package();
        std::os::unix::fs::symlink("/etc/passwd", dir.path().join("package.json"))
            .expect("manifest symlink");
        let result = read_package_extensions(dir.path());
        assert!(matches!(
            result,
            Err(MagpieExtensionError::InvalidPackageFile(_))
        ));
    }

    #[test]
    fn icon_must_stay_in_page_folder() {
        let dir = package();
        let result = parse(
            dir.path(),
            json!({"magpie":{"page":{"title":"bad icon","file":"page/index.html","icon":"bin/privacy"}}}),
        );
        assert!(result.is_err());
    }

    #[test]
    fn rejects_excessive_manifest_and_collection_sizes() {
        let dir = package();
        let large = vec![b' '; MAX_PACKAGE_JSON_BYTES + 1];
        assert_eq!(
            parse_package_extensions(dir.path(), &large).unwrap_err(),
            MagpieExtensionError::ManifestTooLarge
        );
        let too_many_panels = (0..=MAX_PAGE_PANELS)
            .map(|_| json!({"slot":"agents","title":"P","file":"page/panel.html"}))
            .collect::<Vec<_>>();
        assert!(parse(dir.path(), json!({"magpie":{"panels":too_many_panels}})).is_err());
        let too_many_actions = (0..=MAX_PAGE_ACTIONS)
            .map(|i| json!({"id":format!("action-{i}"),"menu":"agent","title":"A"}))
            .collect::<Vec<_>>();
        assert!(parse(dir.path(), json!({"magpie":{"page":{"title":"P","file":"page/index.html"},"actions":too_many_actions}})).is_err());
    }

    #[test]
    fn validates_action_privacy_identifiers_and_combined_privacy_extensions() {
        let dir = package();
        let page = json!({"title":"Page","file":"page/index.html"});
        assert!(parse(
            dir.path(),
            json!({"magpie":{"page":page,"actions":[{"id":"Bad ID","menu":"agent","title":"Run"}]}})
        )
        .is_err());
        assert!(parse(
            dir.path(),
            json!({"magpie":{"page":page,"actions":[{"id":"run","menu":"session","title":"Run"}]}})
        )
        .is_err());
        assert!(parse(dir.path(), json!({"magpie":{"privacyRules":{"command":"./bin/privacy","name":"PII","categories":[{"id":"bad id","name":"Bad","label":"PII"}]}}})).is_err());
        assert!(parse(dir.path(), json!({"magpie":{"privacyRules":{"command":"./bin/privacy","name":"PII","categories":[{"id":"mail","name":"Mail","label":"bad"}]}}})).is_err());
        let combined = parse(
            dir.path(),
            json!({"magpie":{"privacyModels":{"command":"privacy"},"privacyRules":{"command":"./bin/privacy","name":"PII","categories":[{"id":"mail","name":"Mail","label":"MAIL"}]}}}),
        )
        .unwrap();
        assert!(combined.privacy_models.is_some());
        assert!(combined.privacy_rules.is_some());
    }

    #[test]
    fn rejects_actions_without_page_and_invalid_service_ports() {
        let dir = package();
        assert!(parse(
            dir.path(),
            json!({"magpie":{"actions":[{"id":"open","menu":"agent","title":"Open"}]}})
        )
        .is_err());
        assert!(parse(
            dir.path(),
            json!({"magpie":{"page":{"title":"P","file":"page/index.html","service":{"port":0}}}})
        )
        .is_err());
    }

    #[test]
    fn optional_titles_and_empty_localized_entries_fall_back_cleanly() {
        let dir = package();
        let parsed = parse(
            dir.path(),
            json!({
                "magpie": {
                    "page": {
                        "file":"page/index.html",
                        "titles":{"en":"","zh":"示例"}
                    }
                }
            }),
        )
        .expect("title can fall back and blank locale entries are ignored");
        let page = parsed.page.unwrap();
        assert_eq!(page.title, "");
        assert_eq!(page.titles.get("zh").map(String::as_str), Some("示例"));
        assert!(!page.titles.contains_key("en"));
    }
}
