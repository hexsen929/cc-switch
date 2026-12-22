//! Read and apply the declarative part of installed Magpie Agent plugins.
//!
//! A Magpie `*.agent.js` file is executable JavaScript.  The adapter runs only
//! its `agent`, `connect` and optional `own` exports in a bounded QuickJS
//! context with no filesystem, process or network bindings.  Config writes are
//! limited to JSON files below the current user's home directory and are
//! guarded by a preview fingerprint plus a byte-for-byte rollback copy.

use rquickjs::{Context, Function, Runtime, Value as JsValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_PACKAGE_JSON_BYTES: usize = 256 * 1024;
const MAX_AGENT_SOURCE_BYTES: usize = 512 * 1024;
const MAX_CONFIG_BYTES: usize = 1024 * 1024;
const MAX_LIBRARY_SKILLS: usize = 128;
const MAX_LIBRARY_SKILL_FILES: usize = 1024;
const MAX_LIBRARY_SKILL_TOTAL_FILES: usize = 4096;
const MAX_LIBRARY_SKILL_FILE_BYTES: usize = 4 * 1024 * 1024;
const MAX_LIBRARY_SKILLS_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_LIBRARY_SKILLS_SIDECAR_BYTES: usize = 1024 * 1024;
const MAX_AGENT_BACKUP_BYTES: u64 = MAX_LIBRARY_SKILL_FILE_BYTES as u64;
const MAX_DISCOVERED_PACKAGES: usize = 512;
const MAX_PREVIEW_CHANGES: usize = 256;
const JS_LIMIT: Duration = Duration::from_secs(2);

fn default_true() -> bool {
    true
}

fn default_agent_file_max_bytes() -> u64 {
    MAX_CONFIG_BYTES as u64
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    magpie: Option<PackageMagpie>,
}

#[derive(Debug, Clone, Deserialize)]
struct PackageMagpie {
    agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentDescriptor {
    pub id: String,
    pub name: String,
    pub config: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub bin: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub ua: Vec<String>,
    /// Additional names Magpie recognizes for the same Agent descriptor.
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub library: Option<MagpieAgentLibraryDescriptor>,
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub merge: Vec<String>,
    #[serde(default)]
    pub base: String,
    #[serde(default)]
    pub launch: Option<MagpieAgentLaunchDescriptor>,
    /// Magpie's `effort` descriptor adds an effort selector for the
    /// currently selected Magpie model.
    #[serde(default)]
    pub effort: bool,
    /// Magpie's `wsl` descriptor opts into its WSL shell and workspace wiring.
    #[serde(default)]
    pub wsl: bool,
    /// Magpie can store the model for new sessions in a second config file.
    #[serde(default)]
    pub startup: Option<MagpieAgentStartupDescriptor>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentStartupDescriptor {
    #[serde(default)]
    pub config: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub keys: BTreeMap<String, Value>,
}

/// Magpie Agent Library destinations. Instructions use a shared managed
/// block, MCP servers use client-format projection, and selected Skills are
/// copied into a declared destination with per-file ownership tracking.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentLibraryDescriptor {
    #[serde(default)]
    pub instructions: String,
    #[serde(default)]
    pub mcp: String,
    #[serde(default)]
    pub mcp_format: String,
    #[serde(default)]
    pub skills: String,
}

/// Magpie Agent launch metadata. Values are argv entries and environment
/// templates, never shell fragments. `{config}` is supported in args, while
/// `{url}`, `{v1}` and `{key}` are supported in environment values.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentLaunchDescriptor {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub plain: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MagpieAgentLaunchPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentPackageInfo {
    pub package_name: String,
    pub package_version: String,
    pub agent: MagpieAgentDescriptor,
    pub package_root: String,
    pub descriptor_path: String,
    pub source_kind: String,
    pub provider_plugin_id: Option<String>,
    /// Skill IDs currently owned by this Agent's declared Library destination.
    pub library_skill_ids: Vec<String>,
    /// A damaged ownership record is shown to the user and pauses Skill projection.
    pub library_selection_error: Option<String>,
    pub startup_model: String,
    pub startup_selection_error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieGatewayInput {
    pub url: String,
    pub key: String,
    #[serde(default)]
    pub v1: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieModelInput {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(flatten)]
    pub properties: Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentLibraryMcpServerInput {
    pub id: String,
    pub server: Value,
    #[serde(default)]
    pub enabled_apps: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct MagpieAgentLibrarySkillInput {
    pub id: String,
    pub directory: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentConnectInput {
    pub agent_id: String,
    pub package_name: String,
    #[serde(default)]
    pub plugins_root: String,
    #[serde(default)]
    pub package_root: String,
    #[serde(default)]
    pub provider_plugin_id: String,
    pub gateway: MagpieGatewayInput,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub models: Vec<MagpieModelInput>,
    /// Magpie's decision/classifier models are passed separately from models
    /// an Agent may expose for ordinary conversations.
    #[serde(default)]
    pub decision_models: Vec<MagpieModelInput>,
    #[serde(default)]
    pub launch_plain: String,
    /// Built from the managed MCP registry by the Tauri command before preview
    /// or apply. Frontend-supplied MCP definitions are ignored.
    #[serde(default)]
    pub library_mcp_servers: Vec<MagpieAgentLibraryMcpServerInput>,
    /// Chosen in the Magpie Agent panel. Definitions and source directories
    /// are rebuilt from the managed Skills database by the Tauri command.
    #[serde(default)]
    pub library_skill_ids: Vec<String>,
    #[serde(skip)]
    pub library_skills: Vec<MagpieAgentLibrarySkillInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
    pub redacted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentPreview {
    pub agent_id: String,
    pub agent_name: String,
    pub package_name: String,
    pub config_path: String,
    pub config_format: String,
    pub plan_token: String,
    pub changes: Vec<MagpieAgentChange>,
    #[serde(default)]
    pub unsupported_library_destinations: Vec<String>,
    pub own_models: Vec<Value>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentApplyReceipt {
    pub receipt_id: String,
    pub target_path: String,
    pub backup_path: Option<String>,
    pub applied_sha256: String,
    pub created_target: bool,
    #[serde(default)]
    pub library_skill_ids: Vec<String>,
    #[serde(default)]
    pub files: Vec<MagpieAgentFileReceipt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MagpieAgentFileReceipt {
    pub target_path: String,
    pub backup_path: Option<String>,
    pub applied_sha256: String,
    pub created_target: bool,
    #[serde(default = "default_true")]
    pub applied_exists: bool,
    #[serde(default = "default_agent_file_max_bytes")]
    pub max_bytes: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct MagpieAgentLibraryMcpOwnership {
    version: u8,
    format: String,
    owners: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MagpieAgentLibrarySkillsOwnership {
    version: u8,
    owners: BTreeMap<String, BTreeMap<String, MagpieAgentLibrarySkillOwnership>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MagpieAgentLibrarySkillOwnership {
    directory: String,
    files: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
struct DiscoveredAgent {
    info: MagpieAgentPackageInfo,
    source: String,
    source_sha256: String,
}

struct AgentPlan {
    preview: MagpieAgentPreview,
    target_path: PathBuf,
    old_bytes: Vec<u8>,
    next_bytes: Vec<u8>,
    existed: bool,
    additional_files: Vec<AgentFileChange>,
    library_skill_ids: Vec<String>,
}

#[derive(Default)]
struct LibrarySkillChanges {
    changes: Vec<AgentFileChange>,
    warnings: Vec<String>,
    projected_skill_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct AgentFileChange {
    target_path: PathBuf,
    old_bytes: Vec<u8>,
    next_bytes: Vec<u8>,
    existed: bool,
    next_exists: bool,
    max_bytes: u64,
}

#[derive(Debug, Clone)]
struct RollbackRecord {
    target_path: String,
    backup_path: Option<String>,
    applied_sha256: String,
    created_target: bool,
    library_skill_ids: Vec<String>,
    files: Vec<MagpieAgentFileReceipt>,
}

static ROLLBACK_RECEIPTS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::BTreeMap<String, RollbackRecord>>,
> = std::sync::OnceLock::new();

/// Locate installed Magpie npm packages that declare `magpie.agent`.
///
/// `pluginsRoot` is the `node_modules` directory.  The normal Magpie path is
/// `~/.config/magpie/plugins/node_modules`; callers may supply another root
/// when Magpie was installed with a custom config directory.
pub fn discover(plugins_root: Option<&Path>) -> Result<Vec<MagpieAgentPackageInfo>, String> {
    let root = match plugins_root {
        Some(root) => root.to_path_buf(),
        None => default_plugins_root()?,
    };
    let root = if root.is_absolute() {
        root
    } else {
        crate::config::get_home_dir().join(root)
    };
    if !root.exists() {
        return Ok(Vec::new());
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|error| format!("Cannot read Magpie plugin directory: {error}"))?;
    let mut package_dirs = Vec::new();
    let entries = fs::read_dir(&canonical_root)
        .map_err(|error| format!("Cannot list Magpie plugin directory: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == ".bin" {
            continue;
        }
        let path = entry.path();
        if name.starts_with('@') {
            if !path.is_dir() {
                continue;
            }
            for scoped in fs::read_dir(path).map_err(|error| error.to_string())? {
                let scoped = scoped.map_err(|error| error.to_string())?;
                if scoped.path().is_dir() {
                    package_dirs.push(scoped.path());
                    if package_dirs.len() > MAX_DISCOVERED_PACKAGES {
                        return Err("Magpie plugin directory contains too many packages".into());
                    }
                }
            }
        } else if path.is_dir() {
            package_dirs.push(path);
        }
        if package_dirs.len() > MAX_DISCOVERED_PACKAGES {
            return Err("Magpie plugin directory contains too many packages".into());
        }
    }
    package_dirs.sort();

    let mut result = Vec::new();
    for package_dir in package_dirs {
        if let Ok(agent) = read_agent_package(&canonical_root, &package_dir) {
            result.push(agent.info);
        }
    }
    result.sort_by(|a, b| {
        a.agent
            .name
            .to_lowercase()
            .cmp(&b.agent.name.to_lowercase())
            .then_with(|| a.package_name.cmp(&b.package_name))
    });
    Ok(result)
}

/// Inspect a package already materialized by CC Switch's approved Provider
/// runtime. This reads only package.json and the declared `.agent.js` file.
pub fn discover_package_directory(
    package_dir: &Path,
    provider_plugin_id: &str,
) -> Result<MagpieAgentPackageInfo, String> {
    let package_dir = package_dir
        .canonicalize()
        .map_err(|error| format!("Cannot resolve installed Provider package: {error}"))?;
    let root = package_dir
        .parent()
        .ok_or_else(|| "Installed Provider package has no parent directory".to_owned())?
        .canonicalize()
        .map_err(|error| format!("Cannot resolve Provider package directory: {error}"))?;
    let mut info = read_agent_package(&root, &package_dir)?.info;
    info.source_kind = "ccSwitchProviderPlugin".to_owned();
    info.provider_plugin_id = Some(provider_plugin_id.to_owned());
    Ok(info)
}

/// Combine Magpie's own plugin directory with CC Switch's explicitly granted
/// runtime packages. Identical package/Agent pairs appear once; the merged row
/// records that both package locations provide the descriptor.
pub fn merge_discovered_packages(
    packages: impl IntoIterator<Item = MagpieAgentPackageInfo>,
) -> Vec<MagpieAgentPackageInfo> {
    let mut merged = std::collections::BTreeMap::<(String, String), MagpieAgentPackageInfo>::new();
    for mut package in packages {
        let key = (
            package.package_name.to_ascii_lowercase(),
            package.agent.id.to_ascii_lowercase(),
        );
        if let Some(existing) = merged.get_mut(&key) {
            if existing.source_kind != package.source_kind {
                existing.source_kind = "both".to_owned();
            }
            if package.provider_plugin_id.is_some() {
                existing.package_root = package.package_root;
                existing.descriptor_path = package.descriptor_path;
                existing.package_version = package.package_version;
                existing.provider_plugin_id = package.provider_plugin_id.take();
                existing.library_skill_ids = package.library_skill_ids;
                existing.library_selection_error = package.library_selection_error;
                existing.startup_model = package.startup_model;
                existing.startup_selection_error = package.startup_selection_error;
            }
            continue;
        }
        merged.insert(key, package);
    }
    let mut values = merged.into_values().collect::<Vec<_>>();
    values.sort_by(|a, b| {
        a.agent
            .name
            .to_lowercase()
            .cmp(&b.agent.name.to_lowercase())
            .then_with(|| a.package_name.cmp(&b.package_name))
            .then_with(|| a.agent.id.cmp(&b.agent.id))
    });
    values
}

/// Preview one Magpie Agent's `connect` and optional `own` result without
/// modifying the target file.
pub fn preview(input: &MagpieAgentConnectInput) -> Result<MagpieAgentPreview, String> {
    Ok(build_plan(input)?.preview)
}

/// Build an executable launch plan for a Magpie Agent whose gateway route is
/// provided by environment variables and command-line arguments.
///
/// The plan is available only after the current config already matches the
/// selected preview. This keeps Launch from silently connecting or overwriting
/// edits made since the user reviewed the config.
pub fn launch_plan(input: &MagpieAgentConnectInput) -> Result<MagpieAgentLaunchPlan, String> {
    let agent = find_agent(input)?;
    let descriptor = &agent.info.agent;
    let launch = descriptor
        .launch
        .as_ref()
        .ok_or_else(|| "Selected Magpie Agent does not declare launch support".to_owned())?;
    if descriptor.bin.trim().is_empty() {
        return Err("Magpie Agent launch needs a binary name".into());
    }
    if !input.launch_plain.trim().is_empty() {
        let plain = input.launch_plain.trim();
        if !launch.plain.iter().any(|allowed| {
            plain == allowed
                || plain
                    .strip_prefix(allowed)
                    .is_some_and(|rest| rest.starts_with('='))
        }) {
            return Err("Selected native Agent command was not declared by this plugin".into());
        }
        return Ok(MagpieAgentLaunchPlan {
            program: descriptor.bin.trim().to_owned(),
            args: vec![plain.to_owned()],
            env: Vec::new(),
        });
    }

    let plan = build_plan(input)?;
    if !plan.preview.changes.is_empty() {
        return Err("Apply the Magpie Agent config preview before launching this Agent".into());
    }
    let agent_format =
        supported_agent_file_format(Path::new(&descriptor.config), &descriptor.format)
            .ok_or_else(|| "Agent config format is unsupported".to_owned())?;
    let applied_config = parse_agent_config_bytes(&plan.next_bytes, agent_format)?;
    let selected_model = if !input.model.trim().is_empty() {
        format!("{}{}", descriptor.prefix, input.model.trim())
    } else if let Some(startup) = descriptor.startup.as_ref() {
        let startup_path = resolve_home_path_without_symlinks(
            Path::new(&startup.config),
            &crate::config::get_home_dir(),
        )?;
        let startup_model = read_wired_startup_model(&startup_path, startup, &descriptor.prefix)?;
        if startup_model.is_empty() {
            String::new()
        } else {
            format!("{}{}", descriptor.prefix, startup_model)
        }
    } else if !descriptor.model.trim().is_empty() {
        get_dotted(&applied_config, descriptor.model.trim())
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    } else {
        String::new()
    };
    if !launch.model.trim().is_empty() && selected_model.trim().is_empty() {
        return Err("Choose and apply a model before launching this Magpie Agent".into());
    }

    let gateway_url = input.gateway.url.trim().trim_end_matches('/');
    let gateway_v1 = if input.gateway.v1.trim().is_empty() {
        format!("{gateway_url}/v1")
    } else {
        input.gateway.v1.trim().trim_end_matches('/').to_owned()
    };
    let mut env = Vec::with_capacity(launch.env.len());
    for (name, template) in &launch.env {
        let value = template
            .replace("{url}", gateway_url)
            .replace("{v1}", &gateway_v1)
            .replace("{key}", &input.gateway.key);
        env.push((name.clone(), value));
    }
    let mut args = Vec::with_capacity(launch.args.len() * 2 + 2);
    for (flag, template) in &launch.args {
        args.push(flag.clone());
        args.push(template.replace("{config}", &plan.target_path.to_string_lossy()));
    }
    if !launch.model.trim().is_empty() {
        args.push(launch.model.clone());
        args.push(selected_model);
    }
    Ok(MagpieAgentLaunchPlan {
        program: descriptor.bin.trim().to_owned(),
        args,
        env,
    })
}

fn build_plan(input: &MagpieAgentConnectInput) -> Result<AgentPlan, String> {
    validate_connect_input(input)?;
    let agent = find_agent(input)?;
    let descriptor = &agent.info.agent;
    let (target_path, old_bytes, old_config, existed) = load_target(descriptor)?;
    let mut next = old_config.clone();
    let base = if let Some(base_path) = nonempty(&descriptor.base) {
        Some(load_json_path(base_path, "")?)
    } else {
        None
    };
    let connect_input = connect_json(
        input,
        descriptor,
        &target_path,
        base.as_ref()
            .map(|(path, _, config, _)| (path.as_path(), config)),
    );
    let generated = invoke_agent(&agent.source, "connect", &connect_input)?;
    let generated = generated
        .as_object()
        .ok_or_else(|| "Magpie Agent connect() must return a configuration object".to_owned())?;
    apply_generated_config(&mut next, generated, &descriptor.merge)?;
    if !descriptor.model.trim().is_empty() && !input.model.trim().is_empty() {
        let model = format!("{}{}", descriptor.prefix, input.model.trim());
        set_dotted(&mut next, descriptor.model.trim(), Value::String(model))?;
    }
    if !next.is_object() {
        return Err("Magpie Agent config must remain a JSON object".into());
    }
    let agent_format = supported_agent_file_format(&target_path, &descriptor.format)
        .ok_or_else(|| "Agent config format is unsupported".to_owned())?;
    let after_bytes =
        encode_agent_config(&target_path, agent_format, &old_bytes, &old_config, &next)?;
    if after_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent config would exceed 1 MiB".into());
    }
    let (startup_change, startup_unsupported) =
        build_library_startup_change(descriptor, &input.model)?;
    let library_instruction_change = build_library_instruction_change(descriptor)?;
    let owner = format!("{}#{}", agent.info.package_name, descriptor.id);
    let (library_mcp_changes, library_mcp_unsupported) =
        build_library_mcp_changes(descriptor, &input.library_mcp_servers, &owner)?;
    let library_skill_plan = match build_library_skills_changes(
        descriptor,
        &input.library_skills,
        &input.library_skill_ids,
        &owner,
    ) {
        Ok(result) => result,
        Err(error) => LibrarySkillChanges {
            warnings: vec![format!("skills: {error}")],
            ..Default::default()
        },
    };
    let library_skill_root = descriptor
        .library
        .as_ref()
        .and_then(|library| nonempty(&library.skills))
        .and_then(|target| {
            resolve_home_path(Path::new(target), &crate::config::get_home_dir()).ok()
        });
    if let Some(library_skill_root) = &library_skill_root {
        if paths_overlap(library_skill_root, &target_path) {
            return Err("Magpie Agent config and Skills destination cannot overlap".into());
        }
        if let Some(library) = descriptor.library.as_ref() {
            for raw_target in [&library.instructions, &library.mcp] {
                if let Some(raw_target) = nonempty(raw_target) {
                    let file_target =
                        resolve_home_path(Path::new(raw_target), &crate::config::get_home_dir())?;
                    if paths_overlap(library_skill_root, &file_target) {
                        return Err(
                            "Magpie Agent Library destinations cannot overlap the Skills directory"
                                .into(),
                        );
                    }
                }
            }
        }
    }
    if library_instruction_change
        .as_ref()
        .is_some_and(|library| library.target_path == target_path)
    {
        return Err("Magpie Agent config and Library instructions cannot share one file".into());
    }
    if startup_change
        .as_ref()
        .is_some_and(|startup| startup.target_path == target_path)
    {
        return Err("Magpie Agent startup and connection config cannot share one file".into());
    }
    if library_mcp_changes
        .iter()
        .any(|library| library.target_path == target_path)
        || library_instruction_change
            .as_ref()
            .is_some_and(|instructions| {
                library_mcp_changes
                    .iter()
                    .any(|mcp| mcp.target_path == instructions.target_path)
            })
    {
        return Err("Magpie Agent Library destinations cannot share one managed file".into());
    }
    let mut transaction_paths = BTreeSet::from([target_path.clone()]);
    for change in library_instruction_change
        .iter()
        .chain(startup_change.iter())
        .chain(library_mcp_changes.iter())
        .chain(library_skill_plan.changes.iter())
    {
        if !transaction_paths.insert(change.target_path.clone()) {
            return Err(
                "Magpie Agent Library transaction contains duplicate file destinations".into(),
            );
        }
    }

    let own_models = if let Some((_, _, base_config, _)) = &base {
        let current_model = if descriptor.model.trim().is_empty() {
            String::new()
        } else {
            get_dotted(&old_config, descriptor.model.trim())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let own_input = serde_json::json!({
            "config": old_config.clone(),
            "base": base_config,
            "model": current_model,
        });
        invoke_optional_own(&agent.source, &own_input)?
    } else {
        let current_model = if descriptor.model.trim().is_empty() {
            String::new()
        } else {
            get_dotted(&old_config, descriptor.model.trim())
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        invoke_optional_own(
            &agent.source,
            &serde_json::json!({"config": old_config.clone(), "base": {}, "model": current_model}),
        )?
    };
    validate_own_models(&own_models)?;

    let before_sha256 = sha256(&old_bytes);
    let after_sha256 = sha256(&after_bytes);
    let mut library_changes = Vec::new();
    if let Some(change) = startup_change.as_ref() {
        library_changes.push(change.clone());
    }
    if let Some(change) = library_instruction_change.as_ref() {
        library_changes.push(change.clone());
    }
    library_changes.extend(library_mcp_changes.iter().cloned());
    library_changes.extend(library_skill_plan.changes.iter().cloned());
    let library_fingerprints = library_changes
        .iter()
        .map(library_change_fingerprint)
        .collect::<Vec<_>>();
    let token_material = serde_json::json!({
        "agentId": descriptor.id,
        "packageName": agent.info.package_name,
        "packageVersion": agent.info.package_version,
        "descriptorSha256": agent.source_sha256,
        "targetPath": target_path,
        "beforeSha256": before_sha256,
        "afterSha256": after_sha256,
        "existed": existed,
        "libraryChanges": library_fingerprints,
    });
    let plan_token = sha256(
        &serde_json::to_vec(&token_material)
            .map_err(|error| format!("Cannot fingerprint Magpie Agent plan: {error}"))?,
    );
    let mut changes = diff_values(&old_config, &next);
    if let Some(startup) = &startup_change {
        changes.push(MagpieAgentChange {
            path: format!("startup.model ({})", startup.target_path.display()),
            before: Some("Startup model file is previewed and backed up".into()),
            after: Some("Selected Magpie model and declared startup keys".into()),
            redacted: true,
        });
    }
    if let Some(library) = &library_instruction_change {
        changes.push(MagpieAgentChange {
            path: format!("library.instructions ({})", library.target_path.display()),
            before: if library.existed {
                Some("Existing user content is preserved".into())
            } else {
                None
            },
            after: if library.next_bytes.is_empty() {
                None
            } else {
                Some("CC Switch managed instruction block".into())
            },
            redacted: true,
        });
    }
    if let Some(target) = descriptor
        .library
        .as_ref()
        .and_then(|library| nonempty(&library.mcp))
        .filter(|_| !library_mcp_changes.is_empty())
    {
        changes.push(MagpieAgentChange {
            path: format!("library.mcp ({target})"),
            before: Some("Existing unmanaged entries are preserved".into()),
            after: Some(format!(
                "{} managed server entries",
                input.library_mcp_servers.len()
            )),
            redacted: true,
        });
    }
    if let Some(target) = descriptor
        .library
        .as_ref()
        .and_then(|library| nonempty(&library.skills))
        .filter(|_| !library_skill_plan.changes.is_empty())
    {
        changes.push(MagpieAgentChange {
            path: format!("library.skills ({target})"),
            before: Some("Owned Skills and unchanged manual files are preserved".into()),
            after: Some(format!(
                "{} managed Skills selected",
                library_skill_plan.projected_skill_ids.len()
            )),
            redacted: true,
        });
    }
    let mut unsupported_library_destinations =
        unsupported_library_destinations(descriptor.library.as_ref());
    unsupported_library_destinations.extend(startup_unsupported);
    if descriptor.effort {
        unsupported_library_destinations
            .push("effort: per-Agent effort selection is not available in this adapter".into());
    }
    if descriptor.wsl {
        unsupported_library_destinations
            .push("wsl: WSL-specific Agent wiring is not available in this adapter".into());
    }
    unsupported_library_destinations.extend(library_mcp_unsupported);
    unsupported_library_destinations.extend(library_skill_plan.warnings);
    let config_note = if existed {
        "Apply creates byte-for-byte backups beside the changed files."
    } else {
        "Apply creates the config; rollback removes newly created files if they are still unchanged."
    };
    let note = if unsupported_library_destinations.is_empty() {
        config_note.to_owned()
    } else {
        format!(
            "{config_note} Some declared plugin fields or file entries are preserved as unsupported."
        )
    };
    let preview = MagpieAgentPreview {
        agent_id: descriptor.id.clone(),
        agent_name: descriptor.name.clone(),
        package_name: agent.info.package_name.clone(),
        config_path: target_path.to_string_lossy().into_owned(),
        config_format: config_format(&target_path, &descriptor.format).to_owned(),
        plan_token,
        changes,
        unsupported_library_destinations,
        own_models,
        note,
    };
    Ok(AgentPlan {
        preview,
        target_path,
        old_bytes,
        next_bytes: after_bytes,
        existed,
        additional_files: library_changes,
        library_skill_ids: library_skill_plan.projected_skill_ids,
    })
}

fn library_change_fingerprint(change: &AgentFileChange) -> Value {
    serde_json::json!({
        "targetPath": change.target_path,
        "beforeSha256": sha256(&change.old_bytes),
        "afterSha256": sha256(&change.next_bytes),
        "existed": change.existed,
        "nextExists": change.next_exists,
        "maxBytes": change.max_bytes,
    })
}

fn unsupported_library_destinations(library: Option<&MagpieAgentLibraryDescriptor>) -> Vec<String> {
    let _ = library;
    Vec::new()
}

fn build_library_instruction_change(
    descriptor: &MagpieAgentDescriptor,
) -> Result<Option<AgentFileChange>, String> {
    let Some(library) = descriptor.library.as_ref() else {
        return Ok(None);
    };
    let Some(instructions_path) = nonempty(&library.instructions) else {
        return Ok(None);
    };
    let home = crate::config::get_home_dir();
    let target_path = resolve_home_path(Path::new(instructions_path), &home)?;
    let existed = target_path.exists();
    let old_bytes = if existed {
        let bytes = fs::read(&target_path)
            .map_err(|error| format!("Cannot read Magpie Agent Library instructions: {error}"))?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err("Magpie Agent Library instructions exceed 1 MiB".into());
        }
        bytes
    } else {
        Vec::new()
    };
    let existing = std::str::from_utf8(&old_bytes)
        .map_err(|_| "Magpie Agent Library instructions are not UTF-8".to_owned())?;
    let shared = crate::shared_instructions::magpie_agent_library_source(&target_path)
        .map_err(|error| format!("Could not read shared Library instructions: {error}"))?;
    project_library_instruction_change(target_path, old_bytes.clone(), existed, existing, &shared)
}

fn supported_agent_file_format(path: &Path, declared: &str) -> Option<&'static str> {
    let declared = declared.trim().to_ascii_lowercase();
    match declared.as_str() {
        "json" => Some("json"),
        "jsonc" => Some("jsonc"),
        "yaml" | "yml" => Some("yaml"),
        "toml" => Some("toml"),
        "env" => Some("env"),
        "" if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_ascii_lowercase().starts_with(".env")) =>
        {
            Some("env")
        }
        "" => match path.extension().and_then(|extension| extension.to_str()) {
            Some(extension) if extension.eq_ignore_ascii_case("json") => Some("json"),
            Some(extension) if extension.eq_ignore_ascii_case("jsonc") => Some("jsonc"),
            Some(extension)
                if extension.eq_ignore_ascii_case("yaml")
                    || extension.eq_ignore_ascii_case("yml") =>
            {
                Some("yaml")
            }
            Some(extension) if extension.eq_ignore_ascii_case("toml") => Some("toml"),
            Some(extension) if extension.eq_ignore_ascii_case("env") => Some("env"),
            _ => None,
        },
        _ => None,
    }
}

fn json_value_to_toml_value(value: &Value) -> Result<toml_edit::Value, String> {
    match value {
        Value::Null => Err("TOML startup values cannot be null".into()),
        Value::Bool(value) => Ok(toml_edit::Value::from(*value)),
        Value::String(value) => Ok(toml_edit::Value::from(value.clone())),
        Value::Number(value) => {
            if let Some(value) = value.as_i64() {
                Ok(toml_edit::Value::from(value))
            } else if let Some(value) = value.as_u64() {
                i64::try_from(value)
                    .map(toml_edit::Value::from)
                    .map_err(|_| "TOML startup integer exceeds the supported range".to_owned())
            } else if let Some(value) = value.as_f64() {
                Ok(toml_edit::Value::from(value))
            } else {
                Err("TOML startup number is invalid".into())
            }
        }
        Value::Array(values) => {
            let mut output = toml_edit::Array::new();
            for value in values {
                output.push(json_value_to_toml_value(value)?);
            }
            Ok(toml_edit::Value::Array(output))
        }
        Value::Object(values) => {
            let mut output = toml_edit::InlineTable::new();
            for (key, value) in values {
                output.insert(key, json_value_to_toml_value(value)?);
            }
            Ok(toml_edit::Value::InlineTable(output))
        }
    }
}

fn set_toml_dotted(
    document: &mut toml_edit::DocumentMut,
    path: &str,
    value: &Value,
) -> Result<(), String> {
    if !valid_dotted_path(path) {
        return Err("Magpie Agent startup key is not a valid TOML path".into());
    }
    fn descend(
        table: &mut dyn toml_edit::TableLike,
        parts: &[&str],
        value: &Value,
    ) -> Result<(), String> {
        let Some((key, rest)) = parts.split_first() else {
            return Err("Magpie Agent startup key is empty".into());
        };
        if rest.is_empty() {
            let mut replacement = toml_edit::Item::Value(json_value_to_toml_value(value)?);
            if let (Some(old_value), Some(new_value)) = (
                table.get(key).and_then(toml_edit::Item::as_value),
                replacement.as_value_mut(),
            ) {
                *new_value.decor_mut() = old_value.decor().clone();
            }
            table.insert(key, replacement);
            return Ok(());
        }
        if table.get(key).is_none_or(toml_edit::Item::is_none) {
            table.insert(key, toml_edit::Item::Table(toml_edit::Table::new()));
        }
        let child = table
            .get_mut(key)
            .and_then(toml_edit::Item::as_table_like_mut)
            .ok_or_else(|| format!("Magpie Agent startup TOML path {key} is not a table"))?;
        descend(child, rest, value)
    }
    descend(
        document.as_table_mut(),
        &path.split('.').collect::<Vec<_>>(),
        value,
    )
}

fn set_yaml_dotted(root: &mut serde_yaml::Value, path: &str, value: &Value) -> Result<(), String> {
    if !valid_dotted_path(path) {
        return Err("Magpie Agent startup key is not a valid YAML path".into());
    }
    let value = serde_yaml::to_value(value)
        .map_err(|error| format!("Cannot encode Magpie Agent startup YAML value: {error}"))?;
    let mut cursor = root;
    let parts = path.split('.').collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        if !cursor.is_mapping() {
            *cursor = serde_yaml::Value::Mapping(serde_yaml::Mapping::new());
        }
        let mapping = cursor
            .as_mapping_mut()
            .ok_or_else(|| "Magpie Agent startup YAML path is not a mapping".to_owned())?;
        let key = serde_yaml::Value::String((*part).to_owned());
        if index + 1 == parts.len() {
            mapping.insert(key, value);
            return Ok(());
        }
        if !mapping.contains_key(&key) {
            mapping.insert(
                key.clone(),
                serde_yaml::Value::Mapping(serde_yaml::Mapping::new()),
            );
        }
        cursor = mapping
            .get_mut(&key)
            .ok_or_else(|| "Magpie Agent startup YAML path is missing".to_owned())?;
    }
    Err("Magpie Agent startup YAML path is empty".into())
}

fn env_value(value: &Value) -> Result<String, String> {
    let raw = match value {
        Value::Null => return Err("Environment startup values cannot be null".into()),
        Value::String(value) => value.clone(),
        _ => serde_json::to_string(value)
            .map_err(|error| format!("Cannot encode environment startup value: {error}"))?,
    };
    if raw.contains(['\r', '\n']) || raw.contains('\0') {
        return Err("Environment startup values cannot contain line breaks or NUL".into());
    }
    if raw.contains([' ', '#', '"', '\'', '$']) {
        if !raw.contains('\'') {
            Ok(format!("'{raw}'"))
        } else {
            Ok(format!(
                "\"{}\"",
                raw.replace('\\', "\\\\").replace('"', "\\\"")
            ))
        }
    } else {
        Ok(raw)
    }
}

fn startup_env_key(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 128
        && path.bytes().enumerate().all(|(index, byte)| {
            byte == b'_' || byte.is_ascii_alphanumeric() && (index > 0 || !byte.is_ascii_digit())
        })
}

fn set_env_dotted(lines: &mut Vec<String>, path: &str, value: &Value) -> Result<(), String> {
    if !startup_env_key(path) {
        return Err("Magpie Agent startup environment key is invalid".into());
    }
    let value = env_value(value)?;
    let matches = |line: &str| {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, _)) = line.split_once('=') else {
            return false;
        };
        key.trim() == path
    };
    if let Some(index) = lines.iter().rposition(|line| matches(line)) {
        let line = &lines[index];
        let leading = line.len() - line.trim_start().len();
        let prefix = &line[..leading];
        let rest = line[leading..]
            .strip_prefix("export ")
            .unwrap_or(&line[leading..]);
        let export = if rest != &line[leading..] {
            "export "
        } else {
            ""
        };
        lines[index] = format!("{prefix}{export}{path}={value}");
    } else {
        lines.push(format!("{path}={value}"));
    }
    Ok(())
}

fn build_library_startup_change(
    descriptor: &MagpieAgentDescriptor,
    selected_model: &str,
) -> Result<(Option<AgentFileChange>, Vec<String>), String> {
    let Some(startup) = descriptor.startup.as_ref() else {
        return Ok((None, Vec::new()));
    };
    if selected_model.trim().is_empty() {
        return Ok((None, Vec::new()));
    }
    let target = resolve_home_path_without_symlinks(
        Path::new(&startup.config),
        &crate::config::get_home_dir(),
    )?;
    let Some(format) = supported_agent_file_format(&target, &startup.format) else {
        return Ok((
            None,
            vec![format!(
                "startup config format is unsupported for {}",
                target.display()
            )],
        ));
    };
    let raw = read_regular_file_bounded(
        &target,
        MAX_CONFIG_BYTES as u64,
        "Magpie Agent startup config",
    )?;
    let existed = raw.is_some();
    let old_bytes = raw.unwrap_or_default();
    let mut values = BTreeMap::new();
    values.insert(
        startup.model.clone(),
        Value::String(format!("{}{}", descriptor.prefix, selected_model.trim())),
    );
    for (path, value) in &startup.keys {
        if path == &startup.model {
            return Err("Magpie Agent startup.model duplicates one of startup.keys".into());
        }
        values.insert(path.clone(), value.clone());
    }
    let next_bytes = match format {
        "json" | "jsonc" => {
            let before = if old_bytes.is_empty() {
                Value::Object(Map::new())
            } else {
                parse_config_bytes(&old_bytes, format == "jsonc")?
            };
            if !before.is_object() {
                return Err("Magpie Agent startup config must contain an object".into());
            }
            let mut after = before.clone();
            for (path, value) in &values {
                set_dotted(&mut after, path, value.clone())?;
            }
            encode_config(&old_bytes, &before, &after, format == "jsonc")?
        }
        "toml" => {
            let mut document = if old_bytes.is_empty() {
                toml_edit::DocumentMut::new()
            } else {
                std::str::from_utf8(&old_bytes)
                    .map_err(|_| "Magpie Agent startup TOML is not UTF-8".to_owned())?
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|error| format!("Magpie Agent startup TOML is invalid: {error}"))?
            };
            for (path, value) in &values {
                set_toml_dotted(&mut document, path, value)?;
            }
            document.to_string().into_bytes()
        }
        "yaml" => {
            let text = std::str::from_utf8(&old_bytes)
                .map_err(|_| "Magpie Agent startup YAML is not UTF-8".to_owned())?;
            let mut root = if text.trim().is_empty() {
                serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
            } else {
                serde_yaml::from_str::<serde_yaml::Value>(text)
                    .map_err(|error| format!("Magpie Agent startup YAML is invalid: {error}"))?
            };
            if !root.is_mapping() {
                return Err("Magpie Agent startup YAML must contain a mapping root".into());
            }
            let mut top_level = BTreeSet::new();
            for (path, value) in &values {
                top_level.insert(path.split('.').next().unwrap_or_default().to_owned());
                set_yaml_dotted(&mut root, path, value)?;
            }
            let mut patched = text.to_owned();
            for key in top_level {
                let section = root
                    .get(serde_yaml::Value::String(key.clone()))
                    .cloned()
                    .ok_or_else(|| "Magpie Agent startup YAML section disappeared".to_owned())?;
                patched = crate::hermes_config::replace_yaml_section(&patched, &key, &section)
                    .map_err(|error| error.to_string())?;
            }
            patched.into_bytes()
        }
        "env" => {
            let text = std::str::from_utf8(&old_bytes)
                .map_err(|_| "Magpie Agent startup environment file is not UTF-8".to_owned())?;
            let mut lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
            for (path, value) in &values {
                set_env_dotted(&mut lines, path, value)?;
            }
            let mut result = lines.join("\n");
            if !result.is_empty() && !result.ends_with('\n') {
                result.push('\n');
            }
            result.into_bytes()
        }
        _ => return Err("Magpie Agent startup config format is unsupported".into()),
    };
    if next_bytes.len() as u64 > MAX_CONFIG_BYTES as u64 {
        return Err("Magpie Agent startup config exceeds 1 MiB".into());
    }
    if next_bytes == old_bytes {
        return Ok((None, Vec::new()));
    }
    Ok((
        Some(AgentFileChange {
            target_path: target,
            old_bytes,
            next_bytes,
            existed,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        }),
        Vec::new(),
    ))
}

fn read_startup_model(
    path: &Path,
    startup: &MagpieAgentStartupDescriptor,
) -> Result<String, String> {
    let format = supported_agent_file_format(path, &startup.format)
        .ok_or_else(|| "Magpie Agent startup config format is unsupported".to_owned())?;
    let bytes =
        read_regular_file_bounded(path, MAX_CONFIG_BYTES as u64, "Magpie Agent startup config")?
            .unwrap_or_default();
    if bytes.is_empty() {
        return Ok(String::new());
    }
    let value = match format {
        "json" | "jsonc" => {
            let config = parse_config_bytes(&bytes, format == "jsonc")?;
            get_dotted(&config, &startup.model)
                .and_then(Value::as_str)
                .map(str::to_owned)
        }
        "toml" => {
            let document = std::str::from_utf8(&bytes)
                .map_err(|_| "Magpie Agent startup TOML is not UTF-8".to_owned())?
                .parse::<toml_edit::DocumentMut>()
                .map_err(|error| format!("Magpie Agent startup TOML is invalid: {error}"))?;
            let mut current = document.get(startup.model.split('.').next().unwrap_or_default());
            for part in startup.model.split('.').skip(1) {
                current = current.and_then(|item| item.get(part));
            }
            current.and_then(toml_edit::Item::as_str).map(str::to_owned)
        }
        "yaml" => {
            let root = serde_yaml::from_slice::<serde_yaml::Value>(&bytes)
                .map_err(|error| format!("Magpie Agent startup YAML is invalid: {error}"))?;
            let mut current = &root;
            for part in startup.model.split('.') {
                current = &current[part];
            }
            current.as_str().map(str::to_owned)
        }
        "env" => {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "Magpie Agent startup environment file is not UTF-8".to_owned())?;
            text.lines().rev().find_map(|line| {
                let line = line
                    .trim_start()
                    .strip_prefix("export ")
                    .unwrap_or(line.trim_start());
                let (key, value) = line.split_once('=')?;
                (key.trim() == startup.model)
                    .then(|| value.trim().trim_matches(['\'', '"']).to_owned())
            })
        }
        _ => None,
    };
    Ok(value.unwrap_or_default())
}

fn read_wired_startup_model(
    path: &Path,
    startup: &MagpieAgentStartupDescriptor,
    prefix: &str,
) -> Result<String, String> {
    let marker = startup
        .keys
        .iter()
        .find_map(|(key, value)| value.as_str().map(|value| (key, value)));
    let (mark_path, expected) = marker.unwrap_or((&startup.model, ""));
    let mut mark = startup.clone();
    mark.model = mark_path.clone();
    let mark_value = read_startup_model(path, &mark)?;
    let wired = if expected.is_empty() {
        !prefix.is_empty() && mark_value.starts_with(prefix)
    } else {
        mark_value == expected
    };
    if !wired {
        return Ok(String::new());
    }
    let model = read_startup_model(path, startup)?;
    if prefix.is_empty() {
        return Ok(model);
    }
    Ok(model.strip_prefix(prefix).unwrap_or(&model).to_owned())
}

fn project_library_instruction_change(
    target_path: PathBuf,
    old_bytes: Vec<u8>,
    existed: bool,
    existing: &str,
    shared: &str,
) -> Result<Option<AgentFileChange>, String> {
    let next = crate::shared_instructions::project_magpie_agent_instructions(existing, shared)
        .map_err(|error| format!("Could not project shared Library instructions: {error}"))?;
    if next.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent Library instructions exceed 1 MiB".into());
    }
    let next_bytes = next.into_bytes();
    if next_bytes == old_bytes || (!existed && next_bytes.is_empty()) {
        return Ok(None);
    }
    Ok(Some(AgentFileChange {
        target_path,
        old_bytes,
        next_bytes,
        existed,
        next_exists: true,
        max_bytes: MAX_CONFIG_BYTES as u64,
    }))
}

fn library_mcp_root(format: &str) -> Option<&'static str> {
    match format {
        "opencode" | "crush" => Some("mcp"),
        "zed" => Some("context_servers"),
        "zcode" => Some("mcpServers"),
        "codex" | "grok" => Some("mcp_servers"),
        "hermes" => Some("mcp_servers"),
        "alma" | "antigravity" | "claude" | "cline" | "commandcode" | "copilot" | "cursor"
        | "devin" | "gemini" | "kimi" | "omp" => Some("mcpServers"),
        _ => None,
    }
}

fn library_mcp_source_app(format: &str) -> Option<crate::app_config::AppType> {
    use crate::app_config::AppType;
    match format {
        "claude" => Some(AppType::Claude),
        "codex" => Some(AppType::Codex),
        "gemini" => Some(AppType::Gemini),
        "antigravity" => Some(AppType::Agy),
        "opencode" => Some(AppType::OpenCode),
        "copilot" => Some(AppType::Copilot),
        "kimi" => Some(AppType::Kimi),
        "omp" => Some(AppType::Omp),
        "zcode" => Some(AppType::ZCode),
        "hermes" => Some(AppType::Hermes),
        "grok" => Some(AppType::GrokBuild),
        _ => None,
    }
}

fn library_mcp_object(format: &str, spec: &Value) -> Result<Option<Value>, String> {
    crate::mcp::validation::validate_server_spec(spec)
        .map_err(|error| format!("Invalid managed MCP source: {error}"))?;
    let transport = crate::mcp::validation::spec_transport_type(spec);
    let remote = transport == "http" || transport == "sse";
    if transport == "sse" && matches!(format, "commandcode" | "zed" | "opencode" | "crush") {
        return Ok(None);
    }
    let string_field = |key: &str| spec.get(key).and_then(Value::as_str).map(str::to_owned);
    let string_map = |key: &str| -> Result<Option<Value>, String> {
        let Some(value) = spec.get(key) else {
            return Ok(None);
        };
        let Some(map) = value.as_object() else {
            return Err(format!("Managed MCP {key} must be an object"));
        };
        if map.values().any(|value| !value.is_string()) {
            return Err(format!("Managed MCP {key} values must be strings"));
        }
        Ok((!map.is_empty()).then(|| value.clone()))
    };
    let args = match spec.get("args") {
        Some(Value::Array(values)) if values.iter().all(Value::is_string) => {
            Value::Array(values.clone())
        }
        Some(_) => return Err("Managed MCP args must be an array of strings".into()),
        None => Value::Array(Vec::new()),
    };
    let env = string_map("env")?;
    let headers = string_map("headers")?;
    let mut output = Map::new();
    macro_rules! insert {
        ($key:expr, $value:expr $(,)?) => {{
            output.insert($key.to_owned(), $value);
        }};
    }
    macro_rules! optional {
        ($key:expr, $value:expr) => {{
            if let Some(value) = $value {
                output.insert($key.to_owned(), value);
            }
        }};
    }
    match format {
        "claude" | "crush" | "zcode" => {
            insert!("type", Value::String(transport.to_owned()));
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default()),
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "gemini" => {
            if transport == "http" {
                insert!(
                    "httpUrl",
                    Value::String(string_field("url").unwrap_or_default()),
                );
                optional!("headers", headers);
            } else if transport == "sse" {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default()),
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "antigravity" => {
            if remote {
                if transport == "sse" {
                    insert!("type", Value::String("sse".into()));
                }
                insert!(
                    "serverUrl",
                    Value::String(string_field("url").unwrap_or_default()),
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default()),
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "cline" => {
            let mut nested = Map::new();
            if remote {
                nested.insert(
                    "type".into(),
                    Value::String(if transport == "sse" {
                        "sse".into()
                    } else {
                        "streamableHttp".into()
                    }),
                );
                nested.insert(
                    "url".into(),
                    Value::String(string_field("url").unwrap_or_default()),
                );
                if let Some(headers) = headers {
                    nested.insert("headers".into(), headers);
                }
            } else {
                nested.insert("type".into(), Value::String("stdio".into()));
                nested.insert(
                    "command".into(),
                    Value::String(string_field("command").unwrap_or_default()),
                );
                nested.insert("args".into(), args);
                if let Some(env) = env {
                    nested.insert("env".into(), env);
                }
            }
            insert!("transport", Value::Object(nested));
        }
        "commandcode" => {
            insert!(
                "transport",
                Value::String((if remote { "http" } else { "stdio" }).into())
            );
            insert!("enabled", Value::Bool(true));
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "copilot" => {
            insert!(
                "type",
                Value::String((if remote { transport } else { "local" }).into())
            );
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
            insert!("tools", Value::Array(vec![Value::String("*".into())]));
        }
        "devin" => {
            insert!("transport", Value::String(transport.to_owned()));
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "kimi" => {
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                insert!("transport", Value::String(transport.to_owned()));
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "omp" => {
            if remote {
                insert!("type", Value::String(transport.to_owned()));
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "opencode" => {
            if remote {
                insert!("type", Value::String("remote".into()));
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                let mut command = vec![Value::String(string_field("command").unwrap_or_default())];
                command.extend(args.as_array().cloned().unwrap_or_default());
                insert!("type", Value::String("local".into()));
                insert!("command", Value::Array(command));
                optional!("environment", env);
            }
            insert!("enabled", Value::Bool(true));
        }
        "zed" => {
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        "alma" => {
            if remote {
                insert!(
                    "url",
                    Value::String(string_field("url").unwrap_or_default())
                );
                optional!("headers", headers);
                if transport == "sse" {
                    insert!("transport", Value::String("sse".into()));
                }
            } else {
                insert!(
                    "command",
                    Value::String(string_field("command").unwrap_or_default())
                );
                insert!("args", args);
                optional!("env", env);
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(Value::Object(output)))
}

fn unsupported_library_mcp_fields(spec: &Value) -> Vec<&'static str> {
    let Some(object) = spec.as_object() else {
        return Vec::new();
    };
    object
        .keys()
        .filter_map(|key| match key.as_str() {
            "type" | "command" | "args" | "env" | "url" | "headers" => None,
            "timeout" | "toolCallTimeoutMs" | "cwd" => Some("per-server runtime options"),
            _ => Some("unknown server fields"),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn unsupported_library_mcp_fields_for_format(format: &str, spec: &Value) -> Vec<&'static str> {
    let mut fields = unsupported_library_mcp_fields(spec);
    if format == "codex" {
        fields.retain(|field| {
            *field != "per-server runtime options"
                || spec
                    .as_object()
                    .is_some_and(|object| object.keys().any(|key| key == "timeout"))
        });
        if spec.as_object().is_some_and(|object| {
            (object.contains_key("toolCallTimeoutMs") || object.contains_key("cwd"))
                && !object.contains_key("timeout")
        }) {
            fields.retain(|field| *field != "per-server runtime options");
        }
    }
    fields
}

fn json_object_path_mut<'a>(
    root: &'a mut Value,
    dotted_path: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    if !root.is_object() {
        return Err("Magpie Agent MCP destination must have a JSON object root".into());
    }
    let mut current = root;
    let parts = dotted_path.split('.').collect::<Vec<_>>();
    for part in parts {
        let object = current
            .as_object_mut()
            .ok_or_else(|| format!("MCP destination path {dotted_path} crosses a non-object"))?;
        current = object
            .entry(part.to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !current.is_object() {
            return Err(format!(
                "MCP destination path {dotted_path} is not an object"
            ));
        }
    }
    current
        .as_object_mut()
        .ok_or_else(|| format!("MCP destination path {dotted_path} is not an object"))
}

fn library_mcp_sidecar_path(target: &Path) -> Result<PathBuf, String> {
    let filename = target
        .file_name()
        .ok_or_else(|| "Magpie Agent MCP destination has no file name".to_owned())?
        .to_string_lossy();
    let path = target.with_file_name(format!(".{filename}.ccswitch-magpie-mcp.json"));
    resolve_home_path_without_symlinks(&path, &crate::config::get_home_dir())
}

fn read_library_mcp_ownership(
    path: &Path,
    format: &str,
) -> Result<(Vec<u8>, bool, MagpieAgentLibraryMcpOwnership), String> {
    let stored = read_regular_file_bounded(
        path,
        MAX_CONFIG_BYTES as u64,
        "Magpie Agent MCP ownership sidecar",
    )?;
    let existed = stored.is_some();
    let bytes = stored.unwrap_or_default();
    if bytes.is_empty() {
        return Ok((
            bytes,
            existed,
            MagpieAgentLibraryMcpOwnership {
                version: 1,
                format: format.to_owned(),
                owners: BTreeMap::new(),
            },
        ));
    }
    let ownership: MagpieAgentLibraryMcpOwnership = serde_json::from_slice(&bytes)
        .map_err(|_| "Magpie Agent MCP ownership sidecar is invalid".to_owned())?;
    if ownership.version != 1
        || ownership.format != format
        || ownership.owners.len() > 512
        || ownership.owners.values().any(|entries| {
            entries.len() > 512
                || entries.iter().any(|(id, hash)| {
                    id.trim().is_empty()
                        || id.len() > 256
                        || hash.len() != 64
                        || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
        })
    {
        return Err("Magpie Agent MCP ownership sidecar failed validation".into());
    }
    Ok((bytes, existed, ownership))
}

fn library_skills_sidecar_path(target: &Path) -> Result<PathBuf, String> {
    resolve_home_path_without_symlinks(
        &target.join(".cc-switch-agent-skills.json"),
        &crate::config::get_home_dir(),
    )
}

fn valid_skill_directory_name(value: &str) -> bool {
    if value.trim().is_empty() || value.len() > 128 || value.chars().any(char::is_control) {
        return false;
    }
    if value == ".cc-switch-agent-skills.json" {
        return false;
    }
    let mut components = Path::new(value).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

fn normalize_skill_relative_path(path: &Path) -> Result<String, String> {
    let mut parts = Vec::new();
    for component in path.components() {
        let Component::Normal(value) = component else {
            return Err("skill file path must stay inside its directory".into());
        };
        let value = value
            .to_str()
            .ok_or_else(|| "skill file names must be valid UTF-8".to_owned())?;
        if value.is_empty()
            || value == "."
            || value == ".."
            || value.contains(['/', '\\'])
            || value.chars().any(char::is_control)
        {
            return Err("skill file path contains an invalid component".into());
        }
        parts.push(value);
    }
    if parts.is_empty() {
        return Err("skill file path is empty".into());
    }
    Ok(parts.join("/"))
}

fn valid_skill_relative_path(value: &str) -> bool {
    if value.is_empty() || value.len() > 1024 {
        return false;
    }
    normalize_skill_relative_path(Path::new(value)).is_ok()
}

fn read_library_skills_ownership(
    path: &Path,
) -> Result<(Vec<u8>, bool, MagpieAgentLibrarySkillsOwnership), String> {
    let bytes = read_regular_file_bounded(
        path,
        MAX_LIBRARY_SKILLS_SIDECAR_BYTES as u64,
        "Magpie Agent Skills ownership sidecar",
    )?;
    let Some(bytes) = bytes else {
        return Ok((
            Vec::new(),
            false,
            MagpieAgentLibrarySkillsOwnership {
                version: 1,
                owners: BTreeMap::new(),
            },
        ));
    };
    let ownership: MagpieAgentLibrarySkillsOwnership = serde_json::from_slice(&bytes)
        .map_err(|_| "Magpie Agent Skills ownership sidecar is invalid".to_owned())?;
    if ownership.version != 1
        || ownership.owners.len() > 512
        || ownership.owners.iter().any(|(owner, skills)| {
            owner.trim().is_empty()
                || owner.len() > 512
                || skills.len() > MAX_LIBRARY_SKILLS
                || skills.iter().any(|(id, skill)| {
                    id.trim().is_empty()
                        || id.len() > 256
                        || !valid_skill_directory_name(&skill.directory)
                        || skill.files.is_empty()
                        || skill.files.len() > MAX_LIBRARY_SKILL_FILES
                        || skill.files.iter().any(|(relative, hash)| {
                            !valid_skill_relative_path(relative)
                                || hash.len() != 64
                                || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                })
        })
    {
        return Err("Magpie Agent Skills ownership sidecar failed validation".into());
    }
    Ok((bytes, true, ownership))
}

fn read_library_skill_ids(
    library: Option<&MagpieAgentLibraryDescriptor>,
    owner: &str,
) -> Result<Vec<String>, String> {
    let Some(raw_target) = library.and_then(|library| nonempty(&library.skills)) else {
        return Ok(Vec::new());
    };
    let target =
        resolve_home_path_without_symlinks(Path::new(raw_target), &crate::config::get_home_dir())?;
    let sidecar = library_skills_sidecar_path(&target)?;
    let (_, _, ownership) = read_library_skills_ownership(&sidecar)?;
    Ok(ownership
        .owners
        .get(owner)
        .map(|skills| skills.keys().cloned().collect())
        .unwrap_or_default())
}

fn collect_library_skill_files(source: &Path) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| format!("Cannot inspect managed Skill directory: {error}"))?;
    if !metadata.file_type().is_dir() {
        return Err("managed Skill directory is not a regular directory".into());
    }
    let mut pending = vec![(source.to_path_buf(), PathBuf::new())];
    let mut files = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut total_entries = 0usize;
    while let Some((directory, relative_directory)) = pending.pop() {
        for entry in fs::read_dir(&directory)
            .map_err(|error| format!("Cannot list managed Skill directory: {error}"))?
        {
            total_entries += 1;
            if total_entries > MAX_LIBRARY_SKILL_FILES * 4 {
                return Err("managed Skill contains too many filesystem entries".into());
            }
            let entry = entry.map_err(|error| error.to_string())?;
            let name = entry.file_name();
            let name_text = name
                .to_str()
                .ok_or_else(|| "managed Skill file names must be valid UTF-8".to_owned())?;
            if name_text.is_empty()
                || name_text == "."
                || name_text == ".."
                || name_text.contains(['/', '\\'])
                || name_text.chars().any(char::is_control)
            {
                return Err("managed Skill contains an invalid file name".into());
            }
            let path = entry.path();
            let relative = relative_directory.join(name);
            let relative_text = normalize_skill_relative_path(&relative)?;
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| format!("Cannot inspect managed Skill file: {error}"))?;
            if metadata.file_type().is_symlink() {
                return Err(format!(
                    "managed Skill contains a symbolic link at {relative_text}"
                ));
            }
            if metadata.is_dir() {
                pending.push((path, relative));
                continue;
            }
            if !metadata.is_file() {
                return Err(format!(
                    "managed Skill contains an unsupported file at {relative_text}"
                ));
            }
            if files.len() >= MAX_LIBRARY_SKILL_FILES {
                return Err("managed Skill has too many files for Agent projection".into());
            }
            let bytes = read_regular_file_bounded(
                &path,
                MAX_LIBRARY_SKILL_FILE_BYTES as u64,
                "managed Skill file",
            )?
            .ok_or_else(|| "managed Skill file disappeared while being read".to_owned())?;
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > MAX_LIBRARY_SKILLS_TOTAL_BYTES {
                return Err("managed Skill exceeds the Agent projection size limit".into());
            }
            files.insert(relative_text, bytes);
        }
    }
    if !files.contains_key("SKILL.md") {
        return Err("managed Skill has no root SKILL.md file".into());
    }
    Ok(files)
}

fn ensure_no_skill_destination_symlinks(root: &Path, path: &Path) -> Result<(), String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "Skill destination escapes the declared directory".to_owned())?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err("Skill destination contains an invalid path component".into());
        };
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!(
                    "Skill destination contains a symbolic link: {}",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(format!("Cannot inspect Skill destination: {error}")),
        }
    }
    Ok(())
}

fn read_library_skill_destination_file(
    root: &Path,
    relative: &str,
) -> Result<Option<Vec<u8>>, String> {
    if !valid_skill_relative_path(relative) {
        return Err("Skill destination relative path is invalid".into());
    }
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    ensure_no_skill_destination_symlinks(root, &path)?;
    let path = resolve_home_path_without_symlinks(&path, &crate::config::get_home_dir())?;
    read_regular_file_bounded(
        &path,
        MAX_LIBRARY_SKILL_FILE_BYTES as u64,
        "Magpie Agent Skill destination file",
    )
}

fn skill_target_relative(directory: &str, file: &str) -> Result<String, String> {
    if !valid_skill_directory_name(directory) || !valid_skill_relative_path(file) {
        return Err("Magpie Agent Skill destination path is invalid".into());
    }
    Ok(format!("{directory}/{file}"))
}

fn other_owner_hash_for_path(
    owners: &BTreeMap<String, BTreeMap<String, MagpieAgentLibrarySkillOwnership>>,
    owner: &str,
    target_relative: &str,
) -> Option<String> {
    let mut found: Option<String> = None;
    for (other_owner, skills) in owners {
        if other_owner == owner {
            continue;
        }
        for skill in skills.values() {
            for (file, hash) in &skill.files {
                if format!("{}/{}", skill.directory, file) != target_relative {
                    continue;
                }
                if found.as_ref().is_some_and(|existing| existing != hash) {
                    return Some(String::new());
                }
                found = Some(hash.clone());
            }
        }
    }
    found
}

fn update_other_owner_hashes(
    owners: &mut BTreeMap<String, BTreeMap<String, MagpieAgentLibrarySkillOwnership>>,
    owner: &str,
    target_relative: &str,
    new_hash: &str,
) {
    for (other_owner, skills) in owners {
        if other_owner == owner {
            continue;
        }
        for skill in skills.values_mut() {
            for (file, hash) in &mut skill.files {
                if format!("{}/{}", skill.directory, file) == target_relative {
                    *hash = new_hash.to_owned();
                }
            }
        }
    }
}

fn record_shared_skill_file(
    owners: &mut BTreeMap<String, BTreeMap<String, MagpieAgentLibrarySkillOwnership>>,
    owner: &str,
    skill_id: &str,
    directory: &str,
    relative_file: &str,
    hash: &str,
) {
    for (other_owner, skills) in owners {
        if other_owner == owner {
            continue;
        }
        if let Some(skill) = skills.get_mut(skill_id) {
            if skill.directory == directory {
                skill
                    .files
                    .insert(relative_file.to_owned(), hash.to_owned());
            }
        }
    }
}

fn library_skill_destination_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    if !valid_skill_relative_path(relative) {
        return Err("Magpie Agent Skill destination path is invalid".into());
    }
    let mut path = root.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    ensure_no_skill_destination_symlinks(root, &path)?;
    resolve_home_path_without_symlinks(&path, &crate::config::get_home_dir())
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn queue_library_skill_file_change(
    changes: &mut BTreeMap<PathBuf, AgentFileChange>,
    root: &Path,
    relative: &str,
    current: Option<Vec<u8>>,
    next: Option<Vec<u8>>,
) -> Result<(), String> {
    if current == next {
        return Ok(());
    }
    let target_path = library_skill_destination_path(root, relative)?;
    changes.insert(
        target_path.clone(),
        AgentFileChange {
            target_path,
            old_bytes: current.clone().unwrap_or_default(),
            next_bytes: next.clone().unwrap_or_default(),
            existed: current.is_some(),
            next_exists: next.is_some(),
            max_bytes: MAX_LIBRARY_SKILL_FILE_BYTES as u64,
        },
    );
    Ok(())
}

fn library_skill_has_other_owner(
    owners: &BTreeMap<String, BTreeMap<String, MagpieAgentLibrarySkillOwnership>>,
    owner: &str,
    skill_id: &str,
    directory: &str,
) -> bool {
    owners.iter().any(|(other_owner, skills)| {
        other_owner != owner
            && skills
                .get(skill_id)
                .is_some_and(|skill| skill.directory == directory)
    })
}

fn build_library_skills_changes(
    descriptor: &MagpieAgentDescriptor,
    skills: &[MagpieAgentLibrarySkillInput],
    selected_skill_ids: &[String],
    owner: &str,
) -> Result<LibrarySkillChanges, String> {
    let Some(library) = descriptor.library.as_ref() else {
        return Ok(LibrarySkillChanges {
            warnings: if selected_skill_ids.is_empty() {
                Vec::new()
            } else {
                vec!["skills were selected but this Agent declares no Library".into()]
            },
            ..Default::default()
        });
    };
    let Some(raw_target) = nonempty(&library.skills) else {
        return Ok(LibrarySkillChanges {
            warnings: if selected_skill_ids.is_empty() {
                Vec::new()
            } else {
                vec!["skills were selected but this Agent declares no Skills destination".into()]
            },
            ..Default::default()
        });
    };
    let target =
        resolve_home_path_without_symlinks(Path::new(raw_target), &crate::config::get_home_dir())?;
    let managed_skills_root = crate::services::skill::SkillService::ssot_path();
    if paths_overlap(&target, &managed_skills_root) {
        return Err(
            "Magpie Agent Skills destination cannot overlap the managed Skills Library".into(),
        );
    }
    if let Ok(metadata) = fs::symlink_metadata(&target) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Magpie Agent Skills destination must be a regular directory".into());
        }
    }
    let sidecar = library_skills_sidecar_path(&target)?;
    if sidecar == target {
        return Err("Magpie Agent Skills destination collides with its ownership record".into());
    }
    let (sidecar_old_bytes, sidecar_existed, mut ownership) =
        read_library_skills_ownership(&sidecar)?;
    let previous_entries = ownership.owners.remove(owner).unwrap_or_default();
    if selected_skill_ids.len() > MAX_LIBRARY_SKILLS {
        return Err("Too many Skills were selected for this Magpie Agent".into());
    }
    let selected = selected_skill_ids.iter().cloned().collect::<BTreeSet<_>>();
    if selected.len() != selected_skill_ids.len()
        || selected
            .iter()
            .any(|id| id.trim().is_empty() || id.len() > 256)
    {
        return Err("Magpie Agent Skill selection contains duplicate or invalid IDs".into());
    }

    let mut unsupported = Vec::new();
    let mut desired = BTreeMap::<String, (String, BTreeMap<String, Vec<u8>>)>::new();
    let mut unavailable = BTreeSet::new();
    let mut total_bytes = 0usize;
    let mut total_files = 0usize;
    if !selected.is_empty() {
        let ssot = crate::services::skill::SkillService::get_ssot_dir()
            .map_err(|error| format!("Cannot resolve the managed Skills directory: {error}"))?
            .canonicalize()
            .map_err(|error| format!("Cannot resolve the managed Skills directory: {error}"))?;
        for skill in skills {
            if !selected.contains(&skill.id) {
                continue;
            }
            if !valid_skill_directory_name(&skill.directory) {
                unsupported.push(format!(
                    "skill {}: invalid managed directory name",
                    skill.id
                ));
                unavailable.insert(skill.id.clone());
                continue;
            }
            let source = match crate::services::skill::SkillService::get_installed_skill_dir(
                &skill.directory,
            ) {
                Ok(source) => source,
                Err(error) => {
                    unsupported.push(format!(
                        "skill {}: cannot resolve source: {error}",
                        skill.id
                    ));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
            };
            match fs::symlink_metadata(&source) {
                Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                    unsupported.push(format!(
                        "skill {}: managed source is not a regular directory",
                        skill.id
                    ));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
                Ok(_) => {}
                Err(error) => {
                    unsupported.push(format!(
                        "skill {}: source is unavailable: {error}",
                        skill.id
                    ));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
            }
            let canonical_source = match source.canonicalize() {
                Ok(source) if source.starts_with(&ssot) => source,
                Ok(_) => {
                    unsupported.push(format!(
                        "skill {}: source escapes the managed Skills directory",
                        skill.id
                    ));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
                Err(error) => {
                    unsupported.push(format!(
                        "skill {}: source is unavailable: {error}",
                        skill.id
                    ));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
            };
            let files = match collect_library_skill_files(&canonical_source) {
                Ok(files) => files,
                Err(error) => {
                    unsupported.push(format!("skill {}: {error}", skill.id));
                    unavailable.insert(skill.id.clone());
                    continue;
                }
            };
            let skill_bytes = files.values().map(Vec::len).sum::<usize>();
            if total_bytes.saturating_add(skill_bytes) > MAX_LIBRARY_SKILLS_TOTAL_BYTES
                || total_files.saturating_add(files.len()) > MAX_LIBRARY_SKILL_TOTAL_FILES
            {
                unsupported.push(format!(
                    "skill {}: combined Agent Skills projection exceeds its file or size limit",
                    skill.id
                ));
                unavailable.insert(skill.id.clone());
                continue;
            }
            total_bytes += skill_bytes;
            total_files += files.len();
            if desired
                .insert(skill.id.clone(), (skill.directory.clone(), files))
                .is_some()
            {
                return Err("Managed Skills contain a duplicate ID".into());
            }
        }
    }
    let available_ids = skills
        .iter()
        .map(|skill| skill.id.clone())
        .collect::<BTreeSet<_>>();
    for id in selected.difference(&available_ids) {
        unsupported.push(format!(
            "skill {id}: no longer exists in the managed Skills Library"
        ));
        unavailable.insert(id.clone());
    }

    let mut file_changes = BTreeMap::<PathBuf, AgentFileChange>::new();
    let mut new_owner_entries = BTreeMap::new();
    let mut processed_target_paths = BTreeSet::new();
    for (skill_id, previous) in &previous_entries {
        if unavailable.contains(skill_id) {
            new_owner_entries.insert(skill_id.clone(), previous.clone());
            continue;
        }
        let next_skill = desired.get(skill_id);
        let same_directory =
            next_skill.is_some_and(|(directory, _)| directory == &previous.directory);
        let mut next_files = BTreeMap::new();
        for (relative_file, previous_hash) in &previous.files {
            let target_relative = skill_target_relative(&previous.directory, relative_file)?;
            processed_target_paths.insert(target_relative.clone());
            let desired_bytes = next_skill
                .filter(|_| same_directory)
                .and_then(|(_, files)| files.get(relative_file));
            let current = match read_library_skill_destination_file(&target, &target_relative) {
                Ok(current) => current,
                Err(error) => {
                    unsupported.push(format!("skill {skill_id}: {error}"));
                    if same_directory {
                        next_files.insert(relative_file.clone(), previous_hash.clone());
                    }
                    continue;
                }
            };
            let Some(current_bytes) = current else {
                if let Some(next_bytes) = desired_bytes {
                    queue_library_skill_file_change(
                        &mut file_changes,
                        &target,
                        &target_relative,
                        None,
                        Some(next_bytes.clone()),
                    )?;
                    let next_hash = sha256(next_bytes);
                    record_shared_skill_file(
                        &mut ownership.owners,
                        owner,
                        skill_id,
                        &previous.directory,
                        relative_file,
                        &next_hash,
                    );
                    next_files.insert(relative_file.clone(), next_hash);
                }
                continue;
            };
            let current_hash = sha256(&current_bytes);
            match desired_bytes {
                Some(next_bytes) if current_hash == *previous_hash => {
                    let next_hash = sha256(next_bytes);
                    if current_hash != next_hash {
                        queue_library_skill_file_change(
                            &mut file_changes,
                            &target,
                            &target_relative,
                            Some(current_bytes),
                            Some(next_bytes.clone()),
                        )?;
                        update_other_owner_hashes(
                            &mut ownership.owners,
                            owner,
                            &target_relative,
                            &next_hash,
                        );
                        record_shared_skill_file(
                            &mut ownership.owners,
                            owner,
                            skill_id,
                            &previous.directory,
                            relative_file,
                            &next_hash,
                        );
                    }
                    next_files.insert(relative_file.clone(), next_hash);
                }
                Some(_) => {
                    unsupported.push(format!(
                        "skill {skill_id}: manual edit to {relative_file} is preserved"
                    ));
                    next_files.insert(relative_file.clone(), previous_hash.clone());
                }
                None if current_hash == *previous_hash => {
                    if other_owner_hash_for_path(&ownership.owners, owner, &target_relative)
                        .is_none()
                    {
                        queue_library_skill_file_change(
                            &mut file_changes,
                            &target,
                            &target_relative,
                            Some(current_bytes),
                            None,
                        )?;
                    }
                }
                None => unsupported.push(format!(
                    "skill {skill_id}: manual edit to {relative_file} is preserved"
                )),
            }
        }
        if same_directory {
            for (relative_file, next_bytes) in &next_skill.expect("same directory has a source").1 {
                if previous.files.contains_key(relative_file) {
                    continue;
                }
                let target_relative = skill_target_relative(&previous.directory, relative_file)?;
                processed_target_paths.insert(target_relative.clone());
                let current = read_library_skill_destination_file(&target, &target_relative)?;
                if let Some(current_bytes) = current {
                    let current_hash = sha256(&current_bytes);
                    let other_hash =
                        other_owner_hash_for_path(&ownership.owners, owner, &target_relative);
                    if other_hash.as_deref() == Some(current_hash.as_str())
                        && current_hash == sha256(next_bytes)
                    {
                        next_files.insert(relative_file.clone(), current_hash);
                    } else {
                        unsupported.push(format!(
                            "skill {skill_id}: unmanaged file {relative_file} is preserved"
                        ));
                    }
                } else {
                    queue_library_skill_file_change(
                        &mut file_changes,
                        &target,
                        &target_relative,
                        None,
                        Some(next_bytes.clone()),
                    )?;
                    let next_hash = sha256(next_bytes);
                    record_shared_skill_file(
                        &mut ownership.owners,
                        owner,
                        skill_id,
                        &previous.directory,
                        relative_file,
                        &next_hash,
                    );
                    next_files.insert(relative_file.clone(), next_hash);
                }
            }
        }
        if !next_files.is_empty() {
            new_owner_entries.insert(
                skill_id.clone(),
                MagpieAgentLibrarySkillOwnership {
                    directory: if same_directory {
                        previous.directory.clone()
                    } else {
                        next_skill
                            .map(|(directory, _)| directory.clone())
                            .unwrap_or_default()
                    },
                    files: next_files,
                },
            );
        }
    }

    for (skill_id, (directory, files)) in &desired {
        if previous_entries.contains_key(skill_id) {
            if previous_entries[skill_id].directory != *directory {
                // A descriptor can change its installed directory while retaining
                // the same stable Skill ID. The former path was reconciled above.
            } else {
                continue;
            }
        }
        let target_skill_dir = target.join(directory);
        let other_claims =
            library_skill_has_other_owner(&ownership.owners, owner, skill_id, directory);
        let previous_same_directory = previous_entries
            .get(skill_id)
            .is_some_and(|previous| previous.directory == *directory);
        if !previous_same_directory && target_skill_dir.exists() && !other_claims {
            unsupported.push(format!(
                "skill {skill_id}: an unmanaged destination directory is preserved"
            ));
            continue;
        }
        let mut managed_files = BTreeMap::new();
        for (relative_file, next_bytes) in files {
            let target_relative = skill_target_relative(directory, relative_file)?;
            if processed_target_paths.contains(&target_relative) {
                continue;
            }
            let current = read_library_skill_destination_file(&target, &target_relative)?;
            if let Some(current_bytes) = current {
                let current_hash = sha256(&current_bytes);
                let other_hash =
                    other_owner_hash_for_path(&ownership.owners, owner, &target_relative);
                if other_hash.as_deref() == Some(current_hash.as_str())
                    && current_hash == sha256(next_bytes)
                {
                    managed_files.insert(relative_file.clone(), current_hash);
                } else {
                    unsupported.push(format!(
                        "skill {skill_id}: unmanaged file {relative_file} is preserved"
                    ));
                }
            } else {
                queue_library_skill_file_change(
                    &mut file_changes,
                    &target,
                    &target_relative,
                    None,
                    Some(next_bytes.clone()),
                )?;
                let next_hash = sha256(next_bytes);
                record_shared_skill_file(
                    &mut ownership.owners,
                    owner,
                    skill_id,
                    directory,
                    relative_file,
                    &next_hash,
                );
                managed_files.insert(relative_file.clone(), next_hash);
            }
        }
        if !managed_files.is_empty() {
            new_owner_entries.insert(
                skill_id.clone(),
                MagpieAgentLibrarySkillOwnership {
                    directory: directory.clone(),
                    files: managed_files,
                },
            );
        }
    }

    let projected_skill_ids = new_owner_entries.keys().cloned().collect::<Vec<_>>();
    if !new_owner_entries.is_empty() {
        ownership.owners.insert(owner.to_owned(), new_owner_entries);
    }
    let next_sidecar_exists = !ownership.owners.is_empty();
    let next_sidecar_bytes = if next_sidecar_exists {
        serde_json::to_vec_pretty(&ownership)
            .map_err(|error| format!("Cannot encode Magpie Agent Skills ownership: {error}"))?
    } else {
        Vec::new()
    };
    if next_sidecar_bytes.len() > MAX_LIBRARY_SKILLS_SIDECAR_BYTES {
        return Err("Magpie Agent Skills ownership sidecar exceeds 1 MiB".into());
    }
    let mut changes = file_changes.into_values().collect::<Vec<_>>();
    if next_sidecar_bytes != sidecar_old_bytes || next_sidecar_exists != sidecar_existed {
        changes.push(AgentFileChange {
            target_path: sidecar,
            old_bytes: sidecar_old_bytes,
            next_bytes: next_sidecar_bytes,
            existed: sidecar_existed,
            next_exists: next_sidecar_exists,
            max_bytes: MAX_LIBRARY_SKILLS_SIDECAR_BYTES as u64,
        });
    }
    Ok(LibrarySkillChanges {
        changes,
        warnings: unsupported,
        projected_skill_ids,
    })
}

fn mcp_toml_table(format: &str, spec: &Value) -> Result<toml_edit::Table, String> {
    crate::mcp::validation::validate_server_spec(spec)
        .map_err(|error| format!("Invalid managed MCP source: {error}"))?;
    match format {
        "codex" => crate::mcp::codex::json_server_to_codex_toml_table(spec)
            .map_err(|error| error.to_string()),
        "grok" => crate::mcp::grokbuild::json_server_to_grokbuild_toml_table(spec)
            .map_err(|error| error.to_string()),
        _ => Err(format!("TOML MCP format {format} is not supported")),
    }
}

fn toml_item_hash(id: &str, item: &toml_edit::Item) -> String {
    let mut document = toml_edit::DocumentMut::new();
    let mut servers = toml_edit::Table::new();
    servers.insert(id, item.clone());
    document["mcp_servers"] = toml_edit::Item::Table(servers);
    sha256(document.to_string().as_bytes())
}

fn build_library_mcp_toml_changes(
    descriptor: &MagpieAgentDescriptor,
    servers: &[MagpieAgentLibraryMcpServerInput],
    owner: &str,
    format: &str,
    source_app: &str,
) -> Result<(Vec<AgentFileChange>, Vec<String>), String> {
    let Some(raw_target) = descriptor
        .library
        .as_ref()
        .and_then(|library| nonempty(&library.mcp))
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let target =
        resolve_home_path_without_symlinks(Path::new(raw_target), &crate::config::get_home_dir())?;
    let sidecar = library_mcp_sidecar_path(&target)?;
    if target == sidecar {
        return Err("Magpie Agent MCP destination collides with its ownership sidecar".into());
    }
    let target_bytes = read_regular_file_bounded(
        &target,
        MAX_CONFIG_BYTES as u64,
        "Magpie Agent MCP destination",
    )?;
    let target_existed = target_bytes.is_some();
    let old_bytes = target_bytes.unwrap_or_default();
    let mut document = if old_bytes.is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        std::str::from_utf8(&old_bytes)
            .map_err(|_| "Magpie Agent TOML MCP destination is not UTF-8".to_owned())?
            .parse::<toml_edit::DocumentMut>()
            .map_err(|error| format!("Invalid TOML MCP destination: {error}"))?
    };
    let (sidecar_old_bytes, sidecar_existed, mut ownership) =
        read_library_mcp_ownership(&sidecar, format)?;
    let previous_entries = ownership.owners.remove(owner).unwrap_or_default();
    let desired_by_id = servers
        .iter()
        .filter(|server| server.enabled_apps.iter().any(|app| app == source_app))
        .map(|server| (server.id.as_str(), server))
        .collect::<BTreeMap<_, _>>();
    let mut unsupported = Vec::new();
    let mut projected = BTreeMap::<String, toml_edit::Table>::new();
    for (id, server) in desired_by_id {
        if crate::mcp::validation::spec_transport_type(&server.server) == "sse" {
            unsupported.push(format!(
                "mcp {id}: SSE transport is not supported by {format}"
            ));
            continue;
        }
        match mcp_toml_table(format, &server.server) {
            Ok(table) => {
                for field in unsupported_library_mcp_fields_for_format(format, &server.server) {
                    unsupported.push(format!("mcp {id}: {field} are not projected"));
                }
                projected.insert(id.to_owned(), table);
            }
            Err(error) => unsupported.push(format!("mcp {id}: {error}")),
        }
    }

    if document
        .get("mcp_servers")
        .is_some_and(|item| item.as_table_like().is_none())
    {
        return Err("TOML MCP destination mcp_servers is not a table".into());
    }
    let has_mcp_root = document
        .get("mcp_servers")
        .and_then(toml_edit::Item::as_table_like)
        .is_some();
    let mut managed_entries = BTreeMap::new();
    let mut remove_empty_root = false;
    let mut toml_root_changed = false;
    if has_mcp_root || !projected.is_empty() {
        let entries = toml_document_mcp_servers_mut(&mut document)?;
        for (id, previous_hash) in &previous_entries {
            if projected.contains_key(id) {
                continue;
            }
            let current_hash = entries
                .get(id)
                .filter(|item| !item.is_none())
                .map(|item| toml_item_hash(id, item));
            let owned_by_other = ownership
                .owners
                .values()
                .any(|items| items.get(id) == current_hash.as_ref());
            if current_hash.as_ref() == Some(previous_hash) && !owned_by_other {
                toml_root_changed |= entries.remove(id).is_some();
            } else if current_hash.is_some() && current_hash.as_ref() != Some(previous_hash) {
                unsupported.push(format!(
                    "mcp {id}: a manual edit to the prior managed entry was detected and is preserved"
                ));
            }
        }
        for (id, table) in projected {
            let desired_item = toml_edit::Item::Table(table);
            let desired_hash = toml_item_hash(&id, &desired_item);
            let current = entries.get(&id).filter(|item| !item.is_none()).cloned();
            let current_hash = current.as_ref().map(|item| toml_item_hash(&id, item));
            let owner_hash = previous_entries.get(&id);
            let other_hash = ownership
                .owners
                .values()
                .filter_map(|items| items.get(&id))
                .next();
            match (current, current_hash.as_ref(), owner_hash, other_hash) {
                (Some(_), Some(current_hash), Some(owned_hash), other)
                    if current_hash == owned_hash
                        && other.is_none_or(|hash| {
                            hash == current_hash && desired_hash == *current_hash
                        }) =>
                {
                    if current_hash != &desired_hash {
                        entries.insert(&id, desired_item);
                        toml_root_changed = true;
                    }
                    let applied_hash = entries
                        .get(&id)
                        .filter(|item| !item.is_none())
                        .map(|item| toml_item_hash(&id, item))
                        .unwrap_or(desired_hash);
                    managed_entries.insert(id, applied_hash);
                }
                (Some(_), Some(current_hash), None, Some(other_hash))
                    if current_hash == other_hash =>
                {
                    if current_hash == &desired_hash {
                        managed_entries.insert(id, current_hash.to_owned());
                    } else {
                        unsupported.push(format!("mcp {id}: already managed by another Agent"));
                    }
                }
                (Some(_), _, _, _) => unsupported.push(format!(
                    "mcp {id}: an unmanaged entry with this name is preserved"
                )),
                (None, _, _, Some(_)) => unsupported.push(format!(
                    "mcp {id}: another Agent owns this name but its entry is missing"
                )),
                (None, _, _, _) => {
                    entries.insert(&id, desired_item);
                    toml_root_changed = true;
                    let applied_hash = entries
                        .get(&id)
                        .filter(|item| !item.is_none())
                        .map(|item| toml_item_hash(&id, item))
                        .unwrap_or(desired_hash);
                    managed_entries.insert(id, applied_hash);
                }
            }
        }
        remove_empty_root =
            entries.is_empty() && ownership.owners.is_empty() && !previous_entries.is_empty();
    }
    if remove_empty_root {
        document.as_table_mut().remove("mcp_servers");
        toml_root_changed = true;
    }
    if !managed_entries.is_empty() {
        ownership.owners.insert(owner.to_owned(), managed_entries);
    }
    let next_target_bytes = if !toml_root_changed {
        old_bytes.clone()
    } else {
        document.to_string().into_bytes()
    };
    if next_target_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent TOML MCP destination exceeds 1 MiB after projection".into());
    }
    let next_sidecar_exists = !ownership.owners.is_empty();
    let sidecar_bytes = if next_sidecar_exists {
        serde_json::to_vec_pretty(&ownership)
            .map_err(|error| format!("Cannot encode Magpie Agent MCP ownership: {error}"))?
    } else {
        Vec::new()
    };
    if sidecar_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent MCP ownership sidecar exceeds 1 MiB".into());
    }
    let mut changes = Vec::new();
    if next_target_bytes != old_bytes {
        changes.push(AgentFileChange {
            target_path: target,
            old_bytes,
            next_bytes: next_target_bytes,
            existed: target_existed,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    if sidecar_bytes != sidecar_old_bytes || next_sidecar_exists != sidecar_existed {
        changes.push(AgentFileChange {
            target_path: sidecar,
            old_bytes: sidecar_old_bytes,
            next_bytes: sidecar_bytes,
            existed: sidecar_existed,
            next_exists: next_sidecar_exists,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    Ok((changes, unsupported))
}

fn toml_document_mcp_servers_mut(
    document: &mut toml_edit::DocumentMut,
) -> Result<&mut dyn toml_edit::TableLike, String> {
    if document
        .get("mcp_servers")
        .and_then(toml_edit::Item::as_table_like)
        .is_none()
    {
        if document
            .get("mcp_servers")
            .is_some_and(|item| !item.is_none())
        {
            return Err("TOML MCP destination mcp_servers is not a table".into());
        }
        document["mcp_servers"] = toml_edit::table();
    }
    document
        .get_mut("mcp_servers")
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| "TOML MCP destination mcp_servers is not a table".to_owned())
}

fn yaml_mcp_entry_hash(entry: &serde_yaml::Value) -> Result<String, String> {
    let json = serde_json::to_value(entry)
        .map_err(|error| format!("Could not inspect Hermes MCP entry: {error}"))?;
    let bytes = serde_json::to_vec(&json)
        .map_err(|error| format!("Could not hash Hermes MCP entry: {error}"))?;
    Ok(sha256(&bytes))
}

fn build_library_mcp_hermes_yaml_changes(
    descriptor: &MagpieAgentDescriptor,
    servers: &[MagpieAgentLibraryMcpServerInput],
    owner: &str,
    source_app: &str,
) -> Result<(Vec<AgentFileChange>, Vec<String>), String> {
    let Some(raw_target) = descriptor
        .library
        .as_ref()
        .and_then(|library| nonempty(&library.mcp))
    else {
        return Ok((Vec::new(), Vec::new()));
    };
    let target =
        resolve_home_path_without_symlinks(Path::new(raw_target), &crate::config::get_home_dir())?;
    let sidecar = library_mcp_sidecar_path(&target)?;
    if target == sidecar {
        return Err("Magpie Agent MCP destination collides with its ownership sidecar".into());
    }
    let target_bytes = read_regular_file_bounded(
        &target,
        MAX_CONFIG_BYTES as u64,
        "Magpie Agent Hermes MCP destination",
    )?;
    let target_existed = target_bytes.is_some();
    let old_bytes = target_bytes.unwrap_or_default();
    let old_text = std::str::from_utf8(&old_bytes)
        .map_err(|_| "Magpie Agent Hermes MCP destination is not UTF-8".to_owned())?;
    let parsed_text = crate::hermes_config::deduplicate_top_level_keys(old_text);
    let root = if parsed_text.trim().is_empty() {
        serde_yaml::Value::Mapping(serde_yaml::Mapping::new())
    } else {
        serde_yaml::from_str::<serde_yaml::Value>(&parsed_text)
            .map_err(|error| format!("Invalid Hermes MCP YAML destination: {error}"))?
    };
    let Some(root_map) = root.as_mapping() else {
        return Err("Hermes MCP YAML destination must contain a mapping root".into());
    };
    let mcp_key = serde_yaml::Value::String("mcp_servers".into());
    let existing_mcp = root_map.get(&mcp_key).cloned();
    if existing_mcp
        .as_ref()
        .is_some_and(|value| !value.is_mapping())
    {
        return Err("Hermes mcp_servers destination must be a mapping".into());
    }
    let has_mcp_root = existing_mcp.is_some();
    let original_mcp = existing_mcp.clone();
    let mut entries = existing_mcp
        .and_then(|value| value.as_mapping().cloned())
        .unwrap_or_default();

    let (sidecar_old_bytes, sidecar_existed, mut ownership) =
        read_library_mcp_ownership(&sidecar, "hermes")?;
    let previous_entries = ownership.owners.remove(owner).unwrap_or_default();
    let desired_by_id = servers
        .iter()
        .filter(|server| server.enabled_apps.iter().any(|app| app == source_app))
        .map(|server| (server.id.as_str(), server))
        .collect::<BTreeMap<_, _>>();
    let mut unsupported = Vec::new();
    let mut projected = BTreeMap::<String, serde_yaml::Value>::new();
    for (id, server) in desired_by_id {
        match crate::mcp::hermes::convert_to_hermes_format(&server.server) {
            Ok(value) => {
                for field in unsupported_library_mcp_fields_for_format("hermes", &server.server) {
                    unsupported.push(format!("mcp {id}: {field} are not projected"));
                }
                let mut value = value;
                if crate::mcp::validation::spec_transport_type(&server.server) == "sse" {
                    if let Some(object) = value.as_object_mut() {
                        object.insert("transport".into(), Value::String("sse".into()));
                    }
                }
                let value = serde_yaml::to_value(value)
                    .map_err(|error| format!("Cannot convert Hermes MCP entry: {error}"))?;
                projected.insert(id.to_owned(), value);
            }
            Err(error) => unsupported.push(format!("mcp {id}: {error}")),
        }
    }

    let mut managed_entries = BTreeMap::new();
    if has_mcp_root || !projected.is_empty() {
        for (id, previous_hash) in &previous_entries {
            if projected.contains_key(id) {
                continue;
            }
            let key = serde_yaml::Value::String(id.clone());
            let current_hash = entries.get(&key).map(yaml_mcp_entry_hash).transpose()?;
            let owned_by_other = ownership
                .owners
                .values()
                .any(|items| items.get(id) == current_hash.as_ref());
            if current_hash.as_ref() == Some(previous_hash) && !owned_by_other {
                entries.remove(&key);
            } else if current_hash.is_some() && current_hash.as_ref() != Some(previous_hash) {
                unsupported.push(format!(
                    "mcp {id}: a manual edit to the prior managed entry was detected and is preserved"
                ));
            }
        }
        for (id, desired) in projected {
            let key = serde_yaml::Value::String(id.clone());
            let desired_hash = yaml_mcp_entry_hash(&desired)?;
            let current = entries.get(&key).cloned();
            let current_hash = current.as_ref().map(yaml_mcp_entry_hash).transpose()?;
            let owner_hash = previous_entries.get(&id);
            let other_hash = ownership
                .owners
                .values()
                .filter_map(|items| items.get(&id))
                .next();
            match (current, current_hash.as_ref(), owner_hash, other_hash) {
                (Some(_), Some(current_hash), Some(owned_hash), other)
                    if current_hash == owned_hash
                        && other.is_none_or(|hash| {
                            hash == current_hash && desired_hash == *current_hash
                        }) =>
                {
                    entries.insert(key, desired);
                    managed_entries.insert(id, desired_hash);
                }
                (Some(_), Some(current_hash), None, Some(other_hash))
                    if current_hash == other_hash =>
                {
                    if current_hash == &desired_hash {
                        managed_entries.insert(id, desired_hash);
                    } else {
                        unsupported.push(format!("mcp {id}: already managed by another Agent"));
                    }
                }
                (Some(_), _, _, _) => unsupported.push(format!(
                    "mcp {id}: an unmanaged entry with this name is preserved"
                )),
                (None, _, _, Some(_)) => unsupported.push(format!(
                    "mcp {id}: another Agent owns this name but its entry is missing"
                )),
                (None, _, _, _) => {
                    entries.insert(key, desired);
                    managed_entries.insert(id, desired_hash);
                }
            }
        }
    }
    if !managed_entries.is_empty() {
        ownership.owners.insert(owner.to_owned(), managed_entries);
    }
    let remove_empty_root =
        entries.is_empty() && ownership.owners.is_empty() && !previous_entries.is_empty();
    let next_mcp = if !remove_empty_root && (has_mcp_root || !ownership.owners.is_empty()) {
        Some(serde_yaml::Value::Mapping(entries.clone()))
    } else {
        None
    };
    let mcp_changed = next_mcp != original_mcp;
    let next_bytes = if !mcp_changed {
        old_bytes.clone()
    } else if let Some(next_mcp) = next_mcp.as_ref() {
        crate::hermes_config::replace_yaml_section(old_text, "mcp_servers", next_mcp)
            .map_err(|error| error.to_string())?
            .into_bytes()
    } else {
        crate::hermes_config::remove_yaml_section(old_text, "mcp_servers").into_bytes()
    };
    if next_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent Hermes MCP destination exceeds 1 MiB after projection".into());
    }
    let next_sidecar_exists = !ownership.owners.is_empty();
    let sidecar_bytes = if next_sidecar_exists {
        serde_json::to_vec_pretty(&ownership)
            .map_err(|error| format!("Cannot encode Magpie Agent MCP ownership: {error}"))?
    } else {
        Vec::new()
    };
    if sidecar_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent MCP ownership sidecar exceeds 1 MiB".into());
    }
    let mut changes = Vec::new();
    if next_bytes != old_bytes {
        changes.push(AgentFileChange {
            target_path: target,
            old_bytes,
            next_bytes,
            existed: target_existed,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    if sidecar_bytes != sidecar_old_bytes || next_sidecar_exists != sidecar_existed {
        changes.push(AgentFileChange {
            target_path: sidecar,
            old_bytes: sidecar_old_bytes,
            next_bytes: sidecar_bytes,
            existed: sidecar_existed,
            next_exists: next_sidecar_exists,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    Ok((changes, unsupported))
}

fn build_library_mcp_changes(
    descriptor: &MagpieAgentDescriptor,
    servers: &[MagpieAgentLibraryMcpServerInput],
    owner: &str,
) -> Result<(Vec<AgentFileChange>, Vec<String>), String> {
    let Some(library) = descriptor.library.as_ref() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let Some(raw_target) = nonempty(&library.mcp) else {
        return Ok((Vec::new(), unsupported_library_destinations(Some(library))));
    };
    let format = library.mcp_format.trim().to_ascii_lowercase();
    let Some(root_key) = library_mcp_root(&format) else {
        return Ok((
            Vec::new(),
            vec![format!("mcp format {format}: unsupported target layout")],
        ));
    };
    let Some(source_app) = library_mcp_source_app(&format) else {
        return Ok((
            Vec::new(),
            vec![format!(
                "mcp format {format}: no matching managed client source"
            )],
        ));
    };
    if matches!(format.as_str(), "codex" | "grok") {
        return build_library_mcp_toml_changes(
            descriptor,
            servers,
            owner,
            &format,
            source_app.as_str(),
        );
    }
    if format == "hermes" {
        return build_library_mcp_hermes_yaml_changes(
            descriptor,
            servers,
            owner,
            source_app.as_str(),
        );
    }
    let target = resolve_home_path(Path::new(raw_target), &crate::config::get_home_dir())?;
    let sidecar = library_mcp_sidecar_path(&target)?;
    if target == sidecar {
        return Err("Magpie Agent MCP destination collides with its ownership sidecar".into());
    }
    let target_existed = target.exists();
    let old_bytes = read_config_bytes(&target)?;
    if old_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent MCP destination exceeds 1 MiB".into());
    }
    let is_jsonc = is_jsonc_path(&target.to_string_lossy(), "");
    let mut before = if old_bytes.is_empty() {
        Value::Object(Map::new())
    } else {
        parse_config_bytes(&old_bytes, is_jsonc)?
    };
    if !before.is_object() {
        return Err("Magpie Agent MCP destination must contain a JSON object".into());
    }
    let original = before.clone();
    let mut after_root = json_object_path_mut(&mut before, root_key)?.clone();

    let (sidecar_old_bytes, sidecar_existed, mut ownership) =
        read_library_mcp_ownership(&sidecar, &format)?;
    let previous_entries = ownership.owners.remove(owner).unwrap_or_default();
    let desired_by_id = servers
        .iter()
        .filter(|server| {
            server
                .enabled_apps
                .iter()
                .any(|app| app == source_app.as_str())
        })
        .map(|server| (server.id.as_str(), server))
        .collect::<BTreeMap<_, _>>();
    let mut unsupported = Vec::new();

    let mut projected_by_id = BTreeMap::<String, Value>::new();
    for (id, source) in &desired_by_id {
        match library_mcp_object(&format, &source.server)? {
            Some(projected) => {
                for field in unsupported_library_mcp_fields(&source.server) {
                    unsupported.push(format!("mcp {id}: {field} are not projected"));
                }
                projected_by_id.insert((*id).to_owned(), projected);
            }
            None => unsupported.push(format!("mcp {id}: transport is not supported by {format}")),
        }
    }

    for (id, previous_hash) in &previous_entries {
        if projected_by_id.contains_key(id) {
            continue;
        }
        let current_hash = after_root
            .get(id)
            .map(|value| serde_json::to_vec(value).map(|bytes| sha256(&bytes)))
            .transpose()
            .map_err(|error| error.to_string())?;
        let owned_by_other = ownership
            .owners
            .values()
            .any(|entries| entries.get(id) == current_hash.as_ref());
        if current_hash.as_ref() == Some(previous_hash) && !owned_by_other {
            after_root.remove(id);
        } else if current_hash.is_some() && current_hash.as_ref() != Some(previous_hash) {
            unsupported.push(format!(
                "mcp {id}: a manual edit to the prior managed entry was detected and is preserved"
            ));
        }
    }

    let mut managed_entries = BTreeMap::new();
    for (id, projected) in projected_by_id {
        let projected_hash =
            sha256(&serde_json::to_vec(&projected).map_err(|error| error.to_string())?);
        let current = after_root.get(&id).cloned();
        let current_hash = current
            .as_ref()
            .map(|value| serde_json::to_vec(value).map(|bytes| sha256(&bytes)))
            .transpose()
            .map_err(|error| error.to_string())?;
        let owner_hash = previous_entries.get(&id);
        let other_owner_hash = ownership
            .owners
            .values()
            .filter_map(|entries| entries.get(&id))
            .next();
        match (current, current_hash.as_ref(), owner_hash, other_owner_hash) {
            (Some(_), Some(current_hash), Some(owned_hash), other)
                if current_hash == owned_hash
                    && other.is_none_or(|other_hash| {
                        other_hash.as_str() == current_hash.as_str()
                            && projected_hash.as_str() == current_hash.as_str()
                    }) =>
            {
                after_root.insert(id.clone(), projected);
                managed_entries.insert(id, projected_hash);
            }
            (Some(_), Some(current_hash), None, Some(other_hash)) if current_hash == other_hash => {
                if current_hash == &projected_hash {
                    managed_entries.insert(id, projected_hash);
                } else {
                    unsupported.push(format!("mcp {id}: already managed by another Agent"));
                }
            }
            (Some(_), _, _, _) => {
                unsupported.push(format!(
                    "mcp {id}: an unmanaged entry with this name is preserved"
                ));
            }
            (None, _, _, Some(_)) => {
                unsupported.push(format!(
                    "mcp {id}: another Agent owns this name but its entry is missing"
                ));
            }
            (None, _, _, _) => {
                after_root.insert(id.clone(), projected);
                managed_entries.insert(id, projected_hash);
            }
        }
    }
    if !managed_entries.is_empty() {
        ownership.owners.insert(owner.to_owned(), managed_entries);
    }
    let root_before = json_object_path_mut(&mut before, root_key)?.clone();
    let next_target_bytes = if root_before == after_root {
        old_bytes.clone()
    } else {
        let mut next = before;
        *json_object_path_mut(&mut next, root_key)? = after_root;
        encode_config(&old_bytes, &original, &next, is_jsonc)?
    };
    let next_sidecar_bytes = serde_json::to_vec_pretty(&ownership)
        .map_err(|error| format!("Cannot encode Magpie Agent MCP ownership: {error}"))?;
    if next_sidecar_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent MCP ownership sidecar exceeds 1 MiB".into());
    }
    let mut changes = Vec::new();
    if next_target_bytes != old_bytes {
        changes.push(AgentFileChange {
            target_path: target,
            old_bytes,
            next_bytes: next_target_bytes,
            existed: target_existed,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    if next_sidecar_bytes != sidecar_old_bytes && (!ownership.owners.is_empty() || sidecar_existed)
    {
        changes.push(AgentFileChange {
            target_path: sidecar,
            old_bytes: sidecar_old_bytes,
            next_bytes: next_sidecar_bytes,
            existed: sidecar_existed,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        });
    }
    Ok((changes, unsupported))
}

fn publish_file_changes(
    changes: &[AgentFileChange],
    mut write: impl FnMut(&AgentFileChange) -> Result<(), String>,
) -> Result<Vec<MagpieAgentFileReceipt>, String> {
    let home = crate::config::get_home_dir();
    for change in changes {
        if change.next_bytes.len() as u64 > change.max_bytes {
            return Err(format!(
                "Magpie Agent target exceeds its {}-byte size limit: {}",
                change.max_bytes,
                change.target_path.display()
            ));
        }
        let checked = resolve_home_path(&change.target_path, &home)?;
        if checked != change.target_path {
            return Err("Magpie Agent target path changed during apply; preview it again".into());
        }
        let current = read_regular_file_bounded(
            &change.target_path,
            change.max_bytes,
            "Magpie Agent target",
        )?;
        if current.is_some() != change.existed || current.unwrap_or_default() != change.old_bytes {
            return Err(format!(
                "Magpie Agent target changed during apply; preview it again: {}",
                change.target_path.display()
            ));
        }
    }
    let mut receipts = Vec::with_capacity(changes.len());
    for change in changes {
        let backup_path = if change.existed {
            match write_backup(&change.target_path, &change.old_bytes) {
                Ok(path) => Some(path),
                Err(error) => {
                    cleanup_receipt_backups(&receipts);
                    return Err(error);
                }
            }
        } else {
            None
        };
        receipts.push(MagpieAgentFileReceipt {
            target_path: change.target_path.to_string_lossy().into_owned(),
            backup_path,
            applied_sha256: sha256(&change.next_bytes),
            created_target: !change.existed && change.next_exists,
            applied_exists: change.next_exists,
            max_bytes: change.max_bytes,
        });
    }
    for (index, change) in changes.iter().enumerate() {
        if let Err(error) = write(change) {
            let rollback_errors = restore_files(&receipts[..index], &changes[..index]);
            if rollback_errors.is_empty() {
                cleanup_receipt_backups(&receipts);
                return Err(error);
            }
            return Err(format!(
                "Magpie Agent apply failed ({error}); prior targets could not all be restored and recovery backups were retained: {}",
                rollback_errors.join("; ")
            ));
        }
    }
    Ok(receipts)
}

/// Recompute a preview, reject stale plans, and atomically replace each owned
/// target after backing up all original bytes.
pub fn apply(
    input: &MagpieAgentConnectInput,
    expected_plan_token: &str,
) -> Result<MagpieAgentApplyReceipt, String> {
    if expected_plan_token.trim().is_empty() {
        return Err("Preview the Magpie Agent configuration before applying it".into());
    }
    validate_connect_input(input)?;
    let plan = build_plan(input)?;
    if plan.preview.plan_token != expected_plan_token {
        return Err("Magpie Agent config or plugin changed after preview; preview it again".into());
    }
    let mut after_bytes = plan.next_bytes.clone();
    if !after_bytes.ends_with(b"\n") {
        after_bytes.push(b'\n');
    }
    if after_bytes.len() > MAX_CONFIG_BYTES {
        return Err("Magpie Agent config would exceed 1 MiB".into());
    }
    let checked_target = resolve_home_path(
        Path::new(&plan.preview.config_path),
        &crate::config::get_home_dir(),
    )?;
    if checked_target != plan.target_path {
        return Err("Magpie Agent config path changed during apply; preview it again".into());
    }
    let mut changes = vec![AgentFileChange {
        target_path: plan.target_path.clone(),
        old_bytes: plan.old_bytes.clone(),
        next_bytes: after_bytes,
        existed: plan.existed,
        next_exists: true,
        max_bytes: MAX_CONFIG_BYTES as u64,
    }];
    changes.extend(plan.additional_files.clone());
    let file_receipts = publish_file_changes(&changes, |change| {
        if change.next_exists {
            atomic_write(
                &change.target_path,
                &change.next_bytes,
                if change.existed {
                    Some(&change.target_path)
                } else {
                    None
                },
            )
        } else {
            fs::remove_file(&change.target_path)
                .map_err(|error| format!("Cannot remove Agent Library file: {error}"))
        }
    })?;
    let primary = file_receipts
        .first()
        .cloned()
        .ok_or_else(|| "Magpie Agent apply plan contains no files".to_owned())?;
    let receipt_id = uuid::Uuid::new_v4().to_string();
    let receipt = MagpieAgentApplyReceipt {
        receipt_id: receipt_id.clone(),
        target_path: primary.target_path.clone(),
        backup_path: primary.backup_path.clone(),
        applied_sha256: primary.applied_sha256.clone(),
        created_target: primary.created_target,
        library_skill_ids: plan.library_skill_ids.clone(),
        files: file_receipts.clone(),
    };
    let receipts =
        ROLLBACK_RECEIPTS.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let mut records = match receipts.lock() {
        Ok(records) => records,
        Err(_) => {
            let rollback_errors = restore_files(&file_receipts, &changes);
            if rollback_errors.is_empty() {
                cleanup_receipt_backups(&file_receipts);
                return Err("Magpie Agent rollback receipt store is unavailable".into());
            }
            return Err(format!(
                "Magpie Agent rollback receipt store is unavailable; target rollback failed and recovery backups were retained: {}",
                rollback_errors.join("; ")
            ));
        }
    };
    records.insert(
        receipt_id,
        RollbackRecord {
            target_path: receipt.target_path.clone(),
            backup_path: receipt.backup_path.clone(),
            applied_sha256: receipt.applied_sha256.clone(),
            created_target: receipt.created_target,
            library_skill_ids: receipt.library_skill_ids.clone(),
            files: receipt.files.clone(),
        },
    );
    while records.len() > 128 {
        if let Some(first) = records.keys().next().cloned() {
            records.remove(&first);
        }
    }
    Ok(receipt)
}

/// Restore only when the target still has the exact bytes written by Apply.
pub fn rollback(receipt: &MagpieAgentApplyReceipt) -> Result<(), String> {
    let receipts =
        ROLLBACK_RECEIPTS.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));
    let record = receipts
        .lock()
        .map_err(|_| "Magpie Agent rollback receipt store is unavailable".to_owned())?
        .get(&receipt.receipt_id)
        .cloned()
        .ok_or_else(|| "Rollback receipt is unknown or no longer available".to_owned())?;
    if receipt.target_path != record.target_path
        || receipt.backup_path != record.backup_path
        || receipt.applied_sha256 != record.applied_sha256
        || receipt.created_target != record.created_target
        || receipt.library_skill_ids != record.library_skill_ids
        || receipt.files != record.files
    {
        return Err("Rollback receipt does not match the recorded Apply operation".into());
    }
    let home = crate::config::get_home_dir();
    let file_receipts = if record.files.is_empty() {
        vec![MagpieAgentFileReceipt {
            target_path: record.target_path.clone(),
            backup_path: record.backup_path.clone(),
            applied_sha256: record.applied_sha256.clone(),
            created_target: record.created_target,
            applied_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        }]
    } else {
        record.files.clone()
    };
    let mut targets = Vec::with_capacity(file_receipts.len());
    let mut current_states = Vec::with_capacity(file_receipts.len());
    for file_receipt in &file_receipts {
        let target = resolve_home_path(Path::new(&file_receipt.target_path), &home)?;
        let current = read_regular_file_bounded(
            &target,
            file_receipt.max_bytes,
            "Applied Magpie Agent target",
        )?;
        if current.is_some() != file_receipt.applied_exists
            || current
                .as_ref()
                .is_some_and(|bytes| sha256(bytes) != file_receipt.applied_sha256)
        {
            return Err(format!(
                "Magpie Agent target changed after Apply; refusing to overwrite it: {}",
                target.display()
            ));
        }
        validate_file_backup(file_receipt, &target, &home)?;
        targets.push(target);
        current_states.push(current);
    }
    let mut restored = Vec::<usize>::new();
    for index in (0..file_receipts.len()).rev() {
        if let Err(error) = restore_file(&file_receipts[index], &targets[index], &home) {
            let mut rollback_errors = Vec::new();
            for restored_index in restored.into_iter().rev() {
                let target = &targets[restored_index];
                match current_states[restored_index].as_ref() {
                    Some(current) => {
                        if let Err(rollback) = atomic_write(
                            target,
                            current,
                            if file_receipts[restored_index].created_target {
                                None
                            } else {
                                Some(target)
                            },
                        ) {
                            rollback_errors.push(format!("{}: {rollback}", target.display()));
                        }
                    }
                    None => {
                        if let Err(rollback) = fs::remove_file(target) {
                            if rollback.kind() != std::io::ErrorKind::NotFound {
                                rollback_errors.push(format!("{}: {rollback}", target.display()));
                            }
                        }
                    }
                }
            }
            if rollback_errors.is_empty() {
                return Err(error);
            }
            return Err(format!(
                "Magpie Agent rollback failed ({error}); restored targets were re-applied with errors: {}",
                rollback_errors.join("; ")
            ));
        }
        restored.push(index);
    }
    if let Ok(mut records) = receipts.lock() {
        records.remove(&receipt.receipt_id);
    }
    Ok(())
}

fn cleanup_receipt_backups(receipts: &[MagpieAgentFileReceipt]) {
    for receipt in receipts {
        if let Some(path) = &receipt.backup_path {
            // Remove the generated directory entry itself, never a symlink's target.
            let _ = fs::remove_file(PathBuf::from(path));
        }
    }
}

fn validate_file_backup(
    receipt: &MagpieAgentFileReceipt,
    target: &Path,
    home: &Path,
) -> Result<Option<PathBuf>, String> {
    if receipt.created_target {
        if receipt.backup_path.is_some() {
            return Err("Invalid rollback receipt for a newly created target".into());
        }
        return Ok(None);
    }
    let backup_text = receipt
        .backup_path
        .as_deref()
        .ok_or_else(|| "Rollback backup is missing".to_owned())?;
    let backup = resolve_home_path(Path::new(backup_text), home)?;
    let target_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "Magpie Agent target has no file name".to_owned())?;
    if backup.parent() != target.parent()
        || !backup
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&format!("{target_name}.before-ccswitch-")))
    {
        return Err("Rollback backup does not belong to this Agent target".into());
    }
    let metadata = fs::symlink_metadata(&backup)
        .map_err(|error| format!("Cannot inspect rollback backup: {error}"))?;
    if receipt.max_bytes > MAX_AGENT_BACKUP_BYTES
        || !metadata.file_type().is_file()
        || metadata.len() > receipt.max_bytes
    {
        return Err(
            "Rollback backup is not a regular file or exceeds its validated size limit".into(),
        );
    }
    Ok(Some(backup))
}

fn restore_file(
    receipt: &MagpieAgentFileReceipt,
    target: &Path,
    home: &Path,
) -> Result<(), String> {
    let backup = validate_file_backup(receipt, target, home)?;
    if receipt.created_target {
        return fs::remove_file(target)
            .map_err(|error| format!("Cannot remove applied Agent target: {error}"));
    }
    let backup = backup.ok_or_else(|| "Rollback backup is missing".to_owned())?;
    let original =
        read_regular_file_bounded(&backup, receipt.max_bytes, "Magpie Agent rollback backup")?
            .ok_or_else(|| "Magpie Agent rollback backup is missing".to_owned())?;
    atomic_write(target, &original, Some(target))
}

fn restore_files(receipts: &[MagpieAgentFileReceipt], changes: &[AgentFileChange]) -> Vec<String> {
    let home = crate::config::get_home_dir();
    let mut failures = Vec::new();
    for index in (0..receipts.len().min(changes.len())).rev() {
        if let Err(error) = restore_file(&receipts[index], &changes[index].target_path, &home) {
            failures.push(format!("{}: {error}", changes[index].target_path.display()));
        }
    }
    failures
}

fn default_plugins_root() -> Result<PathBuf, String> {
    let home = crate::config::get_home_dir();
    let config_root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    Ok(config_root
        .join("magpie")
        .join("plugins")
        .join("node_modules"))
}

fn read_agent_package(root: &Path, package_dir: &Path) -> Result<DiscoveredAgent, String> {
    let package_root = package_dir
        .canonicalize()
        .map_err(|error| format!("Cannot resolve package path: {error}"))?;
    if !package_root.starts_with(root) {
        return Err("Magpie package path escapes the plugin directory".into());
    }
    let package_file = package_root.join("package.json");
    let bytes = fs::read(&package_file).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_PACKAGE_JSON_BYTES {
        return Err("Magpie package.json exceeds 256 KiB".into());
    }
    let package: PackageJson = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Invalid Magpie package.json: {error}"))?;
    let agent_rel = package
        .magpie
        .and_then(|magpie| magpie.agent)
        .ok_or_else(|| "Package does not declare magpie.agent".to_owned())?;
    let agent_rel = agent_rel.trim();
    if agent_rel.is_empty() {
        return Err("Package has an empty magpie.agent path".into());
    }
    let relative = Path::new(agent_rel.trim_start_matches("./"));
    if relative.components().any(|component| {
        matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err("Magpie Agent descriptor path must stay inside its package".into());
    }
    let descriptor_path = package_root.join(relative);
    let canonical_descriptor = descriptor_path
        .canonicalize()
        .map_err(|error| format!("Cannot open Magpie Agent descriptor: {error}"))?;
    if !canonical_descriptor.starts_with(&package_root)
        || !canonical_descriptor.is_file()
        || !canonical_descriptor
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("js") || extension.eq_ignore_ascii_case("mjs")
            })
    {
        return Err(
            "Magpie Agent descriptor must be a .agent.js or .agent.mjs file inside its package"
                .into(),
        );
    }
    if !canonical_descriptor
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let name = name.to_ascii_lowercase();
            name.ends_with(".agent.js") || name.ends_with(".agent.mjs")
        })
    {
        return Err("Magpie Agent descriptor filename must end in .agent.js or .agent.mjs".into());
    }
    let source_bytes = fs::read(&canonical_descriptor).map_err(|error| error.to_string())?;
    if source_bytes.len() > MAX_AGENT_SOURCE_BYTES {
        return Err("Magpie Agent descriptor exceeds 512 KiB".into());
    }
    let source = String::from_utf8(source_bytes)
        .map_err(|_| "Magpie Agent descriptor is not UTF-8".to_owned())?;
    let exports = invoke_agent(&source, "describe", &Value::Null)?;
    let descriptor: MagpieAgentDescriptor = serde_json::from_value(
        exports
            .get("agent")
            .cloned()
            .ok_or_else(|| "Magpie Agent descriptor does not export `agent`".to_owned())?,
    )
    .map_err(|error| format!("Invalid Magpie Agent descriptor: {error}"))?;
    validate_descriptor(&descriptor)?;
    if exports.get("hasConnect").and_then(Value::as_bool) != Some(true) {
        return Err("Magpie Agent descriptor does not export connect()".into());
    }
    let package_name = if package.name.trim().is_empty() {
        package_root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("magpie-agent")
            .to_owned()
    } else {
        package.name
    };
    let owner = format!("{}#{}", package_name, descriptor.id);
    let (library_skill_ids, library_selection_error) =
        match read_library_skill_ids(descriptor.library.as_ref(), &owner) {
            Ok(ids) => (ids, None),
            Err(error) => (Vec::new(), Some(error)),
        };
    let (startup_model, startup_selection_error) = match descriptor.startup.as_ref() {
        Some(startup) => {
            let result = resolve_home_path_without_symlinks(
                Path::new(&startup.config),
                &crate::config::get_home_dir(),
            )
            .and_then(|path| read_wired_startup_model(&path, startup, &descriptor.prefix));
            match result {
                Ok(value) => (value, None),
                Err(error) => (String::new(), Some(error)),
            }
        }
        None => (String::new(), None),
    };
    Ok(DiscoveredAgent {
        info: MagpieAgentPackageInfo {
            package_name,
            package_version: package.version,
            agent: descriptor,
            package_root: package_root.to_string_lossy().into_owned(),
            descriptor_path: canonical_descriptor.to_string_lossy().into_owned(),
            source_kind: "magpieInstalled".to_owned(),
            provider_plugin_id: None,
            library_skill_ids,
            library_selection_error,
            startup_model,
            startup_selection_error,
        },
        source_sha256: sha256(source.as_bytes()),
        source,
    })
}

fn validate_descriptor(agent: &MagpieAgentDescriptor) -> Result<(), String> {
    if agent.id.trim().is_empty()
        || agent.id.len() > 96
        || agent.id.chars().any(char::is_control)
        || agent.name.trim().is_empty()
        || agent.name.len() > 160
        || agent.name.chars().any(char::is_control)
        || agent.config.trim().is_empty()
    {
        return Err("Magpie Agent id, name and config path must be valid".into());
    }
    let config_format = supported_agent_file_format(Path::new(&agent.config), &agent.format)
        .ok_or_else(|| {
            "Agent config needs a supported JSON, JSONC, YAML, TOML or env format".to_owned()
        })?;
    if !agent.merge.is_empty() && !matches!(config_format, "json" | "jsonc") {
        return Err(
            "Magpie Agent merge paths are supported only for JSON and JSONC configs".into(),
        );
    }
    if agent.merge.len() > 32 || agent.merge.iter().any(|path| !valid_dotted_path(path)) {
        return Err("Magpie Agent merge paths are invalid".into());
    }
    if agent.aliases.len() > 64 {
        return Err("Magpie Agent aliases exceed their supported limit".into());
    }
    let mut aliases = BTreeSet::new();
    for alias in &agent.aliases {
        let normalized = alias.trim().to_ascii_lowercase();
        if alias.trim() != alias
            || normalized.is_empty()
            || normalized.len() > 128
            || alias.chars().any(char::is_control)
            || normalized == agent.id.to_ascii_lowercase()
            || !aliases.insert(normalized)
        {
            return Err("Magpie Agent aliases are invalid or duplicated".into());
        }
    }
    validate_agent_library_descriptor(agent.library.as_ref())?;
    validate_startup_descriptor(agent)?;
    validate_launch_descriptor(agent)?;
    Ok(())
}

fn validate_agent_library_descriptor(
    library: Option<&MagpieAgentLibraryDescriptor>,
) -> Result<(), String> {
    let Some(library) = library else {
        return Ok(());
    };
    if library.instructions.len() > 4096
        || library.mcp.len() > 4096
        || library.mcp_format.len() > 32
        || library.skills.len() > 4096
        || [
            library.instructions.as_str(),
            library.mcp.as_str(),
            library.skills.as_str(),
        ]
        .iter()
        .any(|path| path.chars().any(char::is_control))
    {
        return Err("Magpie Agent Library destinations exceed their supported limits".into());
    }
    if library.mcp.trim().is_empty() != library.mcp_format.trim().is_empty() {
        return Err("Magpie Agent Library MCP path and format must be declared together".into());
    }
    if !library.mcp_format.trim().is_empty()
        && ![
            "alma",
            "antigravity",
            "claude",
            "cline",
            "codex",
            "commandcode",
            "copilot",
            "crush",
            "cursor",
            "devin",
            "gemini",
            "goose",
            "grok",
            "hermes",
            "kimi",
            "omp",
            "opencode",
            "zed",
        ]
        .contains(&library.mcp_format.trim().to_ascii_lowercase().as_str())
    {
        return Err("Magpie Agent Library MCP format is unsupported".into());
    }
    let home = crate::config::get_home_dir();
    for path in [&library.instructions, &library.mcp, &library.skills] {
        if let Some(path) = nonempty(path) {
            resolve_home_path(Path::new(path), &home)?;
        }
    }
    Ok(())
}

fn validate_startup_descriptor(agent: &MagpieAgentDescriptor) -> Result<(), String> {
    let Some(startup) = agent.startup.as_ref() else {
        return Ok(());
    };
    if !agent.model.trim().is_empty() {
        return Err("Magpie Agent cannot declare both agent.model and agent.startup".into());
    }
    if startup.config.trim().is_empty()
        || startup.config.len() > 4096
        || startup.config.chars().any(char::is_control)
        || startup.model.trim().is_empty()
        || !valid_dotted_path(&startup.model)
        || startup.format.len() > 32
        || startup.format.chars().any(char::is_control)
        || startup.keys.len() > 128
    {
        return Err("Magpie Agent startup metadata is invalid".into());
    }
    let target = resolve_home_path_without_symlinks(
        Path::new(&startup.config),
        &crate::config::get_home_dir(),
    )?;
    if paths_overlap(
        &target,
        &resolve_home_path_without_symlinks(
            Path::new(&agent.config),
            &crate::config::get_home_dir(),
        )?,
    ) {
        return Err("Magpie Agent startup and connection config cannot share a file".into());
    }
    let format = supported_agent_file_format(&target, &startup.format)
        .ok_or_else(|| "Magpie Agent startup format is unsupported".to_owned())?;
    if startup.keys.keys().any(|key| {
        if format == "env" {
            !startup_env_key(key) || key == &startup.model
        } else {
            !valid_dotted_path(key) || key == &startup.model
        }
    }) {
        return Err("Magpie Agent startup key paths are invalid or duplicated".into());
    }
    if format == "env" && !startup_env_key(&startup.model) {
        return Err("Magpie Agent startup environment model key is invalid".into());
    }
    if serde_json::to_vec(&startup.keys)
        .map_err(|error| format!("Cannot validate Magpie Agent startup keys: {error}"))?
        .len()
        > 64 * 1024
    {
        return Err("Magpie Agent startup keys exceed 64 KiB".into());
    }
    Ok(())
}

fn validate_launch_descriptor(agent: &MagpieAgentDescriptor) -> Result<(), String> {
    let Some(launch) = &agent.launch else {
        return Ok(());
    };
    if agent.bin.trim().is_empty()
        || agent.bin.len() > 512
        || agent.bin.chars().any(char::is_control)
        || launch.env.len() > 64
        || launch.args.len() > 64
        || launch.plain.len() > 64
        || launch.model.len() > 128
        || launch.model.chars().any(char::is_control)
    {
        return Err("Magpie Agent launch metadata exceeds its supported limits".into());
    }
    if !launch.model.is_empty()
        && (!launch.model.starts_with('-')
            || launch.model.len() < 2
            || launch
                .model
                .chars()
                .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))))
    {
        return Err("Magpie Agent launch model flag is invalid".into());
    }
    for (name, value) in &launch.env {
        if name.is_empty()
            || name.len() > 128
            || !name.bytes().enumerate().all(|(index, byte)| {
                byte == b'_'
                    || byte.is_ascii_alphanumeric() && (index > 0 || !byte.is_ascii_digit())
            })
            || value.len() > 4096
            || value.chars().any(char::is_control)
        {
            return Err("Magpie Agent launch environment metadata is invalid".into());
        }
    }
    for (flag, value) in &launch.args {
        if flag.len() > 128
            || !flag.starts_with('-')
            || flag.chars().any(char::is_control)
            || flag.chars().any(|character| {
                !(character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
            })
            || value.len() > 4096
            || value.chars().any(char::is_control)
        {
            return Err("Magpie Agent launch arguments are invalid".into());
        }
    }
    for value in &launch.plain {
        if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
            return Err("Magpie Agent plain launch arguments are invalid".into());
        }
    }
    Ok(())
}

fn find_agent(input: &MagpieAgentConnectInput) -> Result<DiscoveredAgent, String> {
    if !input.package_root.trim().is_empty() {
        if input.provider_plugin_id.trim().is_empty() {
            return Err("A managed package path must include its Provider plugin id".into());
        }
        let package_dir = PathBuf::from(input.package_root.trim())
            .canonicalize()
            .map_err(|error| format!("Cannot resolve selected Magpie Agent package: {error}"))?;
        let root = package_dir
            .parent()
            .ok_or_else(|| "Selected Magpie Agent package has no parent directory".to_owned())?;
        let found = read_agent_package(root, &package_dir)?;
        if !agent_identifier_matches(&found.info.agent, &input.agent_id)
            || found.info.package_name != input.package_name
        {
            return Err("Selected Magpie Agent descriptor changed after discovery".into());
        }
        return Ok(found);
    }
    if !input.provider_plugin_id.trim().is_empty() {
        return Err("Selected Provider plugin package path is missing; discover it again".into());
    }
    let root = nonempty(&input.plugins_root)
        .map(PathBuf::from)
        .unwrap_or(default_plugins_root()?);
    let root = if root.is_absolute() {
        root
    } else {
        crate::config::get_home_dir().join(root)
    };
    let root = root
        .canonicalize()
        .map_err(|error| format!("Cannot find installed Magpie plugins: {error}"))?;
    let mut matches = Vec::new();
    let mut visited = 0usize;
    let entries = fs::read_dir(&root).map_err(|error| error.to_string())?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('@') {
            if !entry.path().is_dir() {
                continue;
            }
            for scoped in fs::read_dir(entry.path()).map_err(|error| error.to_string())? {
                let scoped = scoped.map_err(|error| error.to_string())?;
                if scoped.path().is_dir() {
                    visited += 1;
                    if visited > MAX_DISCOVERED_PACKAGES {
                        return Err("Magpie plugin directory contains too many packages".into());
                    }
                    if let Ok(found) = read_agent_package(&root, &scoped.path()) {
                        if agent_identifier_matches(&found.info.agent, &input.agent_id)
                            && found.info.package_name == input.package_name
                        {
                            matches.push(found);
                        }
                    }
                }
            }
        } else if entry.path().is_dir() {
            visited += 1;
            if visited > MAX_DISCOVERED_PACKAGES {
                return Err("Magpie plugin directory contains too many packages".into());
            }
            if let Ok(found) = read_agent_package(&root, &entry.path()) {
                if agent_identifier_matches(&found.info.agent, &input.agent_id)
                    && found.info.package_name == input.package_name
                {
                    matches.push(found);
                }
            }
        }
    }
    match matches.len() {
        0 => Err("Selected Magpie Agent package is no longer installed".into()),
        1 => Ok(matches.remove(0)),
        _ => Err("More than one installed package declares this Agent; remove the duplicate package first".into()),
    }
}

fn agent_identifier_matches(agent: &MagpieAgentDescriptor, requested: &str) -> bool {
    let requested = requested.trim();
    !requested.is_empty()
        && (agent.id.eq_ignore_ascii_case(requested)
            || agent
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(requested)))
}

fn invoke_optional_own(source: &str, input: &Value) -> Result<Vec<Value>, String> {
    let output = run_agent_source(source, "own", input)?;
    if output.is_null() {
        return Ok(Vec::new());
    }
    output
        .as_array()
        .cloned()
        .ok_or_else(|| "Magpie Agent own() must return an array".to_owned())
}

fn validate_own_models(models: &[Value]) -> Result<(), String> {
    if models.len() > 512 {
        return Err("Magpie Agent own() returned more than 512 models".into());
    }
    for model in models {
        let Some(object) = model.as_object() else {
            return Err("Magpie Agent own() entries must be objects".into());
        };
        for key in ["value", "model", "direct"] {
            if object
                .get(key)
                .is_some_and(|value| value.as_str().is_none_or(|text| text.len() > 256))
            {
                return Err(
                    "Magpie Agent own() model fields must be strings of at most 256 bytes".into(),
                );
            }
        }
    }
    Ok(())
}

fn invoke_agent(source: &str, action: &str, input: &Value) -> Result<Value, String> {
    run_agent_source(source, action, input)
}

fn run_agent_source(source: &str, action: &str, input: &Value) -> Result<Value, String> {
    let source = normalize_agent_module(source)?;
    let deadline = std::time::Instant::now() + JS_LIMIT;
    let runtime =
        Runtime::new().map_err(|error| format!("Cannot create Magpie Agent sandbox: {error}"))?;
    runtime.set_memory_limit(16 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    runtime.set_interrupt_handler(Some(Box::new(move || std::time::Instant::now() > deadline)));
    let context = Context::full(&runtime)
        .map_err(|error| format!("Cannot create Magpie Agent sandbox: {error}"))?;
    let input_json = serde_json::to_string(input).map_err(|error| error.to_string())?;
    context.with(|ctx| {
        ctx.eval::<(), _>(source.as_str())
            .map_err(|error| format!("Magpie Agent descriptor failed in sandbox: {error}"))?;
        let globals = ctx.globals();
        let descriptor: rquickjs::Value = globals
            .get("__cc_agent")
            .map_err(|_| "Magpie Agent descriptor does not export agent".to_owned())?;
        let descriptor_json = ctx
            .json_stringify(descriptor)
            .map_err(|error| format!("Cannot read Magpie Agent descriptor: {error}"))?
            .ok_or_else(|| "Magpie Agent descriptor is not JSON data".to_owned())?
            .get::<String>()
            .map_err(|error| format!("Cannot read Magpie Agent descriptor: {error}"))?;
        let descriptor: Value = serde_json::from_str(&descriptor_json)
            .map_err(|error| format!("Invalid Magpie Agent descriptor JSON: {error}"))?;
        let has_connect = globals.get::<_, Function>("__cc_connect").is_ok();
        let has_own = globals.get::<_, Function>("__cc_own").is_ok();
        if action == "describe" {
            return Ok(serde_json::json!({
                "agent": descriptor,
                "hasConnect": has_connect,
                "hasOwn": has_own,
            }));
        }
        let function_name = match action {
            "connect" => "__cc_connect",
            "own" => "__cc_own",
            _ => return Err("Unsupported Magpie Agent operation".into()),
        };
        let function: Function = match globals.get(function_name) {
            Ok(function) => function,
            Err(_) if action == "own" => return Ok(Value::Null),
            Err(_) => return Err("Magpie Agent descriptor does not export connect()".into()),
        };
        let input: rquickjs::Value = ctx
            .json_parse(input_json.as_str())
            .map_err(|error| format!("Cannot prepare Magpie Agent input: {error}"))?;
        let output: JsValue = function
            .call((input,))
            .map_err(|error| format!("Magpie Agent {function_name}() failed: {error}"))?;
        let output: JsValue = if let Some(promise) = output.as_promise() {
            promise.finish::<JsValue>().map_err(|error| {
                if error.is_exception() {
                    let rejection: JsValue = ctx.catch();
                    let detail = rejection
                        .as_object()
                        .and_then(|object| object.get::<_, String>("message").ok())
                        .or_else(|| {
                            rejection
                                .as_string()
                                .and_then(|value| value.to_string().ok())
                        })
                        .unwrap_or_else(|| "Promise rejected".to_owned());
                    format!("Magpie Agent {function_name}() promise rejected: {detail}")
                } else if matches!(error, rquickjs::Error::WouldBlock) {
                    format!("Magpie Agent {function_name}() promise did not settle in the sandbox")
                } else {
                    format!("Magpie Agent {function_name}() promise failed: {error}")
                }
            })?
        } else {
            output
        };
        let output_json = ctx
            .json_stringify(output)
            .map_err(|error| format!("Cannot read Magpie Agent {function_name}() result: {error}"))?
            .ok_or_else(|| format!("Magpie Agent {function_name}() returned a non-JSON value"))?
            .get::<String>()
            .map_err(|error| format!("Cannot read Magpie Agent result: {error}"))?;
        serde_json::from_str(&output_json)
            .map_err(|error| format!("Invalid Magpie Agent result JSON: {error}"))
    })
}

fn normalize_agent_module(source: &str) -> Result<String, String> {
    let mut transformed = source.to_owned();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ") || trimmed.starts_with("import{") {
            return Err(
                "Magpie Agent descriptors with JavaScript imports are not supported yet".into(),
            );
        }
    }
    transformed = transformed
        .replace("export const agent", "const agent")
        .replace("export let agent", "let agent")
        .replace("export var agent", "var agent")
        .replace("export const connect", "const connect")
        .replace("export let connect", "let connect")
        .replace("export var connect", "var connect")
        .replace("export const own", "const own")
        .replace("export let own", "let own")
        .replace("export var own", "var own")
        .replace("export async function connect", "async function connect")
        .replace("export async function own", "async function own")
        .replace("export function connect", "function connect")
        .replace("export function own", "function own");
    if transformed.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("export ")
    }) {
        return Err("Magpie Agent descriptor uses an unsupported JavaScript export form".into());
    }
    transformed.push_str(
        "\nglobalThis.__cc_agent = agent;\nglobalThis.__cc_connect = typeof connect === 'function' ? connect : undefined;\nglobalThis.__cc_own = typeof own === 'function' ? own : undefined;\n",
    );
    Ok(transformed)
}

fn connect_json(
    input: &MagpieAgentConnectInput,
    descriptor: &MagpieAgentDescriptor,
    config_path: &Path,
    base: Option<(&Path, &Value)>,
) -> Value {
    let url = input.gateway.url.trim_end_matches('/');
    let v1 = if input.gateway.v1.trim().is_empty() {
        format!("{url}/v1")
    } else {
        input.gateway.v1.trim_end_matches('/').to_owned()
    };
    let models: Vec<Value> = input.models.iter().map(model_json).collect();
    let decision_models: Vec<Value> = input.decision_models.iter().map(model_json).collect();
    let mut input_json = serde_json::json!({
        "gateway": {"url": url, "v1": v1, "key": input.gateway.key},
        "models": models,
        "decisionModels": decision_models,
        "agent": {
            "id": descriptor.id,
            "config": config_path.to_string_lossy(),
        },
    });
    if let Some((base_path, base_config)) = base {
        input_json["base"] = base_config.clone();
        input_json["agent"]["base"] = Value::String(base_path.to_string_lossy().into_owned());
    }
    if (!descriptor.model.trim().is_empty() || descriptor.startup.is_some())
        && !input.model.trim().is_empty()
    {
        let selected = input
            .models
            .iter()
            .find(|model| model.id == input.model.trim())
            .map(model_json)
            .unwrap_or_else(|| {
                serde_json::json!({
                    "id": input.model,
                    "name": input.model,
                    "context": 0,
                    "output": 0,
                    "images": false,
                    "efforts": [],
                })
            });
        input_json["model"] = selected;
    }
    input_json
}

fn model_json(model: &MagpieModelInput) -> Value {
    let mut entry = model.properties.clone();
    entry.insert("id".into(), Value::String(model.id.clone()));
    entry.insert(
        "name".into(),
        Value::String(if model.name.trim().is_empty() {
            model.id.clone()
        } else {
            model.name.clone()
        }),
    );
    entry.entry("context").or_insert_with(|| Value::from(0));
    entry.entry("output").or_insert_with(|| Value::from(0));
    entry.entry("images").or_insert(Value::Bool(false));
    entry
        .entry("efforts")
        .or_insert_with(|| Value::Array(Vec::new()));
    Value::Object(entry)
}

fn validate_connect_input(input: &MagpieAgentConnectInput) -> Result<(), String> {
    if input.agent_id.trim().is_empty()
        || input.agent_id.len() > 96
        || input.package_name.trim().is_empty()
        || input.package_name.len() > 255
        || input.plugins_root.len() > 4096
        || input.package_root.len() > 4096
        || input.provider_plugin_id.len() > 128
        || input.gateway.key.len() > 4096
        || input.model.len() > 256
        || input.models.len() > 512
        || input.decision_models.len() > 512
        || input.library_mcp_servers.len() > 512
        || input.library_skill_ids.len() > MAX_LIBRARY_SKILLS
        || input.library_skills.len() > MAX_LIBRARY_SKILLS
    {
        return Err("Magpie Agent connection input exceeds its supported limits".into());
    }
    for model in input.models.iter().chain(&input.decision_models) {
        if model.id.trim().is_empty()
            || model.id.len() > 256
            || model.id.chars().any(char::is_control)
            || model.name.len() > 256
            || model.name.chars().any(char::is_control)
        {
            return Err("Magpie Agent model entries must have a valid id and name".into());
        }
    }
    let mut library_skill_ids = BTreeSet::new();
    for id in &input.library_skill_ids {
        if id.trim().is_empty()
            || id.len() > 256
            || id.chars().any(char::is_control)
            || !library_skill_ids.insert(id.as_str())
        {
            return Err("Magpie Agent Library Skill IDs are invalid".into());
        }
    }
    let mut library_mcp_ids = BTreeSet::new();
    let mut library_mcp_bytes = 0usize;
    for server in &input.library_mcp_servers {
        let bytes = serde_json::to_vec(&server.server)
            .map_err(|error| format!("Could not inspect managed MCP source: {error}"))?
            .len();
        library_mcp_bytes = library_mcp_bytes.saturating_add(bytes);
        if server.id.trim().is_empty()
            || server.id.len() > 256
            || server.id.chars().any(char::is_control)
            || !server.server.is_object()
            || bytes > MAX_CONFIG_BYTES
            || library_mcp_bytes > 4 * 1024 * 1024
            || !library_mcp_ids.insert(server.id.as_str())
            || server.enabled_apps.len() > 32
            || server.enabled_apps.iter().any(|app| {
                <crate::app_config::AppType as std::str::FromStr>::from_str(app).is_err()
            })
        {
            return Err("Magpie Agent Library MCP source entries are invalid".into());
        }
    }
    validate_gateway_url(&input.gateway.url)?;
    if !input.gateway.v1.trim().is_empty() {
        validate_gateway_url(&input.gateway.v1)?;
    }
    Ok(())
}

fn validate_gateway_url(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw.trim())
        .map_err(|_| "Gateway address must be a valid HTTP or HTTPS URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "Gateway address must be HTTP(S) without embedded credentials, query or fragment"
                .into(),
        );
    }
    Ok(())
}

fn load_target(
    descriptor: &MagpieAgentDescriptor,
) -> Result<(PathBuf, Vec<u8>, Value, bool), String> {
    load_json_path(&descriptor.config, &descriptor.format)
}

fn load_json_path(
    path: &str,
    declared_format: &str,
) -> Result<(PathBuf, Vec<u8>, Value, bool), String> {
    let home = crate::config::get_home_dir();
    let target = resolve_home_path(Path::new(path), &home)?;
    let existed = target.exists();
    let raw = if existed {
        let bytes =
            fs::read(&target).map_err(|error| format!("Cannot read Agent config: {error}"))?;
        if bytes.len() > MAX_CONFIG_BYTES {
            return Err("Agent config exceeds 1 MiB".into());
        }
        bytes
    } else {
        Vec::new()
    };
    let format = supported_agent_file_format(Path::new(path), declared_format)
        .ok_or_else(|| "Agent config format is unsupported".to_owned())?;
    let config = if raw.is_empty() {
        Value::Object(Map::new())
    } else {
        parse_agent_config_bytes(&raw, format)?
    };
    if !config.is_object() {
        return Err("Agent config must contain an object or key/value mapping".into());
    }
    Ok((target, raw, config, existed))
}

fn is_jsonc_path(path: &str, declared_format: &str) -> bool {
    declared_format.eq_ignore_ascii_case("jsonc")
        || Path::new(path)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonc"))
}

fn config_format(target: &Path, declared_format: &str) -> &'static str {
    supported_agent_file_format(target, declared_format).unwrap_or("unknown")
}

fn parse_agent_config_bytes(bytes: &[u8], format: &str) -> Result<Value, String> {
    match format {
        "json" => serde_json::from_slice(bytes)
            .map_err(|error| format!("Agent config is not valid JSON: {error}")),
        "jsonc" => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| "Agent JSONC config is not UTF-8".to_owned())?;
            json5::from_str(text).map_err(|error| format!("Agent JSONC config is invalid: {error}"))
        }
        "yaml" => {
            let yaml = serde_yaml::from_slice::<serde_yaml::Value>(bytes)
                .map_err(|error| format!("Agent YAML config is invalid: {error}"))?;
            serde_json::to_value(yaml).map_err(|error| {
                format!("Agent YAML config cannot be represented as JSON: {error}")
            })
        }
        "toml" => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| "Agent TOML config is not UTF-8".to_owned())?;
            let value = toml::from_str::<toml::Value>(text)
                .map_err(|error| format!("Agent TOML config is invalid: {error}"))?;
            toml_value_to_json(&value)
        }
        "env" => parse_agent_env_config(bytes),
        _ => Err(format!("Agent config format {format} is unsupported")),
    }
}

fn toml_value_to_json(value: &toml::Value) -> Result<Value, String> {
    match value {
        toml::Value::String(value) => Ok(Value::String(value.clone())),
        toml::Value::Integer(value) => Ok(Value::from(*value)),
        toml::Value::Float(value) => serde_json::Number::from_f64(*value)
            .map(Value::Number)
            .ok_or_else(|| "Agent TOML contains a non-finite float".to_owned()),
        toml::Value::Boolean(value) => Ok(Value::Bool(*value)),
        toml::Value::Datetime(value) => Ok(Value::String(value.to_string())),
        toml::Value::Array(values) => values
            .iter()
            .map(toml_value_to_json)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        toml::Value::Table(values) => values
            .iter()
            .map(|(key, value)| toml_value_to_json(value).map(|value| (key.clone(), value)))
            .collect::<Result<Map<_, _>, _>>()
            .map(Value::Object),
    }
}

fn parse_agent_env_config(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "Agent environment config is not UTF-8".to_owned())?;
    let mut values = Map::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        let trimmed = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((key, raw)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !startup_env_key(key) {
            continue;
        }
        let raw = raw.trim();
        let value = if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
            raw[1..raw.len() - 1].to_owned()
        } else if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
            serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw[1..raw.len() - 1].to_owned())
        } else {
            raw.split_once('#')
                .map(|(value, _)| value.trim_end())
                .unwrap_or(raw)
                .to_owned()
        };
        values.insert(key.to_owned(), Value::String(value));
    }
    Ok(Value::Object(values))
}

fn parse_config_bytes(bytes: &[u8], jsonc: bool) -> Result<Value, String> {
    if jsonc {
        let text =
            std::str::from_utf8(bytes).map_err(|_| "Agent JSONC config is not UTF-8".to_owned())?;
        json5::from_str(text).map_err(|error| format!("Agent JSONC config is invalid: {error}"))
    } else {
        serde_json::from_slice(bytes)
            .map_err(|error| format!("Agent config is not valid JSON: {error}"))
    }
}

fn encode_config(
    old_bytes: &[u8],
    before: &Value,
    after: &Value,
    jsonc: bool,
) -> Result<Vec<u8>, String> {
    if !jsonc {
        return serde_json::to_vec_pretty(after)
            .map_err(|error| format!("Cannot encode Magpie Agent config: {error}"));
    }
    if old_bytes.is_empty() {
        return serde_json::to_vec_pretty(after)
            .map_err(|error| format!("Cannot encode Magpie Agent JSONC config: {error}"));
    }
    let source =
        std::str::from_utf8(old_bytes).map_err(|_| "Agent JSONC config is not UTF-8".to_owned())?;
    let patched = patch_jsonc_object(source, before, after)?;
    Ok(patched.into_bytes())
}

fn json_value_to_toml_item(value: &Value) -> Result<toml_edit::Item, String> {
    match value {
        Value::Object(values) => {
            let mut table = toml_edit::Table::new();
            for (key, value) in values {
                table.insert(key, json_value_to_toml_item(value)?);
            }
            Ok(toml_edit::Item::Table(table))
        }
        _ => Ok(toml_edit::Item::Value(json_value_to_toml_value(value)?)),
    }
}

fn sync_toml_table(
    table: &mut dyn toml_edit::TableLike,
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Result<(), String> {
    let keys = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for key in keys {
        let old = before.get(&key);
        let new = after.get(&key);
        match (old, new) {
            (Some(_), None) => {
                table.remove(&key);
            }
            (_, Some(new)) if old == Some(new) => {}
            (Some(Value::Object(old_object)), Some(Value::Object(new_object))) => {
                if table
                    .get(&key)
                    .and_then(toml_edit::Item::as_table_like)
                    .is_some()
                {
                    let nested = table
                        .get_mut(&key)
                        .and_then(toml_edit::Item::as_table_like_mut)
                        .ok_or_else(|| format!("Agent TOML key {key} is not a table"))?;
                    sync_toml_table(nested, old_object, new_object)?;
                } else {
                    let mut replacement =
                        json_value_to_toml_item(&Value::Object(new_object.clone()))?;
                    if let Some(old_table) = table.get(&key).and_then(toml_edit::Item::as_table) {
                        if let toml_edit::Item::Table(new_table) = &mut replacement {
                            *new_table.decor_mut() = old_table.decor().clone();
                        }
                    }
                    table.insert(&key, replacement);
                }
            }
            (_, Some(new)) => {
                let mut replacement = json_value_to_toml_item(new)?;
                if let (Some(old_value), Some(new_value)) = (
                    table.get(&key).and_then(toml_edit::Item::as_value),
                    replacement.as_value_mut(),
                ) {
                    *new_value.decor_mut() = old_value.decor().clone();
                }
                table.insert(&key, replacement);
            }
            (None, None) => {}
        }
    }
    Ok(())
}

fn env_line_key(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let line = line.strip_prefix("export ").unwrap_or(line);
    let key = line.split_once('=')?.0.trim();
    startup_env_key(key).then_some(key)
}

fn remove_env_key(lines: &mut Vec<String>, key: &str) {
    lines.retain(|line| env_line_key(line) != Some(key));
}

fn encode_agent_config(
    path: &Path,
    format: &str,
    old_bytes: &[u8],
    before: &Value,
    after: &Value,
) -> Result<Vec<u8>, String> {
    if matches!(format, "json" | "jsonc") {
        return encode_config(old_bytes, before, after, format == "jsonc");
    }
    let before_object = before
        .as_object()
        .ok_or_else(|| "Agent config must contain an object".to_owned())?;
    let after_object = after
        .as_object()
        .ok_or_else(|| "Magpie Agent config must remain an object".to_owned())?;
    match format {
        "toml" => {
            let mut document = if old_bytes.is_empty() {
                toml_edit::DocumentMut::new()
            } else {
                std::str::from_utf8(old_bytes)
                    .map_err(|_| "Agent TOML config is not UTF-8".to_owned())?
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|error| format!("Agent TOML config is invalid: {error}"))?
            };
            sync_toml_table(document.as_table_mut(), before_object, after_object)?;
            Ok(document.to_string().into_bytes())
        }
        "yaml" => {
            let mut result = std::str::from_utf8(old_bytes)
                .map_err(|_| "Agent YAML config is not UTF-8".to_owned())?
                .to_owned();
            let keys = before_object
                .keys()
                .chain(after_object.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for key in keys {
                if before_object.get(&key) == after_object.get(&key) {
                    continue;
                }
                if let Some(value) = after_object.get(&key) {
                    let section = serde_yaml::to_value(value)
                        .map_err(|error| format!("Cannot encode Agent YAML value: {error}"))?;
                    result = crate::hermes_config::replace_yaml_section(&result, &key, &section)
                        .map_err(|error| error.to_string())?;
                } else {
                    result = crate::hermes_config::remove_yaml_section(&result, &key);
                }
            }
            Ok(result.into_bytes())
        }
        "env" => {
            let mut lines = std::str::from_utf8(old_bytes)
                .map_err(|_| "Agent environment config is not UTF-8".to_owned())?
                .lines()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let keys = before_object
                .keys()
                .chain(after_object.keys())
                .cloned()
                .collect::<BTreeSet<_>>();
            for key in keys {
                if !startup_env_key(&key) {
                    return Err(format!("Agent environment config key {key} is invalid"));
                }
                if before_object.get(&key) == after_object.get(&key) {
                    continue;
                }
                match after_object.get(&key) {
                    Some(value) => {
                        set_env_dotted(&mut lines, &key, value)?;
                    }
                    None => remove_env_key(&mut lines, &key),
                }
            }
            let mut result = lines.join("\n");
            if !result.is_empty() && !result.ends_with('\n') {
                result.push('\n');
            }
            Ok(result.into_bytes())
        }
        _ => Err(format!(
            "Cannot encode Agent config {} with format {format}",
            path.display()
        )),
    }
}

#[derive(Debug, Clone)]
struct JsoncMember {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
    comma_start: Option<usize>,
    comma_end: Option<usize>,
}

#[derive(Debug, Clone)]
struct JsoncEdit {
    start: usize,
    end: usize,
    replacement: String,
}

/// Patch changed JSONC members in place so comments and the surrounding
/// user's formatting survive an Agent Apply. Only values which actually
/// changed are replaced. Nested objects are patched recursively.
fn patch_jsonc_object(source: &str, before: &Value, after: &Value) -> Result<String, String> {
    let before = before
        .as_object()
        .ok_or_else(|| "Agent JSONC config must contain an object".to_owned())?;
    let after = after
        .as_object()
        .ok_or_else(|| "Magpie Agent config must remain an object".to_owned())?;
    let (open, members) = jsonc_object_members(source)?;
    let mut edits = Vec::<JsoncEdit>::new();
    let keys = before
        .keys()
        .chain(after.keys())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    for key in &keys {
        let old = before.get(key);
        let new = after.get(key);
        let member = members.iter().find(|member| member.key == key.as_str());
        match (old, new, member) {
            (Some(_), None, Some(member)) => {
                if let Some(comma_end) = member.comma_end {
                    edits.push(JsoncEdit {
                        start: member.key_start,
                        end: comma_end,
                        replacement: String::new(),
                    });
                } else if let Some(previous) = members
                    .iter()
                    .position(|candidate| candidate.key == member.key)
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| members[index].comma_start)
                {
                    edits.push(JsoncEdit {
                        start: previous,
                        end: member.value_end,
                        replacement: String::new(),
                    });
                } else {
                    edits.push(JsoncEdit {
                        start: member.key_start,
                        end: member.value_end,
                        replacement: String::new(),
                    });
                }
            }
            (_, Some(new), Some(member)) if old != Some(new) => {
                let replacement =
                    if let (Some(old_object), Some(new_object)) = (old, new.as_object()) {
                        if let Some(old_object) = old_object.as_object() {
                            patch_jsonc_object(
                                &source[member.value_start..member.value_end],
                                &Value::Object(old_object.clone()),
                                &Value::Object(new_object.clone()),
                            )?
                        } else {
                            json5_value(new)?
                        }
                    } else {
                        json5_value(new)?
                    };
                edits.push(JsoncEdit {
                    start: member.value_start,
                    end: member.value_end,
                    replacement,
                });
            }
            (None, Some(new), None) => {
                let serialized = json5_value(new)?;
                let serialized_key = json5_value(&Value::String(key.clone()))?;
                if let Some(last) = members.last() {
                    let (start, replacement) = if let Some(comma_end) = last.comma_end {
                        (comma_end, format!(" {serialized_key}: {serialized},"))
                    } else {
                        (last.value_end, format!(", {serialized_key}: {serialized}"))
                    };
                    edits.push(JsoncEdit {
                        start,
                        end: start,
                        replacement,
                    });
                } else {
                    edits.push(JsoncEdit {
                        start: open + 1,
                        end: open + 1,
                        replacement: format!(" {serialized_key}: {serialized} "),
                    });
                }
            }
            (None, Some(_), Some(_)) => {
                return Err("Agent JSONC parser and semantic object do not match".into());
            }
            _ => {}
        }
    }
    // Apply from right to left so each edit's offsets remain valid.
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.start));
    let mut output = source.to_owned();
    for edit in edits {
        if edit.start > edit.end || edit.end > output.len() {
            return Err("Agent JSONC edit range is invalid".into());
        }
        output.replace_range(edit.start..edit.end, &edit.replacement);
    }
    // Reparse the patched document before it can be previewed or applied.
    let parsed: Value = json5::from_str(&output)
        .map_err(|error| format!("Patched Agent JSONC config is invalid: {error}"))?;
    if !parsed.is_object() {
        return Err("Patched Agent JSONC config must remain an object".into());
    }
    Ok(output)
}

fn json5_value(value: &Value) -> Result<String, String> {
    serde_json::to_string(value)
        .map_err(|error| format!("Cannot encode Agent JSONC value: {error}"))
}

fn jsonc_object_members(source: &str) -> Result<(usize, Vec<JsoncMember>), String> {
    let bytes = source.as_bytes();
    let mut cursor = 0;
    skip_jsonc_trivia(bytes, &mut cursor)?;
    let open = cursor;
    if bytes.get(cursor) != Some(&b'{') {
        return Err("Agent JSONC config must start with an object".into());
    }
    cursor += 1;
    let mut members = Vec::new();
    loop {
        skip_jsonc_trivia(bytes, &mut cursor)?;
        if bytes.get(cursor) == Some(&b'}') {
            cursor += 1;
            skip_jsonc_trivia(bytes, &mut cursor)?;
            if cursor != bytes.len() {
                return Err("Agent JSONC config has trailing content".into());
            }
            return Ok((open, members));
        }
        let key_start = cursor;
        let key = match bytes.get(cursor) {
            Some(b'"' | b'\'') => {
                let end = scan_jsonc_string(bytes, cursor)?;
                let raw = &source[cursor..end];
                cursor = end;
                json5::from_str::<String>(raw)
                    .map_err(|error| format!("Agent JSONC key is invalid: {error}"))?
            }
            Some(_) => {
                while let Some(byte) = bytes.get(cursor) {
                    if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | b'-') {
                        cursor += 1;
                    } else {
                        break;
                    }
                }
                if cursor == key_start {
                    return Err("Agent JSONC object contains an invalid key".into());
                }
                source[key_start..cursor].to_owned()
            }
            None => return Err("Agent JSONC object ended before its closing brace".into()),
        };
        skip_jsonc_trivia(bytes, &mut cursor)?;
        if bytes.get(cursor) != Some(&b':') {
            return Err("Agent JSONC object key is missing a colon".into());
        }
        cursor += 1;
        skip_jsonc_trivia(bytes, &mut cursor)?;
        let value_start = cursor;
        let value_end = scan_jsonc_value(bytes, cursor)?;
        cursor = value_end;
        skip_jsonc_trivia(bytes, &mut cursor)?;
        let (comma_start, comma_end) = if bytes.get(cursor) == Some(&b',') {
            let start = cursor;
            cursor += 1;
            (Some(start), Some(cursor))
        } else {
            (None, None)
        };
        members.push(JsoncMember {
            key,
            key_start,
            value_start,
            value_end,
            comma_start,
            comma_end,
        });
        if comma_end.is_some() {
            continue;
        }
        skip_jsonc_trivia(bytes, &mut cursor)?;
        if bytes.get(cursor) != Some(&b'}') {
            return Err("Agent JSONC object entries must be comma-separated".into());
        }
        cursor += 1;
        skip_jsonc_trivia(bytes, &mut cursor)?;
        if cursor != bytes.len() {
            return Err("Agent JSONC config has trailing content".into());
        }
        return Ok((open, members));
    }
}

fn skip_jsonc_trivia(bytes: &[u8], cursor: &mut usize) -> Result<(), String> {
    loop {
        while bytes.get(*cursor).is_some_and(u8::is_ascii_whitespace) {
            *cursor += 1;
        }
        if bytes.get(*cursor..*cursor + 2) == Some(b"//") {
            *cursor += 2;
            while bytes
                .get(*cursor)
                .is_some_and(|byte| *byte != b'\n' && *byte != b'\r')
            {
                *cursor += 1;
            }
            continue;
        }
        if bytes.get(*cursor..*cursor + 2) == Some(b"/*") {
            *cursor += 2;
            while *cursor + 1 < bytes.len() && bytes.get(*cursor..*cursor + 2) != Some(b"*/") {
                *cursor += 1;
            }
            if *cursor + 1 >= bytes.len() {
                return Err("Agent JSONC config contains an unterminated comment".into());
            }
            *cursor += 2;
            continue;
        }
        return Ok(());
    }
}

fn scan_jsonc_string(bytes: &[u8], start: usize) -> Result<usize, String> {
    let quote = *bytes
        .get(start)
        .ok_or_else(|| "Agent JSONC string is missing".to_owned())?;
    let mut cursor = start + 1;
    while let Some(byte) = bytes.get(cursor) {
        if *byte == b'\\' {
            cursor = cursor.saturating_add(2);
        } else if *byte == quote {
            return Ok(cursor + 1);
        } else {
            cursor += 1;
        }
    }
    Err("Agent JSONC config contains an unterminated string".into())
}

fn scan_jsonc_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    let first = *bytes
        .get(start)
        .ok_or_else(|| "Agent JSONC value is missing".to_owned())?;
    if first == b'"' || first == b'\'' {
        return scan_jsonc_string(bytes, start);
    }
    if first == b'{' || first == b'[' {
        let mut stack = vec![if first == b'{' { b'}' } else { b']' }];
        let mut cursor = start + 1;
        while cursor < bytes.len() {
            if bytes.get(cursor..cursor + 2) == Some(b"//")
                || bytes.get(cursor..cursor + 2) == Some(b"/*")
            {
                skip_jsonc_trivia(bytes, &mut cursor)?;
                continue;
            }
            match bytes[cursor] {
                b'"' | b'\'' => cursor = scan_jsonc_string(bytes, cursor)?,
                b'{' => {
                    stack.push(b'}');
                    cursor += 1;
                }
                b'[' => {
                    stack.push(b']');
                    cursor += 1;
                }
                b'}' | b']' => {
                    if stack.pop() != Some(bytes[cursor]) {
                        return Err("Agent JSONC config contains mismatched brackets".into());
                    }
                    cursor += 1;
                    if stack.is_empty() {
                        return Ok(cursor);
                    }
                }
                _ => cursor += 1,
            }
        }
        return Err("Agent JSONC config contains an unterminated object or array".into());
    }
    let mut cursor = start;
    while let Some(byte) = bytes.get(cursor) {
        if matches!(byte, b',' | b'}' | b']') || byte.is_ascii_whitespace() {
            break;
        }
        if bytes.get(cursor..cursor + 2) == Some(b"//")
            || bytes.get(cursor..cursor + 2) == Some(b"/*")
        {
            break;
        }
        cursor += 1;
    }
    if cursor == start {
        return Err("Agent JSONC config contains an invalid value".into());
    }
    Ok(cursor)
}

fn resolve_home_path(path: &Path, home: &Path) -> Result<PathBuf, String> {
    let canonical_home = home
        .canonicalize()
        .map_err(|error| format!("Cannot resolve the current user's home directory: {error}"))?;
    let raw = path.to_string_lossy();
    let expanded = if raw == "~" {
        canonical_home.clone()
    } else if let Some(rest) = raw.strip_prefix("~/") {
        canonical_home.join(rest)
    } else if let Some(rest) = raw.strip_prefix("$HOME/") {
        canonical_home.join(rest)
    } else if raw.contains('$') {
        return Err("Magpie Agent config paths may use only ~ or $HOME".into());
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        canonical_home.join(path)
    };
    let mut clean = PathBuf::new();
    for component in expanded.components() {
        match component {
            Component::ParentDir => {
                return Err("Magpie Agent config path cannot contain '..'".into())
            }
            Component::CurDir => {}
            other => clean.push(other.as_os_str()),
        }
    }
    if !clean.starts_with(&canonical_home) {
        return Err(
            "Magpie Agent config path must stay inside the current user's home directory".into(),
        );
    }
    if fs::symlink_metadata(&clean).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
        return Err("Magpie Agent config cannot be a symbolic link".into());
    }
    let mut ancestor = clean.as_path();
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| "Cannot resolve Magpie Agent config path".to_owned())?;
    }
    let canonical_ancestor = ancestor
        .canonicalize()
        .map_err(|error| format!("Cannot resolve Magpie Agent config directory: {error}"))?;
    if !canonical_ancestor.starts_with(&canonical_home) {
        return Err(
            "Magpie Agent config path resolves outside the current user's home directory".into(),
        );
    }
    Ok(clean)
}

fn resolve_home_path_without_symlinks(path: &Path, home: &Path) -> Result<PathBuf, String> {
    let clean = resolve_home_path(path, home)?;
    let canonical_home = home
        .canonicalize()
        .map_err(|error| format!("Cannot resolve the current user's home directory: {error}"))?;
    let relative = clean
        .strip_prefix(&canonical_home)
        .map_err(|_| "Magpie Agent path escaped the current user's home directory".to_owned())?;
    let mut cursor = canonical_home;
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err("Magpie Agent path contains an invalid component".into());
        };
        cursor.push(component);
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err("Magpie Agent Skills paths cannot traverse symbolic links".into());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
            Err(error) => return Err(format!("Cannot inspect Magpie Agent path: {error}")),
        }
    }
    Ok(clean)
}

fn set_dotted(root: &mut Value, path: &str, value: Value) -> Result<(), String> {
    if !valid_dotted_path(path) {
        return Err("Magpie Agent connect() returned an invalid config path".into());
    }
    let parts: Vec<&str> = path.split('.').collect();
    let mut cursor = root;
    for (index, part) in parts.iter().enumerate() {
        if index + 1 == parts.len() {
            if !cursor.is_object() {
                *cursor = Value::Object(Map::new());
            }
            cursor
                .as_object_mut()
                .expect("object created above")
                .insert((*part).to_owned(), value.clone());
        } else {
            if !cursor.is_object() {
                *cursor = Value::Object(Map::new());
            }
            cursor = cursor
                .as_object_mut()
                .expect("object created above")
                .entry(*part)
                .or_insert_with(|| Value::Object(Map::new()));
        }
    }
    Ok(())
}

/// Magpie's `merge` descriptor paths identify objects whose members are
/// plugin-owned. Preserve every other existing member under those objects.
fn apply_generated_config(
    target: &mut Value,
    generated: &Map<String, Value>,
    merge_paths: &[String],
) -> Result<(), String> {
    let original = target.clone();
    let mut generated_tree = Value::Object(Map::new());
    for (path, value) in generated {
        set_dotted(&mut generated_tree, path, value.clone())?;
    }
    for (path, value) in generated {
        set_dotted(target, path, value.clone())?;
    }
    for path in merge_paths {
        let Some(Value::Object(plugin_values)) = get_dotted(&generated_tree, path) else {
            continue;
        };
        let mut merged = get_dotted(&original, path)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for (key, value) in plugin_values {
            merged.insert(key.clone(), value.clone());
        }
        set_dotted(target, path, Value::Object(merged))?;
    }
    Ok(())
}

fn get_dotted<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = root;
    for part in path.split('.') {
        cursor = cursor.get(part)?;
    }
    Some(cursor)
}

fn valid_dotted_path(path: &str) -> bool {
    !path.trim().is_empty()
        && path.len() <= 256
        && path.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 96
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '$'))
        })
}

fn diff_values(before: &Value, after: &Value) -> Vec<MagpieAgentChange> {
    fn walk(
        path: &str,
        before: Option<&Value>,
        after: Option<&Value>,
        out: &mut Vec<MagpieAgentChange>,
    ) {
        if out.len() >= MAX_PREVIEW_CHANGES || before == after {
            return;
        }
        if let (Some(Value::Object(before)), Some(Value::Object(after))) = (before, after) {
            let keys: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
            for key in keys {
                let next = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                walk(&next, before.get(key), after.get(key), out);
            }
            return;
        }
        let redacted = path.split('.').any(|part| {
            [
                "key",
                "token",
                "secret",
                "password",
                "credential",
                "authorization",
                "cookie",
            ]
            .iter()
            .any(|needle| part.to_ascii_lowercase().contains(needle))
        });
        let display = |value: Option<&Value>| {
            if redacted && value.is_some() {
                Some("••••••".to_owned())
            } else {
                value
                    .map(|value| {
                        if value.is_string() {
                            value.as_str().unwrap_or_default().to_owned()
                        } else {
                            value.to_string()
                        }
                    })
                    .map(|text| {
                        if text.len() <= 1024 {
                            text
                        } else {
                            format!("{}…", text.chars().take(1024).collect::<String>())
                        }
                    })
            }
        };
        out.push(MagpieAgentChange {
            path: path.to_owned(),
            before: display(before),
            after: display(after),
            redacted,
        });
    }
    let mut changes = Vec::new();
    walk("", Some(before), Some(after), &mut changes);
    changes
}

fn write_backup(target: &Path, original: &[u8]) -> Result<String, String> {
    let parent = target
        .parent()
        .ok_or_else(|| "Agent config has no parent directory".to_owned())?;
    let name = target
        .file_name()
        .ok_or_else(|| "Agent config has no file name".to_owned())?
        .to_string_lossy();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup = parent.join(format!("{name}.before-ccswitch-{stamp}.bak"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options
        .open(&backup)
        .map_err(|error| format!("Cannot create config backup: {error}"))?;
    if let Err(error) = file.write_all(original).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&backup);
        return Err(format!("Cannot write config backup: {error}"));
    }
    Ok(backup.to_string_lossy().into_owned())
}

fn atomic_write(target: &Path, bytes: &[u8], existing: Option<&Path>) -> Result<(), String> {
    let result = if existing.is_some() {
        crate::config::atomic_write(target, bytes)
    } else {
        crate::config::atomic_write_private(target, bytes)
    };
    result.map_err(|error| format!("Cannot atomically replace Agent config: {error}"))
}

fn read_regular_file_bounded(
    path: &Path,
    max_bytes: u64,
    description: &str,
) -> Result<Option<Vec<u8>>, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot inspect {description}: {error}")),
    };
    if !metadata.file_type().is_file() || metadata.len() > max_bytes {
        return Err(format!(
            "{description} is not a regular file or exceeds its {max_bytes}-byte limit"
        ));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot open {description}: {error}")),
    };
    let opened = file
        .metadata()
        .map_err(|error| format!("Cannot inspect opened {description}: {error}"))?;
    if !opened.is_file() || opened.len() > max_bytes {
        return Err(format!(
            "Opened {description} is not a regular file or exceeds its {max_bytes}-byte limit"
        ));
    }
    use std::io::Read;
    let mut bytes = Vec::with_capacity(opened.len() as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Cannot read {description}: {error}"))?;
    if bytes.len() as u64 > max_bytes {
        return Err(format!(
            "{description} grew past its {max_bytes}-byte limit while being read"
        ));
    }
    Ok(Some(bytes))
}

fn read_config_bytes(path: &Path) -> Result<Vec<u8>, String> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(format!("Cannot read Agent config: {error}")),
    }
}

fn nonempty(value: &str) -> Option<&str> {
    let value = value.trim();
    (!value.is_empty()).then_some(value)
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod jsonc_tests {
    use super::*;

    #[test]
    fn jsonc_apply_preserves_comments_and_patches_nested_values() {
        let source = r#"{
  // Keep this provider note.
  "provider": {
    /* Preserve endpoint rationale. */
    "baseURL": "https://old.example.test",
    "keep": true
  },
  "other": 1,
}
"#;
        let before: Value = json5::from_str(source).unwrap();
        let after = serde_json::json!({
            "provider": {
                "baseURL": "https://new.example.test",
                "keep": true,
                "apiKey": "secret"
            },
            "other": 1,
            "newSetting": {"enabled": true}
        });

        let patched = patch_jsonc_object(source, &before, &after).unwrap();
        let reparsed: Value = json5::from_str(&patched).unwrap();
        assert_eq!(reparsed, after);
        assert!(patched.contains("// Keep this provider note."));
        assert!(patched.contains("/* Preserve endpoint rationale. */"));
    }

    #[test]
    fn agent_config_other_formats_round_trip_with_unrelated_content_preserved() {
        let cases = [
            (
                "toml",
                "# keep toml note\n[provider]\nmodel = \"old\" # model note\nkeep = true\nother = 1\n",
            ),
            (
                "yaml",
                "# keep yaml note\nprovider:\n  model: old\n  keep: true\nother:\n  value: 1\n",
            ),
            (
                "env",
                "# keep env note\nMODEL=old\nKEEP=true\nOTHER=1\n",
            ),
        ];
        for (format, original) in cases {
            let before = parse_agent_config_bytes(original.as_bytes(), format).unwrap();
            let mut after = before.clone();
            if format == "env" {
                after["MODEL"] = Value::String("new".into());
            } else {
                set_dotted(&mut after, "provider.model", Value::String("new".into())).unwrap();
                set_dotted(&mut after, "provider.other", Value::from(2)).unwrap();
            }
            let output = encode_agent_config(
                Path::new(match format {
                    "toml" => "agent.toml",
                    "yaml" => "agent.yaml",
                    _ => ".env",
                }),
                format,
                original.as_bytes(),
                &before,
                &after,
            )
            .unwrap();
            let output = std::str::from_utf8(&output).unwrap();
            match format {
                "toml" => {
                    let parsed = toml::from_str::<toml::Value>(output).unwrap();
                    assert_eq!(parsed["provider"]["model"].as_str(), Some("new"));
                    assert_eq!(parsed["provider"]["keep"].as_bool(), Some(true));
                    assert_eq!(parsed["provider"]["other"].as_integer(), Some(2));
                    assert!(!output.contains("# model note"));
                    assert!(output.contains("# keep toml note"));
                }
                "yaml" => {
                    let parsed = serde_yaml::from_str::<serde_yaml::Value>(output).unwrap();
                    assert_eq!(parsed["provider"]["model"].as_str(), Some("new"));
                    assert_eq!(parsed["provider"]["keep"].as_bool(), Some(true));
                    assert_eq!(parsed["other"]["value"].as_i64(), Some(1));
                }
                "env" => {
                    assert!(output.contains("MODEL=new"));
                    assert!(output.contains("KEEP=true"));
                    assert!(output.contains("OTHER=1"));
                    assert!(output.contains("# keep env note"));
                }
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn jsonc_patch_handles_empty_files_and_removes_agent_owned_keys() {
        let empty = encode_config(
            &[],
            &Value::Object(Map::new()),
            &serde_json::json!({"model":"vendor/model"}),
            true,
        )
        .unwrap();
        assert_eq!(
            json5::from_str::<Value>(std::str::from_utf8(&empty).unwrap()).unwrap()["model"],
            "vendor/model"
        );

        let source = "{\n  // keep comment\n  \"keep\": true,\n  \"remove\": 1,\n}\n";
        let before: Value = json5::from_str(source).unwrap();
        let after = serde_json::json!({"keep":true});
        let patched = patch_jsonc_object(source, &before, &after).unwrap();
        assert_eq!(json5::from_str::<Value>(&patched).unwrap(), after);
        assert!(patched.contains("// keep comment"));
    }

    #[test]
    fn jsonc_descriptor_format_is_accepted_and_reported() {
        let descriptor = MagpieAgentDescriptor {
            id: "fixture".into(),
            name: "Fixture".into(),
            config: "~/.config/fixture/settings.jsonc".into(),
            format: "jsonc".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: None,
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        assert!(validate_descriptor(&descriptor).is_ok());
        assert_eq!(config_format(Path::new("settings.jsonc"), ""), "jsonc");
        assert_eq!(config_format(Path::new("settings.jsonc"), "jsonc"), "jsonc");
    }
}

#[cfg(test)]
mod agent_launch_tests {
    use super::*;

    #[test]
    fn connect_input_keeps_decision_models_separate_and_preserves_properties() {
        let input = MagpieAgentConnectInput {
            agent_id: "fixture".into(),
            package_name: "fixture-agent".into(),
            plugins_root: String::new(),
            package_root: String::new(),
            provider_plugin_id: String::new(),
            gateway: MagpieGatewayInput {
                url: "http://127.0.0.1:3425".into(),
                v1: String::new(),
                key: "key".into(),
            },
            model: String::new(),
            models: vec![],
            decision_models: vec![MagpieModelInput {
                id: "classify".into(),
                name: "Classifier".into(),
                properties: Map::from_iter([("kind".into(), Value::String("classifier".into()))]),
            }],
            launch_plain: String::new(),
            library_mcp_servers: Vec::new(),
            library_skill_ids: Vec::new(),
            library_skills: Vec::new(),
        };
        let descriptor = MagpieAgentDescriptor {
            id: "fixture".into(),
            name: "Fixture".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: None,
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        let json = connect_json(&input, &descriptor, Path::new("/tmp/agent.json"), None);
        assert_eq!(json["models"], serde_json::json!([]));
        assert_eq!(json["decisionModels"][0]["id"], "classify");
        assert_eq!(json["decisionModels"][0]["kind"], "classifier");
        assert_eq!(json["decisionModels"][0]["context"], 0);
        assert_eq!(json["decisionModels"][0]["efforts"], serde_json::json!([]));
    }

    #[test]
    fn magpie_agent_launch_uses_descriptor_argv_and_only_runs_after_apply() {
        let package_root = tempfile::tempdir().unwrap();
        let package = package_root.path().join("fixture-agent");
        std::fs::create_dir(&package).unwrap();
        let home = crate::config::get_home_dir();
        let config_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-launch-")
            .tempdir_in(&home)
            .unwrap();
        let config_relative = config_dir.path().strip_prefix(&home).unwrap();
        let config = format!("~/{}", config_relative.join("agent.json").display());
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"fixture-agent","version":"1.0.0","magpie":{"agent":"./fixture.agent.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            package.join("fixture.agent.js"),
            format!(
                "export const agent = {{ id: 'fixture', name: 'Fixture Agent', aliases: ['gemini-agent'], config: {config:?}, format: 'json', model: 'model', prefix: 'magpie/', bin: 'fixture-agent', launch: {{ env: {{ API_KEY: '{{key}}', BASE_URL: '{{v1}}' }}, model: '--model', args: {{ '--settings': '{{config}}' }}, plain: ['remote-control'] }} }};\nexport function connect() {{ return {{}}; }}"
            ),
        )
        .unwrap();
        let mut input = MagpieAgentConnectInput {
            agent_id: "gemini-agent".into(),
            package_name: "fixture-agent".into(),
            plugins_root: package_root.path().to_string_lossy().into_owned(),
            package_root: String::new(),
            provider_plugin_id: String::new(),
            gateway: MagpieGatewayInput {
                url: "http://127.0.0.1:3425/".into(),
                v1: String::new(),
                key: "local-gateway-key".into(),
            },
            model: "openai/gpt-test".into(),
            models: vec![MagpieModelInput {
                id: "openai/gpt-test".into(),
                name: "Test model".into(),
                properties: Map::new(),
            }],
            decision_models: vec![],
            launch_plain: String::new(),
            library_mcp_servers: Vec::new(),
            library_skill_ids: Vec::new(),
            library_skills: Vec::new(),
        };

        assert!(launch_plan(&input).unwrap_err().contains("Apply"));
        let preview = preview(&input).unwrap();
        assert_eq!(preview.agent_id, "fixture");
        let receipt = apply(&input, &preview.plan_token).unwrap();
        let plan = launch_plan(&input).unwrap();
        assert_eq!(plan.program, "fixture-agent");
        assert_eq!(
            plan.args,
            vec![
                "--settings",
                std::fs::canonicalize(config_dir.path().join("agent.json"))
                    .unwrap()
                    .to_string_lossy()
                    .as_ref(),
                "--model",
                "magpie/openai/gpt-test",
            ]
        );
        assert_eq!(
            plan.env,
            vec![
                ("API_KEY".into(), "local-gateway-key".into()),
                ("BASE_URL".into(), "http://127.0.0.1:3425/v1".into()),
            ]
        );
        let applied_path = config_dir.path().join("agent.json");
        let applied_bytes = std::fs::read(&applied_path).unwrap();
        let mut without_final_newline = applied_bytes.clone();
        if without_final_newline.ends_with(b"\n") {
            without_final_newline.pop();
        }
        std::fs::write(&applied_path, without_final_newline).unwrap();
        assert!(launch_plan(&input).is_ok());
        std::fs::write(&applied_path, applied_bytes).unwrap();
        input.launch_plain = "remote-control".into();
        let native = launch_plan(&input).unwrap();
        assert_eq!(native.program, "fixture-agent");
        assert_eq!(native.args, vec!["remote-control"]);
        assert!(native.env.is_empty());
        input.launch_plain = "not-declared".into();
        assert!(launch_plan(&input)
            .unwrap_err()
            .contains("was not declared"));
        rollback(&receipt).unwrap();
    }

    #[test]
    fn launch_metadata_rejects_shell_operators_in_flag_names() {
        let descriptor = MagpieAgentDescriptor {
            id: "fixture".into(),
            name: "Fixture".into(),
            config: "~/.config/fixture/settings.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: "fixture".into(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: None,
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: Some(MagpieAgentLaunchDescriptor {
                env: BTreeMap::new(),
                model: "--model".into(),
                args: BTreeMap::from([("--settings; touch /tmp/bad".into(), "{config}".into())]),
                plain: Vec::new(),
            }),
            effort: false,
            wsl: false,
            startup: None,
        };
        assert!(validate_descriptor(&descriptor).is_err());
    }

    #[test]
    fn startup_model_file_and_agent_config_apply_and_rollback_in_one_transaction() {
        let package_parent = tempfile::tempdir().unwrap();
        let package = package_parent.path().join("startup-agent");
        std::fs::create_dir(&package).unwrap();
        let home = crate::config::get_home_dir();
        let config_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-startup-transaction-")
            .tempdir_in(&home)
            .unwrap();
        let relative = config_dir.path().strip_prefix(&home).unwrap();
        let agent_config = format!("~/{}", relative.join("models.json").display());
        let startup_config = format!("~/{}", relative.join("settings.yaml").display());
        let original_agent = br#"{"keep":true}"#.to_vec();
        let original_startup =
            b"defaultProvider: ollama\ndefaultModel: qwen3\ntheme: dark\n".to_vec();
        let agent_path = config_dir.path().join("models.json");
        let startup_path = config_dir.path().join("settings.yaml");
        std::fs::write(&agent_path, &original_agent).unwrap();
        std::fs::write(&startup_path, &original_startup).unwrap();
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"startup-agent","version":"1.0.0","magpie":{"agent":"./startup.agent.js"}}"#,
        )
        .unwrap();
        std::fs::write(
            package.join("startup.agent.js"),
            format!(
            "export const agent = {{ id: 'startup-agent', name: 'Startup Agent', config: {agent_config:?}, format: 'json', prefix: 'magpie/', startup: {{ config: {startup_config:?}, format: 'yaml', model: 'defaultModel', keys: {{ defaultProvider: 'magpie' }} }} }};\nexport function connect({{ model }}) {{ return {{ selectedModel: model.id }}; }}"
            ),
        )
        .unwrap();
        let input = MagpieAgentConnectInput {
            agent_id: "startup-agent".into(),
            package_name: "startup-agent".into(),
            plugins_root: package_parent.path().to_string_lossy().into_owned(),
            package_root: String::new(),
            provider_plugin_id: String::new(),
            gateway: MagpieGatewayInput {
                url: "http://127.0.0.1:3425".into(),
                v1: String::new(),
                key: "test-key".into(),
            },
            model: "deepseek/pro".into(),
            models: vec![MagpieModelInput {
                id: "deepseek/pro".into(),
                name: "DeepSeek Pro".into(),
                properties: Map::new(),
            }],
            decision_models: Vec::new(),
            launch_plain: String::new(),
            library_mcp_servers: Vec::new(),
            library_skill_ids: Vec::new(),
            library_skills: Vec::new(),
        };
        let preview = preview(&input).unwrap();
        assert!(preview
            .changes
            .iter()
            .any(|change| change.path.starts_with("startup.model")));
        let receipt = apply(&input, &preview.plan_token).unwrap();
        let updated_agent: Value =
            serde_json::from_slice(&std::fs::read(&agent_path).unwrap()).unwrap();
        let updated_startup: serde_yaml::Value =
            serde_yaml::from_slice(&std::fs::read(&startup_path).unwrap()).unwrap();
        assert_eq!(updated_agent["selectedModel"], "deepseek/pro");
        assert_eq!(
            updated_startup["defaultModel"].as_str(),
            Some("magpie/deepseek/pro")
        );
        assert_eq!(updated_startup["defaultProvider"].as_str(), Some("magpie"));
        assert_eq!(updated_startup["theme"].as_str(), Some("dark"));
        assert_eq!(receipt.files.len(), 2);

        rollback(&receipt).unwrap();
        assert_eq!(std::fs::read(&agent_path).unwrap(), original_agent);
        assert_eq!(std::fs::read(&startup_path).unwrap(), original_startup);
    }

    #[test]
    fn agent_aliases_resolve_case_insensitively_and_reject_duplicates() {
        let mut descriptor = MagpieAgentDescriptor {
            id: "gemini-cli".into(),
            name: "Gemini CLI".into(),
            config: "~/.config/gemini/settings.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: vec!["gemini".into()],
            library: None,
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        assert!(validate_descriptor(&descriptor).is_ok());
        assert!(agent_identifier_matches(&descriptor, "GEMINI"));
        assert!(agent_identifier_matches(&descriptor, "gemini-cli"));
        assert!(!agent_identifier_matches(&descriptor, "other"));

        descriptor.aliases.push("GEMINI".into());
        assert!(validate_descriptor(&descriptor).is_err());
    }
}

#[cfg(test)]
mod agent_library_projection_tests {
    use super::*;

    #[test]
    fn library_instructions_keep_user_content_and_remove_only_the_managed_block() {
        let original = "# User instructions\nKeep this line.\n";
        let change = project_library_instruction_change(
            PathBuf::from("/tmp/agent/AGENTS.md"),
            original.as_bytes().to_vec(),
            true,
            original,
            "Use the shared Library.",
        )
        .unwrap()
        .unwrap();
        let projected = std::str::from_utf8(&change.next_bytes).unwrap();
        assert!(projected.starts_with("<!-- cc-switch:shared-instructions:start -->\n"));
        assert!(projected.contains("# User instructions\nKeep this line.\n"));

        let removed = project_library_instruction_change(
            change.target_path.clone(),
            change.next_bytes.clone(),
            true,
            projected,
            "",
        )
        .unwrap()
        .unwrap();
        assert_eq!(removed.next_bytes, original.as_bytes());
    }

    #[test]
    fn library_instructions_fail_closed_on_malformed_managed_markers() {
        let source = "<!-- cc-switch:shared-instructions:start -->\npartial";
        assert!(project_library_instruction_change(
            PathBuf::from("/tmp/agent/AGENTS.md"),
            source.as_bytes().to_vec(),
            true,
            source,
            "shared",
        )
        .is_err());
    }

    #[test]
    fn library_instruction_fingerprint_invalidates_changed_source_or_target() {
        let base = AgentFileChange {
            target_path: PathBuf::from("/tmp/agent/AGENTS.md"),
            old_bytes: b"old target".to_vec(),
            next_bytes: b"managed block and user content".to_vec(),
            existed: true,
            next_exists: true,
            max_bytes: MAX_CONFIG_BYTES as u64,
        };
        let mut changed_source = base.clone();
        changed_source.next_bytes = b"new shared source in managed block".to_vec();
        let mut changed_target = base.clone();
        changed_target.old_bytes = b"external user edit".to_vec();
        assert_ne!(
            library_change_fingerprint(&base),
            library_change_fingerprint(&changed_source)
        );
        assert_ne!(
            library_change_fingerprint(&base),
            library_change_fingerprint(&changed_target)
        );
    }

    #[test]
    fn supported_skills_destination_is_not_reported_unsupported() {
        let library = MagpieAgentLibraryDescriptor {
            instructions: "~/AGENTS.md".into(),
            mcp: "~/.agent/mcp.json".into(),
            mcp_format: "codex".into(),
            skills: "~/.agent/skills".into(),
        };
        assert!(unsupported_library_destinations(Some(&library)).is_empty());
    }

    fn startup_descriptor(target: &Path, format: &str, model_path: &str) -> MagpieAgentDescriptor {
        let startup_key = if format == "env" {
            "DEFAULT_PROVIDER"
        } else {
            "defaultProvider"
        };
        MagpieAgentDescriptor {
            id: "fixture-agent".into(),
            name: "Fixture Agent".into(),
            config: "~/.config/fixture/models.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: "magpie/".into(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: None,
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: Some(MagpieAgentStartupDescriptor {
                config: target.to_string_lossy().into_owned(),
                format: format.into(),
                model: model_path.into(),
                keys: BTreeMap::from([(startup_key.into(), Value::String("magpie".into()))]),
            }),
        }
    }

    #[test]
    fn startup_model_projection_supports_jsonc_toml_yaml_and_env() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-startup-")
            .tempdir_in(&home)
            .unwrap();
        let fixtures = [
            (
                "settings.jsonc",
                "jsonc",
                "defaultModel",
                "{\n  // Preserve the user's startup comment.\n  \"defaultProvider\": \"ollama\",\n  \"defaultModel\": \"qwen3\",\n  \"theme\": \"dark\"\n}\n",
            ),
            (
                "settings.toml",
                "toml",
                "defaultModel",
                "defaultProvider = \"ollama\"\ndefaultModel = \"qwen3\"\ntheme = \"dark\"\n",
            ),
            (
                "settings.yaml",
                "yaml",
                "defaultModel",
                "defaultProvider: ollama\ndefaultModel: qwen3\ntheme: dark\n",
            ),
            (
                ".env",
                "env",
                "DEFAULT_MODEL",
                "# Keep this setting.\nDEFAULT_PROVIDER=ollama\nDEFAULT_MODEL=qwen3\nTHEME=dark\n",
            ),
        ];
        for (filename, format, model_path, original) in fixtures {
            let target = directory.path().join(filename);
            std::fs::write(&target, original).unwrap();
            let descriptor = startup_descriptor(&target, format, model_path);
            let (change, warnings) =
                build_library_startup_change(&descriptor, "deepseek/pro").unwrap();
            assert!(warnings.is_empty());
            let change = change.expect("startup model was changed");
            assert!(read_wired_startup_model(
                &target,
                descriptor.startup.as_ref().unwrap(),
                "magpie/"
            )
            .unwrap()
            .is_empty());
            let output = std::str::from_utf8(&change.next_bytes).unwrap();
            match format {
                "jsonc" => {
                    assert!(output.contains("// Preserve the user's startup comment."));
                    let parsed: Value = json5::from_str(output).unwrap();
                    assert_eq!(parsed["defaultModel"], "magpie/deepseek/pro");
                    assert_eq!(parsed["defaultProvider"], "magpie");
                    assert_eq!(parsed["theme"], "dark");
                }
                "toml" => {
                    let parsed = output.parse::<toml_edit::DocumentMut>().unwrap();
                    assert_eq!(parsed["defaultModel"].as_str(), Some("magpie/deepseek/pro"));
                    assert_eq!(parsed["defaultProvider"].as_str(), Some("magpie"));
                    assert_eq!(parsed["theme"].as_str(), Some("dark"));
                }
                "yaml" => {
                    let parsed = serde_yaml::from_str::<serde_yaml::Value>(output).unwrap();
                    assert_eq!(parsed["defaultModel"].as_str(), Some("magpie/deepseek/pro"));
                    assert_eq!(parsed["defaultProvider"].as_str(), Some("magpie"));
                    assert_eq!(parsed["theme"].as_str(), Some("dark"));
                }
                "env" => {
                    assert!(output.contains("DEFAULT_MODEL=magpie/deepseek/pro"));
                    assert!(output.contains("DEFAULT_PROVIDER=magpie"));
                    assert!(output.contains("THEME=dark"));
                    assert!(output.contains("# Keep this setting."));
                }
                _ => unreachable!(),
            }
            std::fs::write(&target, &change.next_bytes).unwrap();
            assert_eq!(
                read_wired_startup_model(&target, descriptor.startup.as_ref().unwrap(), "magpie/")
                    .unwrap(),
                "deepseek/pro"
            );
        }
    }

    fn apply_test_file_changes(changes: &[AgentFileChange]) -> Vec<MagpieAgentFileReceipt> {
        publish_file_changes(changes, |change| {
            if change.next_exists {
                atomic_write(
                    &change.target_path,
                    &change.next_bytes,
                    if change.existed {
                        Some(&change.target_path)
                    } else {
                        None
                    },
                )
            } else {
                std::fs::remove_file(&change.target_path)
                    .map_err(|error| format!("Cannot remove test file: {error}"))
            }
        })
        .unwrap()
    }

    fn skill_fixture() -> (String, PathBuf) {
        let ssot = crate::services::skill::SkillService::get_ssot_dir().unwrap();
        let directory = format!("magpie-agent-test-{}", uuid::Uuid::new_v4());
        let path = ssot.join(&directory);
        std::fs::create_dir_all(path.join("scripts")).unwrap();
        (directory, path)
    }

    fn skills_descriptor(target: &Path) -> MagpieAgentDescriptor {
        MagpieAgentDescriptor {
            id: "fixture-agent".into(),
            name: "Fixture Agent".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: Some(MagpieAgentLibraryDescriptor {
                instructions: String::new(),
                mcp: String::new(),
                mcp_format: String::new(),
                skills: target.to_string_lossy().into_owned(),
            }),
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        }
    }

    #[test]
    fn library_skills_copy_selected_tree_and_remove_only_owned_files() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let destination_parent = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-skills-")
            .tempdir_in(&home)
            .unwrap();
        let target = destination_parent.path().join("agent-skills");
        let (directory, source) = skill_fixture();
        std::fs::write(
            source.join("SKILL.md"),
            "# Read PDFs\nOriginal instructions.\n",
        )
        .unwrap();
        std::fs::write(source.join("scripts/read.py"), "print('read')\n").unwrap();
        let descriptor = skills_descriptor(&target);
        let owner = "fixture-package#fixture-agent";
        let selected = vec!["local:pdf".to_owned()];
        let input = vec![MagpieAgentLibrarySkillInput {
            id: selected[0].clone(),
            directory: directory.clone(),
        }];

        let first = build_library_skills_changes(&descriptor, &input, &selected, owner).unwrap();
        assert!(first.warnings.is_empty());
        assert_eq!(first.projected_skill_ids, selected);
        assert_eq!(first.changes.len(), 3);
        apply_test_file_changes(&first.changes);

        assert_eq!(
            std::fs::read_to_string(target.join(&directory).join("SKILL.md")).unwrap(),
            "# Read PDFs\nOriginal instructions.\n"
        );
        assert_eq!(
            std::fs::read_to_string(target.join(&directory).join("scripts/read.py")).unwrap(),
            "print('read')\n"
        );
        assert_eq!(
            read_library_skill_ids(descriptor.library.as_ref(), owner).unwrap(),
            selected
        );

        let removal = build_library_skills_changes(&descriptor, &[], &[], owner).unwrap();
        assert!(removal.warnings.is_empty());
        assert!(removal.projected_skill_ids.is_empty());
        assert_eq!(removal.changes.len(), 3);
        apply_test_file_changes(&removal.changes);
        assert!(!target.join(&directory).join("SKILL.md").exists());
        assert!(!target.join(&directory).join("scripts/read.py").exists());
        assert!(!library_skills_sidecar_path(&target).unwrap().exists());
        assert!(read_library_skill_ids(descriptor.library.as_ref(), owner)
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(source);
    }

    #[test]
    fn library_skills_preserve_manual_edits_and_unmanaged_files() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let destination_parent = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-skill-edit-")
            .tempdir_in(&home)
            .unwrap();
        let target = destination_parent.path().join("agent-skills");
        let (directory, source) = skill_fixture();
        std::fs::write(source.join("SKILL.md"), "# Read PDFs\nOriginal.\n").unwrap();
        std::fs::write(source.join("reference.md"), "Original reference.\n").unwrap();
        let descriptor = skills_descriptor(&target);
        let owner = "fixture-package#fixture-agent";
        let selected = vec!["local:pdf".to_owned()];
        let input = vec![MagpieAgentLibrarySkillInput {
            id: selected[0].clone(),
            directory: directory.clone(),
        }];
        let first = build_library_skills_changes(&descriptor, &input, &selected, owner).unwrap();
        assert!(first.warnings.is_empty());
        assert_eq!(first.projected_skill_ids, selected);
        apply_test_file_changes(&first.changes);

        let destination = target.join(&directory);
        std::fs::write(destination.join("SKILL.md"), "# My edited instructions\n").unwrap();
        std::fs::write(destination.join("my-notes.md"), "Keep this file.\n").unwrap();
        std::fs::write(source.join("SKILL.md"), "# Updated source\n").unwrap();
        std::fs::write(source.join("reference.md"), "Updated reference.\n").unwrap();
        std::fs::write(source.join("scripts/read.py"), "print('new')\n").unwrap();

        let update = build_library_skills_changes(&descriptor, &input, &selected, owner).unwrap();
        assert_eq!(update.projected_skill_ids, selected);
        assert!(update
            .warnings
            .iter()
            .any(|warning| warning.contains("manual edit")));
        apply_test_file_changes(&update.changes);
        assert_eq!(
            std::fs::read_to_string(destination.join("SKILL.md")).unwrap(),
            "# My edited instructions\n"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("reference.md")).unwrap(),
            "Updated reference.\n"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("scripts/read.py")).unwrap(),
            "print('new')\n"
        );
        assert_eq!(
            std::fs::read_to_string(destination.join("my-notes.md")).unwrap(),
            "Keep this file.\n"
        );

        let removal = build_library_skills_changes(&descriptor, &[], &[], owner).unwrap();
        assert!(removal.projected_skill_ids.is_empty());
        assert!(removal
            .warnings
            .iter()
            .any(|warning| warning.contains("manual edit")));
        apply_test_file_changes(&removal.changes);
        assert_eq!(
            std::fs::read_to_string(destination.join("SKILL.md")).unwrap(),
            "# My edited instructions\n"
        );
        assert!(destination.join("my-notes.md").exists());
        assert!(!destination.join("reference.md").exists());
        assert!(!destination.join("scripts/read.py").exists());
        let _ = std::fs::remove_dir_all(source);
    }

    #[test]
    fn library_skills_can_be_shared_by_agents_without_early_removal() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let destination_parent = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-skills-shared-")
            .tempdir_in(&home)
            .unwrap();
        let target = destination_parent.path().join("agent-skills");
        let (directory, source) = skill_fixture();
        std::fs::write(source.join("SKILL.md"), "# Shared skill\n").unwrap();
        let descriptor = skills_descriptor(&target);
        let selected = vec!["local:shared".to_owned()];
        let input = vec![MagpieAgentLibrarySkillInput {
            id: selected[0].clone(),
            directory: directory.clone(),
        }];

        let first =
            build_library_skills_changes(&descriptor, &input, &selected, "package-a#agent-a")
                .unwrap();
        assert!(first.warnings.is_empty());
        assert_eq!(first.projected_skill_ids, selected);
        apply_test_file_changes(&first.changes);

        let second =
            build_library_skills_changes(&descriptor, &input, &selected, "package-b#agent-b")
                .unwrap();
        assert!(second.warnings.is_empty());
        assert_eq!(second.projected_skill_ids, selected);
        assert_eq!(second.changes.len(), 1);
        assert!(second.changes[0].target_path == library_skills_sidecar_path(&target).unwrap());
        apply_test_file_changes(&second.changes);

        std::fs::write(source.join("guide.md"), "# Shared guide\n").unwrap();
        let second_update =
            build_library_skills_changes(&descriptor, &input, &selected, "package-b#agent-b")
                .unwrap();
        assert!(second_update.warnings.is_empty());
        assert_eq!(second_update.changes.len(), 2);
        apply_test_file_changes(&second_update.changes);
        let ownership: MagpieAgentLibrarySkillsOwnership = serde_json::from_slice(
            &std::fs::read(library_skills_sidecar_path(&target).unwrap()).unwrap(),
        )
        .unwrap();
        assert!(ownership.owners["package-a#agent-a"][&selected[0]]
            .files
            .contains_key("guide.md"));

        let remove_first =
            build_library_skills_changes(&descriptor, &[], &[], "package-a#agent-a").unwrap();
        assert!(remove_first.warnings.is_empty());
        assert!(remove_first.projected_skill_ids.is_empty());
        assert_eq!(remove_first.changes.len(), 1);
        apply_test_file_changes(&remove_first.changes);
        assert_eq!(
            std::fs::read_to_string(target.join(&directory).join("SKILL.md")).unwrap(),
            "# Shared skill\n"
        );
        assert_eq!(
            read_library_skill_ids(descriptor.library.as_ref(), "package-b#agent-b").unwrap(),
            selected
        );

        let remove_second =
            build_library_skills_changes(&descriptor, &[], &[], "package-b#agent-b").unwrap();
        assert!(remove_second.warnings.is_empty());
        assert!(remove_second.projected_skill_ids.is_empty());
        assert_eq!(remove_second.changes.len(), 3);
        apply_test_file_changes(&remove_second.changes);
        assert!(!target.join(&directory).join("SKILL.md").exists());
        assert!(!target.join(&directory).join("guide.md").exists());
        assert!(!library_skills_sidecar_path(&target).unwrap().exists());
        let _ = std::fs::remove_dir_all(source);
    }

    #[test]
    fn library_skills_refuse_to_take_over_an_unmanaged_destination() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let destination_parent = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-skills-unmanaged-")
            .tempdir_in(&home)
            .unwrap();
        let target = destination_parent.path().join("agent-skills");
        let (directory, source) = skill_fixture();
        std::fs::write(source.join("SKILL.md"), "# Managed source\n").unwrap();
        let user_dir = target.join(&directory);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("SKILL.md"), "# User-owned copy\n").unwrap();
        let descriptor = skills_descriptor(&target);
        let selected = vec!["local:conflict".to_owned()];
        let input = vec![MagpieAgentLibrarySkillInput {
            id: selected[0].clone(),
            directory: directory.clone(),
        }];

        let projection = build_library_skills_changes(
            &descriptor,
            &input,
            &selected,
            "fixture-package#fixture-agent",
        )
        .unwrap();
        assert!(projection.changes.is_empty());
        assert!(projection.projected_skill_ids.is_empty());
        assert!(projection
            .warnings
            .iter()
            .any(|warning| warning.contains("unmanaged destination")));
        assert_eq!(
            std::fs::read_to_string(user_dir.join("SKILL.md")).unwrap(),
            "# User-owned copy\n"
        );
        let _ = std::fs::remove_dir_all(source);
    }

    #[test]
    fn file_transaction_can_remove_and_restore_an_owned_skill_file() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-file-delete-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("owned.md");
        let original = b"owned content\n".to_vec();
        std::fs::write(&target, &original).unwrap();
        let changes = vec![AgentFileChange {
            target_path: target.clone(),
            old_bytes: original.clone(),
            next_bytes: Vec::new(),
            existed: true,
            next_exists: false,
            max_bytes: MAX_LIBRARY_SKILL_FILE_BYTES as u64,
        }];
        let receipts = apply_test_file_changes(&changes);
        assert!(!target.exists());
        restore_file(&receipts[0], &target, &home).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), original);
        cleanup_receipt_backups(&receipts);
    }

    #[test]
    fn library_mcp_projection_converts_common_json_formats_and_skips_sse_gaps() {
        let stdio = serde_json::json!({
            "type":"stdio",
            "command":"node",
            "args":["server.js"],
            "env":{"API_KEY":"${API_KEY}"}
        });
        let claude = library_mcp_object("claude", &stdio).unwrap().unwrap();
        assert_eq!(claude["type"], "stdio");
        assert_eq!(claude["command"], "node");
        assert_eq!(claude["args"], serde_json::json!(["server.js"]));
        assert_eq!(claude["env"]["API_KEY"], "${API_KEY}");

        let remote = serde_json::json!({
            "type":"http",
            "url":"https://mcp.example.test/mcp",
            "headers":{"Authorization":"Bearer ${TOKEN}"}
        });
        let opencode = library_mcp_object("opencode", &remote).unwrap().unwrap();
        assert_eq!(opencode["type"], "remote");
        assert_eq!(opencode["url"], "https://mcp.example.test/mcp");
        assert_eq!(opencode["headers"]["Authorization"], "Bearer ${TOKEN}");
        assert!(library_mcp_object(
            "opencode",
            &serde_json::json!({"type":"sse","url":"https://mcp.example.test/sse"})
        )
        .unwrap()
        .is_none());
        assert_eq!(
            unsupported_library_mcp_fields(&serde_json::json!({
                "type":"stdio",
                "command":"node",
                "args":[],
                "timeout":1000,
                "customOption":true
            })),
            vec!["per-server runtime options", "unknown server fields"]
        );
    }

    #[test]
    fn library_mcp_source_app_mapping_is_explicit_and_does_not_union_clients() {
        assert_eq!(
            library_mcp_source_app("claude"),
            Some(crate::app_config::AppType::Claude)
        );
        assert_eq!(
            library_mcp_source_app("opencode"),
            Some(crate::app_config::AppType::OpenCode)
        );
        assert_eq!(library_mcp_source_app("cursor"), None);
    }

    fn library_mcp_descriptor(target: &Path, format: &str) -> MagpieAgentDescriptor {
        MagpieAgentDescriptor {
            id: "fixture-agent".into(),
            name: "Fixture Agent".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: Some(MagpieAgentLibraryDescriptor {
                instructions: String::new(),
                mcp: target.to_string_lossy().into_owned(),
                mcp_format: format.into(),
                skills: String::new(),
            }),
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        }
    }

    #[test]
    fn library_mcp_codex_toml_projection_preserves_other_tables_and_removes_owned_entry() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-codex-toml-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("config.toml");
        let original = "# Keep the user note.\n[model]\ndefault = \"gpt-test\"\n\n[mcp_servers.manual]\ncommand = \"mine\"\n";
        std::fs::write(&target, original).unwrap();
        let descriptor = library_mcp_descriptor(&target, "codex");
        let owner = "fixture-package#fixture-agent";
        let server_input = MagpieAgentLibraryMcpServerInput {
            id: "library-fs".into(),
            server: serde_json::json!({
                "type":"stdio",
                "command":"node",
                "args":["server.js"],
                "env":{"TOKEN":"secret"},
                "toolCallTimeoutMs":2500
            }),
            enabled_apps: vec!["codex".into()],
        };
        let (changes, warnings) =
            build_library_mcp_changes(&descriptor, std::slice::from_ref(&server_input), owner)
                .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(changes.len(), 2);
        let target_change = changes
            .iter()
            .find(|change| change.target_path == target)
            .unwrap();
        let output = std::str::from_utf8(&target_change.next_bytes).unwrap();
        assert!(output.contains("# Keep the user note."));
        assert!(output.contains("default = \"gpt-test\""));
        let parsed = output.parse::<toml_edit::DocumentMut>().unwrap();
        let server = parsed["mcp_servers"]["library-fs"].as_table_like().unwrap();
        assert_eq!(server.get("command").unwrap().as_str(), Some("node"));
        assert_eq!(
            server.get("tool_timeout_sec").unwrap().as_float(),
            Some(2.5)
        );
        assert!(server.get("type").is_none());
        let changed_server = MagpieAgentLibraryMcpServerInput {
            id: server_input.id.clone(),
            server: serde_json::json!({
                "type":"stdio",
                "command":"node",
                "args":["server.js"],
                "env":{"TOKEN":"changed"},
                "toolCallTimeoutMs":2500
            }),
            enabled_apps: server_input.enabled_apps.clone(),
        };
        let old_item =
            toml_edit::Item::Table(mcp_toml_table("codex", &server_input.server).unwrap());
        let changed_item =
            toml_edit::Item::Table(mcp_toml_table("codex", &changed_server.server).unwrap());
        assert_ne!(
            toml_item_hash("library-fs", &old_item),
            toml_item_hash("library-fs", &changed_item)
        );
        apply_test_file_changes(&changes);
        let (again, warnings) =
            build_library_mcp_changes(&descriptor, std::slice::from_ref(&server_input), owner)
                .unwrap();
        assert!(warnings.is_empty());
        assert!(again.is_empty());

        let (remove, warnings) = build_library_mcp_changes(&descriptor, &[], owner).unwrap();
        assert!(warnings.is_empty());
        apply_test_file_changes(&remove);
        let result = std::fs::read_to_string(&target).unwrap();
        assert!(result.contains("# Keep the user note."));
        assert!(result.contains("default = \"gpt-test\""));
        assert!(result.contains("command = \"mine\""));
        assert!(!result.contains("library-fs"));
        assert!(!library_mcp_sidecar_path(&target).unwrap().exists());
    }

    #[test]
    fn library_mcp_grok_toml_projection_uses_grok_native_http_headers() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-grok-toml-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("config.toml");
        std::fs::write(&target, "[models]\ndefault = \"grok-4\"\n").unwrap();
        let descriptor = library_mcp_descriptor(&target, "grok");
        let server = MagpieAgentLibraryMcpServerInput {
            id: "library-web".into(),
            server: serde_json::json!({
                "type":"http",
                "url":"https://mcp.example.test",
                "headers":{"Authorization":"Bearer secret"}
            }),
            enabled_apps: vec!["grokbuild".into()],
        };
        let (changes, warnings) =
            build_library_mcp_changes(&descriptor, &[server], "fixture-package#fixture-agent")
                .unwrap();
        assert!(warnings.is_empty());
        let target_change = changes
            .iter()
            .find(|change| change.target_path == target)
            .unwrap();
        let output = std::str::from_utf8(&target_change.next_bytes).unwrap();
        let parsed = output.parse::<toml_edit::DocumentMut>().unwrap();
        let server = parsed["mcp_servers"]["library-web"]
            .as_table_like()
            .unwrap();
        assert_eq!(
            server.get("url").unwrap().as_str(),
            Some("https://mcp.example.test")
        );
        let headers = server.get("headers").unwrap().as_table_like().unwrap();
        assert_eq!(
            headers.get("Authorization").unwrap().as_str(),
            Some("Bearer secret")
        );
        assert!(server.get("http_headers").is_none());
        assert!(server.get("enabled").is_none());
    }

    #[test]
    fn library_mcp_hermes_yaml_projection_preserves_other_sections_and_sse_transport() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-hermes-yaml-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("config.yaml");
        let original = "# Keep Hermes settings.\nmodel:\n  default: test-model # Keep model note.\nmcp_servers:\n  manual:\n    command: mine\n    timeout: 30\ntoolsets:\n  - hermes-cli\n";
        std::fs::write(&target, original).unwrap();
        let descriptor = library_mcp_descriptor(&target, "hermes");
        let servers = vec![
            MagpieAgentLibraryMcpServerInput {
                id: "library-fs".into(),
                server: serde_json::json!({"type":"stdio","command":"node","args":["server.js"]}),
                enabled_apps: vec!["hermes".into()],
            },
            MagpieAgentLibraryMcpServerInput {
                id: "library-sse".into(),
                server: serde_json::json!({"type":"sse","url":"https://mcp.example.test/sse"}),
                enabled_apps: vec!["hermes".into()],
            },
        ];
        let (changes, warnings) =
            build_library_mcp_changes(&descriptor, &servers, "fixture-package#fixture-agent")
                .unwrap();
        assert!(warnings.is_empty());
        let target_change = changes
            .iter()
            .find(|change| change.target_path == target)
            .unwrap();
        let output = std::str::from_utf8(&target_change.next_bytes).unwrap();
        assert!(output.contains("# Keep Hermes settings."));
        assert!(output.contains("# Keep model note."));
        assert!(output.contains("- hermes-cli"));
        let parsed = serde_yaml::from_str::<serde_yaml::Value>(output).unwrap();
        assert_eq!(
            parsed["mcp_servers"]["manual"]["timeout"].as_i64(),
            Some(30)
        );
        assert_eq!(
            parsed["mcp_servers"]["library-fs"]["command"].as_str(),
            Some("node")
        );
        assert_eq!(
            parsed["mcp_servers"]["library-sse"]["transport"].as_str(),
            Some("sse")
        );
        apply_test_file_changes(&changes);
        let (again, warnings) =
            build_library_mcp_changes(&descriptor, &servers, "fixture-package#fixture-agent")
                .unwrap();
        assert!(warnings.is_empty());
        assert!(again.is_empty());

        let (remove, warnings) =
            build_library_mcp_changes(&descriptor, &[], "fixture-package#fixture-agent").unwrap();
        assert!(warnings.is_empty());
        apply_test_file_changes(&remove);
        let result = std::fs::read_to_string(&target).unwrap();
        assert!(result.contains("# Keep Hermes settings."));
        assert!(result.contains("# Keep model note."));
        assert!(result.contains("- hermes-cli"));
        assert!(result.contains("manual:"));
        assert!(!result.contains("library-fs"));
        assert!(!result.contains("library-sse"));
        assert!(!library_mcp_sidecar_path(&target).unwrap().exists());
    }

    #[test]
    fn library_mcp_projection_uses_only_the_declared_client_and_preserves_unmanaged_entries() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join(".mcp.json");
        std::fs::write(
            &target,
            serde_json::to_vec(&serde_json::json!({
                "other":"preserve",
                "mcpServers":{"user-owned":{"command":"keep"}}
            }))
            .unwrap(),
        )
        .unwrap();
        let descriptor = MagpieAgentDescriptor {
            id: "fixture-agent".into(),
            name: "Fixture Agent".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: Some(MagpieAgentLibraryDescriptor {
                instructions: String::new(),
                mcp: target.to_string_lossy().into_owned(),
                mcp_format: "claude".into(),
                skills: String::new(),
            }),
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        let servers = vec![
            MagpieAgentLibraryMcpServerInput {
                id: "for-claude".into(),
                server: serde_json::json!({"type":"stdio","command":"node","args":["server.js"]}),
                enabled_apps: vec!["claude".into()],
            },
            MagpieAgentLibraryMcpServerInput {
                id: "codex-only".into(),
                server: serde_json::json!({"type":"stdio","command":"must-not-project"}),
                enabled_apps: vec!["codex".into()],
            },
        ];
        let (changes, unsupported) =
            build_library_mcp_changes(&descriptor, &servers, "fixture#fixture-agent").unwrap();
        assert!(unsupported.is_empty());
        assert_eq!(changes.len(), 2);
        let result = std::str::from_utf8(&changes[0].next_bytes).unwrap();
        let result: Value = serde_json::from_str(result).unwrap();
        assert_eq!(result["other"], "preserve");
        assert_eq!(result["mcpServers"]["user-owned"]["command"], "keep");
        assert_eq!(result["mcpServers"]["for-claude"]["command"], "node");
        assert!(result["mcpServers"].get("codex-only").is_none());

        let conflict = vec![MagpieAgentLibraryMcpServerInput {
            id: "user-owned".into(),
            server: serde_json::json!({"type":"stdio","command":"replace-me"}),
            enabled_apps: vec!["claude".into()],
        }];
        let (_, warnings) =
            build_library_mcp_changes(&descriptor, &conflict, "another-agent").unwrap();
        assert!(warnings.iter().any(|warning| warning.contains("unmanaged")));
    }

    #[test]
    fn library_mcp_jsonc_projection_adds_a_missing_root_without_losing_comments() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-jsonc-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("opencode.jsonc");
        let original = "{\n  // Keep this user comment.\n  \"model\": \"keep\",\n}\n";
        std::fs::write(&target, original).unwrap();
        let descriptor = MagpieAgentDescriptor {
            id: "fixture-agent".into(),
            name: "Fixture Agent".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: Some(MagpieAgentLibraryDescriptor {
                instructions: String::new(),
                mcp: target.to_string_lossy().into_owned(),
                mcp_format: "opencode".into(),
                skills: String::new(),
            }),
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        let servers = vec![MagpieAgentLibraryMcpServerInput {
            id: "mcp-for-opencode".into(),
            server: serde_json::json!({"type":"stdio","command":"node","args":["mcp.js"]}),
            enabled_apps: vec!["opencode".into()],
        }];
        let (changes, unsupported) =
            build_library_mcp_changes(&descriptor, &servers, "pkg#fixture-agent").unwrap();
        assert!(unsupported.is_empty());
        let output = std::str::from_utf8(
            &changes
                .iter()
                .find(|change| change.target_path == target)
                .unwrap()
                .next_bytes,
        )
        .unwrap();
        assert!(output.contains("// Keep this user comment."));
        let parsed: Value = json5::from_str(output).unwrap();
        assert_eq!(parsed["model"], "keep");
        assert_eq!(parsed["mcp"]["mcp-for-opencode"]["type"], "local");
    }

    #[test]
    fn library_mcp_ownership_survives_descriptor_rename_and_preserves_manual_edits() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let directory = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-mcp-owner-")
            .tempdir_in(&home)
            .unwrap();
        let target = directory.path().join("mcp.json");
        std::fs::write(&target, br#"{"mcpServers":{"manual":{"command":"kept"}}}"#).unwrap();
        let descriptor = MagpieAgentDescriptor {
            id: "agent-id".into(),
            name: "Agent name".into(),
            config: "~/.config/fixture/agent.json".into(),
            format: "json".into(),
            model: String::new(),
            prefix: String::new(),
            bin: String::new(),
            dir: String::new(),
            ua: Vec::new(),
            aliases: Vec::new(),
            library: Some(MagpieAgentLibraryDescriptor {
                instructions: String::new(),
                mcp: target.to_string_lossy().into_owned(),
                mcp_format: "claude".into(),
                skills: String::new(),
            }),
            notice: String::new(),
            merge: Vec::new(),
            base: String::new(),
            launch: None,
            effort: false,
            wsl: false,
            startup: None,
        };
        let old_owner = "package-a#agent-id";
        let added = vec![MagpieAgentLibraryMcpServerInput {
            id: "managed-one".into(),
            server: serde_json::json!({"type":"stdio","command":"node"}),
            enabled_apps: vec!["claude".into()],
        }];
        let (first_changes, _) = build_library_mcp_changes(&descriptor, &added, old_owner).unwrap();
        let sidecar = library_mcp_sidecar_path(&target).unwrap();
        for change in &first_changes {
            atomic_write(
                &change.target_path,
                &change.next_bytes,
                Some(&change.target_path),
            )
            .unwrap();
        }
        let mut edited_target: Value =
            serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
        edited_target["mcpServers"]["managed-one"]["timeout"] = serde_json::json!(77);
        std::fs::write(&target, serde_json::to_vec(&edited_target).unwrap()).unwrap();

        let renamed_descriptor = MagpieAgentDescriptor {
            name: "Renamed label".into(),
            ..descriptor
        };
        let desired = vec![MagpieAgentLibraryMcpServerInput {
            id: "managed-two".into(),
            server: serde_json::json!({"type":"stdio","command":"node-2"}),
            enabled_apps: vec!["claude".into()],
        }];
        let (next_changes, warnings) =
            build_library_mcp_changes(&renamed_descriptor, &desired, old_owner).unwrap();
        let updated_target = next_changes
            .iter()
            .find(|change| change.target_path == target)
            .unwrap();
        let next: Value = serde_json::from_slice(&updated_target.next_bytes).unwrap();
        assert_eq!(next["mcpServers"]["manual"]["command"], "kept");
        assert_eq!(next["mcpServers"]["managed-one"]["timeout"], 77);
        assert_eq!(next["mcpServers"]["managed-two"]["command"], "node-2");
        assert!(warnings
            .iter()
            .any(|warning| warning.contains("manual edit")));

        let state: MagpieAgentLibraryMcpOwnership =
            serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
        assert!(state.owners.contains_key(old_owner));
        let _ = std::fs::remove_file(sidecar);
    }

    #[test]
    fn multi_file_apply_publishes_receipts_and_rolls_back_second_write_failure() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let first_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-first-")
            .tempdir_in(&home)
            .unwrap();
        let second_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-second-")
            .tempdir_in(&home)
            .unwrap();
        let first_path = first_dir.path().join("config.json");
        let second_path = second_dir.path().join("AGENTS.md");
        let first_old = b"{\"model\":\"old\"}".to_vec();
        let second_old = b"# Keep user instructions\n".to_vec();
        std::fs::write(&first_path, &first_old).unwrap();
        std::fs::write(&second_path, &second_old).unwrap();
        let changes = vec![
            AgentFileChange {
                target_path: first_path.clone(),
                old_bytes: first_old.clone(),
                next_bytes: b"{\"model\":\"new\"}".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
            AgentFileChange {
                target_path: second_path.clone(),
                old_bytes: second_old.clone(),
                next_bytes: b"# Keep user instructions\nmanaged\n".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
        ];
        let attempted = std::cell::Cell::new(0);
        let error = publish_file_changes(&changes, |change| {
            attempted.set(attempted.get() + 1);
            if change.target_path == second_path {
                return Err("injected second target failure".into());
            }
            atomic_write(
                &change.target_path,
                &change.next_bytes,
                Some(&change.target_path),
            )
        })
        .unwrap_err();
        assert!(error.contains("injected second target failure"));
        assert_eq!(attempted.get(), 2);
        assert_eq!(std::fs::read(&first_path).unwrap(), first_old);
        assert_eq!(std::fs::read(&second_path).unwrap(), second_old);
    }

    #[test]
    fn multi_file_receipts_restore_all_targets_after_apply() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let config_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-config-")
            .tempdir_in(&home)
            .unwrap();
        let agent_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-instructions-")
            .tempdir_in(&home)
            .unwrap();
        let config_path = config_dir.path().join("settings.json");
        let instructions_path = agent_dir.path().join("AGENTS.md");
        let config_old = b"{\"model\":\"custom\"}".to_vec();
        let instructions_old = b"# My rules\n".to_vec();
        std::fs::write(&config_path, &config_old).unwrap();
        std::fs::write(&instructions_path, &instructions_old).unwrap();
        let changes = vec![
            AgentFileChange {
                target_path: config_path.clone(),
                old_bytes: config_old.clone(),
                next_bytes: b"{\"model\":\"managed\"}\n".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
            AgentFileChange {
                target_path: instructions_path.clone(),
                old_bytes: instructions_old.clone(),
                next_bytes: b"managed rules\n# My rules\n".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
        ];
        let receipts = publish_file_changes(&changes, |change| {
            atomic_write(
                &change.target_path,
                &change.next_bytes,
                Some(&change.target_path),
            )
        })
        .unwrap();
        assert_eq!(
            std::fs::read(&config_path).unwrap(),
            b"{\"model\":\"managed\"}\n"
        );
        assert!(std::fs::read(&instructions_path)
            .unwrap()
            .starts_with(b"managed rules"));

        for index in (0..receipts.len()).rev() {
            let target = PathBuf::from(&receipts[index].target_path);
            restore_file(&receipts[index], &target, &home).unwrap();
        }
        assert_eq!(std::fs::read(&config_path).unwrap(), config_old);
        assert_eq!(std::fs::read(&instructions_path).unwrap(), instructions_old);
    }

    #[test]
    fn multi_file_apply_rejects_stale_second_target_before_writing_first() {
        let home = crate::config::get_home_dir().canonicalize().unwrap();
        let first_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-first-")
            .tempdir_in(&home)
            .unwrap();
        let second_dir = tempfile::Builder::new()
            .prefix(".ccswitch-magpie-agent-second-")
            .tempdir_in(&home)
            .unwrap();
        let first_path = first_dir.path().join("settings.json");
        let second_path = second_dir.path().join("AGENTS.md");
        let first_old = b"old config".to_vec();
        std::fs::write(&first_path, &first_old).unwrap();
        std::fs::write(&second_path, b"external edit").unwrap();
        let changes = vec![
            AgentFileChange {
                target_path: first_path.clone(),
                old_bytes: first_old.clone(),
                next_bytes: b"new config".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
            AgentFileChange {
                target_path: second_path,
                old_bytes: b"previewed value".to_vec(),
                next_bytes: b"new Library block".to_vec(),
                existed: true,
                next_exists: true,
                max_bytes: MAX_CONFIG_BYTES as u64,
            },
        ];
        let attempted = std::cell::Cell::new(false);
        let error = publish_file_changes(&changes, |_| {
            attempted.set(true);
            Ok(())
        })
        .unwrap_err();
        assert!(error.contains("preview it again"));
        assert!(!attempted.get());
        assert_eq!(std::fs::read(first_path).unwrap(), first_old);
    }
}
