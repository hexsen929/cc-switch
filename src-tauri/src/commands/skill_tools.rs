//! User-managed executables used by Skills. Records are local to this machine;
//! reading/importing a Skill never registers or executes a command.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::misc::tool_process::{wait_child_output, CommandDeadline};

static BUSY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);
static STORE_LOCK: Mutex<()> = Mutex::new(());

mod uninstall;
pub use uninstall::*;
mod discovery;
pub use discovery::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillToolCommand {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillTool {
    pub id: String,
    pub name: String,
    pub executable: String,
    pub version_args: Vec<String>,
    #[serde(default)]
    pub linked_skills: Vec<String>,
    pub source: ToolSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uninstall: Option<SkillToolCommand>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ToolSource {
    Npm {
        package: String,
        #[serde(default)]
        manager: String,
        #[serde(default, rename = "allowScripts")]
        allow_scripts: Vec<String>,
    },
    Brew {
        package: String,
        #[serde(default)]
        manager: String,
    },
    Pipx {
        package: String,
        #[serde(default)]
        manager: String,
    },
    Uv {
        package: String,
        #[serde(default)]
        manager: String,
    },
    Command {
        program: String,
        args: Vec<String>,
        #[serde(default)]
        repository: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillToolCheck {
    pub id: String,
    pub executable_path: Option<String>,
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub current_error: Option<String>,
    pub latest_error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillToolRunResult {
    pub check: SkillToolCheck,
    pub output: String,
}

fn store_path() -> PathBuf {
    crate::config::get_app_config_dir().join("skill-tools.json")
}

fn read_records(path: &Path) -> Result<Vec<SkillTool>, String> {
    match std::fs::read(path) {
        Ok(raw) => {
            serde_json::from_slice(&raw).map_err(|e| format!("Cannot read {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn write_records(path: &Path, records: &[SkillTool]) -> Result<(), String> {
    crate::config::write_json_file_private(path, &records).map_err(|e| e.to_string())
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn validate_program(value: &str) -> bool {
    valid_text(value, 4096)
        && (Path::new(value).is_absolute()
            || value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        && !value.starts_with('-')
}

fn validate_args(args: &[String]) -> bool {
    args.len() <= 64
        && args
            .iter()
            .all(|a| a.len() <= 4096 && !a.chars().any(char::is_control))
}

fn validate_package(package: &str, npm: bool, brew: bool) -> bool {
    static NPM: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:@[a-z0-9][a-z0-9._-]*/)?[a-z0-9][a-z0-9._-]*$").unwrap());
    static PACKAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").unwrap());
    if package.len() > 214 {
        return false;
    }
    if npm {
        NPM.is_match(package)
    } else if brew {
        static FORMULA: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._+@-]*$").unwrap());
        let parts: Vec<_> = package.split('/').collect();
        matches!(parts.len(), 1 | 3) && parts.iter().all(|part| FORMULA.is_match(part))
    } else {
        PACKAGE.is_match(package)
    }
}

fn validate_record(record: &SkillTool) -> Result<(), String> {
    if uuid::Uuid::parse_str(&record.id).is_err()
        || !valid_text(&record.name, 120)
        || !validate_program(&record.executable)
        || record.version_args.is_empty()
        || !validate_args(&record.version_args)
        || record.linked_skills.len() > 64
        || record.linked_skills.iter().any(|s| !valid_text(s, 240))
    {
        return Err("Invalid tool name, executable, version arguments or linked Skills".into());
    }
    if let Some(command) = &record.uninstall {
        if !matches!(record.source, ToolSource::Command { .. })
            || !validate_program(&command.program)
            || !validate_args(&command.args)
        {
            return Err(
                "An explicit uninstall command is only supported for command-managed tools".into(),
            );
        }
    }
    match &record.source {
        ToolSource::Command {
            program,
            args,
            repository,
        } => {
            if !validate_program(program)
                || !validate_args(args)
                || (!repository.is_empty()
                    && (repository.split('/').count() != 2
                        || !repository
                            .split('/')
                            .all(|p| validate_package(p, false, false))))
            {
                return Err("Invalid update command or GitHub owner/repository".into());
            }
        }
        source => {
            let (package, manager, default) = package_source(source).unwrap();
            if !validate_package(package, default == "npm", default == "brew")
                || (!manager.is_empty() && !validate_program(manager))
            {
                return Err("Invalid package or package manager".into());
            }
            if let ToolSource::Npm { allow_scripts, .. } = source {
                if allow_scripts.len() > 32
                    || allow_scripts
                        .iter()
                        .any(|s| !validate_package(s, true, false))
                {
                    return Err("Invalid npm script package names".into());
                }
            }
        }
    }
    Ok(())
}

fn package_source(source: &ToolSource) -> Option<(&str, &str, &str)> {
    match source {
        ToolSource::Npm {
            package, manager, ..
        } => Some((package, manager, "npm")),
        ToolSource::Brew { package, manager } => Some((package, manager, "brew")),
        ToolSource::Pipx { package, manager } => Some((package, manager, "pipx")),
        ToolSource::Uv { package, manager } => Some((package, manager, "uv")),
        ToolSource::Command { .. } => None,
    }
}

struct Operation(String);

impl Operation {
    fn begin(id: &str) -> Result<Self, String> {
        let mut busy = BUSY.lock().map_err(|e| e.to_string())?;
        if !busy.insert(id.to_string()) {
            return Err("This tool is already being checked or updated".into());
        }
        Ok(Self(id.to_string()))
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        if let Ok(mut busy) = BUSY.lock() {
            busy.remove(&self.0);
        }
    }
}

#[tauri::command]
pub async fn list_skill_tools() -> Result<Vec<SkillTool>, String> {
    // Deliberately no probing here: listing records must never execute programs.
    let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
    read_records(&store_path())
}

fn save_record(path: &Path, mut record: SkillTool) -> Result<SkillTool, String> {
    let creating = record.id.is_empty();
    if creating {
        record.id = uuid::Uuid::new_v4().to_string();
    }
    validate_record(&record)?;
    let mut records = read_records(path)?;
    if let Some(existing) = records.iter_mut().find(|r| r.id == record.id) {
        *existing = record.clone();
    } else if creating {
        if records.len() >= 200 {
            return Err("At most 200 tool records can be managed".into());
        }
        records.push(record.clone());
    } else {
        return Err("Tool record was removed; add it again to resume management".into());
    }
    write_records(path, &records)?;
    Ok(record)
}

#[tauri::command]
pub async fn save_skill_tool(record: SkillTool) -> Result<SkillTool, String> {
    let _operation = Operation::begin(&record.id)?;
    let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
    save_record(&store_path(), record)
}

fn remove_record(path: &Path, id: &str) -> Result<(), String> {
    let mut records = read_records(path)?;
    records.retain(|r| r.id != id);
    write_records(path, &records)
}

#[tauri::command]
pub async fn remove_skill_tool(id: String) -> Result<(), String> {
    let _operation = Operation::begin(&id)?;
    let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
    // Only the record is removed. No executable or Skill files are touched.
    remove_record(&store_path(), &id)
}

fn get_record(id: &str) -> Result<SkillTool, String> {
    let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
    let record = read_records(&store_path())?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or("Tool record no longer exists")?;
    validate_record(&record)?;
    Ok(record)
}

fn effective_path() -> String {
    #[cfg(target_os = "windows")]
    {
        super::misc::effective_path_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        let inherited = std::env::var("PATH").unwrap_or_default();
        let login = super::misc::tool_discovery::cached_login_shell_path().unwrap_or_default();
        super::misc::tool_discovery::merge_path_segments(&login, &inherited)
    }
}

fn resolve_program(program: &str) -> Result<PathBuf, String> {
    if Path::new(program).is_absolute() {
        return Path::new(program)
            .is_file()
            .then(|| PathBuf::from(program))
            .ok_or_else(|| format!("Executable not found: {program}"));
    }
    for dir in std::env::split_paths(&effective_path()) {
        // Never search the application working directory via an empty PATH entry.
        if !dir.is_absolute() {
            continue;
        }
        #[cfg(target_os = "windows")]
        let names = [
            format!("{program}.exe"),
            format!("{program}.cmd"),
            format!("{program}.bat"),
            program.to_string(),
        ];
        #[cfg(not(target_os = "windows"))]
        let names = [program.to_string()];
        for name in names {
            let candidate = dir.join(name);
            if candidate.is_file() && is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    Err(format!("Executable not found: {program}"))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn run(program: &str, args: &[String], seconds: u64) -> Result<String, String> {
    let executable = resolve_program(program)?;
    #[cfg(target_os = "windows")]
    let executable = super::misc::windows_shell_compatible_path(&executable);
    let mut paths = Vec::new();
    if let Some(parent) = executable.parent() {
        paths.push(parent.to_path_buf());
    }
    paths.extend(std::env::split_paths(&effective_path()));
    let execution_path = std::env::join_paths(paths).map_err(|e| e.to_string())?;
    let mut cmd = Command::new(&executable);
    cmd.args(args)
        .env("PATH", execution_path)
        .current_dir(crate::config::get_home_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(not(target_os = "windows"))]
    super::misc::tool_process::isolate_child_process_group(&mut cmd);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(super::misc::CREATE_NO_WINDOW);
    }
    let child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", executable.display()))?;
    let output = wait_child_output(
        child,
        CommandDeadline::from_timeout(Some(Duration::from_secs(seconds))),
    )?;
    let detail = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let detail: String = detail.chars().take(32_768).collect();
    if !output.status.success() {
        return Err(format!(
            "Command exited with {}: {}",
            output.status,
            detail.trim()
        ));
    }
    // Package metadata commands emit JSON on stdout and may warn on stderr.
    // Mixing them would make a successful Homebrew query look like invalid JSON.
    let primary = if output.stdout.is_empty() {
        &output.stderr
    } else {
        &output.stdout
    };
    Ok(String::from_utf8_lossy(primary)
        .trim()
        .chars()
        .take(32_768)
        .collect())
}

fn extract_version(text: &str) -> Option<String> {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[0-9]+\.[0-9]+(?:\.[0-9A-Za-z]+)*(?:[-+][0-9A-Za-z.-]+)?").unwrap()
    });
    VERSION
        .find(text.trim_start_matches('v'))
        .map(|m| m.as_str().to_string())
}

fn newer(latest: &str, current: &str) -> bool {
    super::misc::tool_version::compare_semver(latest, current) == Some(std::cmp::Ordering::Greater)
}

fn probe(record: &SkillTool) -> Result<String, String> {
    let output = run(&record.executable, &record.version_args, 15)?;
    extract_version(&output).ok_or_else(|| format!("No version found in output: {output}"))
}

async fn latest(record: &SkillTool) -> Result<Option<String>, String> {
    let mut url = url::Url::parse("https://registry.npmjs.org/").unwrap();
    let field: &[&str] = match &record.source {
        ToolSource::Npm { package, .. } => {
            url.path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .push(package)
                .push("latest");
            &["version"]
        }
        ToolSource::Pipx { package, .. } | ToolSource::Uv { package, .. } => {
            url = url::Url::parse("https://pypi.org/pypi/").unwrap();
            url.path_segments_mut()
                .unwrap()
                .pop_if_empty()
                .push(package)
                .push("json");
            &["info", "version"]
        }
        ToolSource::Brew { package, manager } => {
            let package = package.clone();
            let manager = if manager.is_empty() {
                "brew".into()
            } else {
                manager.clone()
            };
            let output = tokio::task::spawn_blocking(move || {
                run(&manager, &["info".into(), "--json=v2".into(), package], 45)
            })
            .await
            .map_err(|e| e.to_string())??;
            let value: serde_json::Value =
                serde_json::from_str(&output).map_err(|e| e.to_string())?;
            return value
                .pointer("/formulae/0/versions/stable")
                .and_then(|v| v.as_str())
                .map(|v| Some(v.to_string()))
                .ok_or_else(|| "Homebrew did not return a formula version".into());
        }
        ToolSource::Command { repository, .. } => {
            if repository.is_empty() {
                return Ok(None);
            }
            url = url::Url::parse(&format!(
                "https://api.github.com/repos/{repository}/releases/latest"
            ))
            .map_err(|e| e.to_string())?;
            &["tag_name"]
        }
    };
    let response = crate::proxy::http_client::get()
        .get(url)
        .header("User-Agent", "CC-Switch")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| e.to_string())?
        .error_for_status()
        .map_err(|e| e.to_string())?;
    let value: serde_json::Value = response.json().await.map_err(|e| e.to_string())?;
    let mut selected = &value;
    for key in field {
        selected = &selected[*key];
    }
    selected
        .as_str()
        .and_then(extract_version)
        .map(Some)
        .ok_or_else(|| "The release source did not return a supported version".into())
}

async fn check(record: &SkillTool) -> SkillToolCheck {
    let local_record = record.clone();
    let local = tokio::task::spawn_blocking(move || probe(&local_record));
    let (local, remote) = tokio::join!(local, latest(record));
    let local = local.map_err(|e| e.to_string()).and_then(|v| v);
    let mut result = SkillToolCheck {
        id: record.id.clone(),
        executable_path: resolve_program(&record.executable)
            .ok()
            .map(|p| p.to_string_lossy().to_string()),
        current_version: local.as_ref().ok().cloned(),
        latest_version: remote.as_ref().ok().cloned().flatten(),
        update_available: false,
        current_error: local.err(),
        latest_error: remote.err(),
    };
    result.update_available = matches!((&result.latest_version, &result.current_version), (Some(l), Some(c)) if newer(l, c));
    result
}

#[tauri::command]
pub async fn check_skill_tool(id: String) -> Result<SkillToolCheck, String> {
    let _operation = Operation::begin(&id)?;
    let record = get_record(&id)?;
    Ok(check(&record).await)
}

/// npm may live in several prefixes. An update must target the prefix which
/// owns the executable, including a native binary hard-linked by postinstall.
fn npm_prefix(executable: &Path, package: &str) -> Result<PathBuf, String> {
    // Windows global npm shims sit beside node_modules rather than inside it.
    if let Some(prefix) = executable.parent().filter(|_| {
        matches!(
            executable.extension().and_then(|e| e.to_str()),
            Some("cmd" | "ps1")
        )
    }) {
        let package_dir = prefix.join("node_modules").join(package);
        if let (Ok(shim), Ok(manifest)) = (
            std::fs::read_to_string(executable),
            std::fs::read(package_dir.join("package.json")),
        ) {
            if shim
                .replace('\\', "/")
                .contains(&format!("node_modules/{package}/"))
                && serde_json::from_slice::<serde_json::Value>(&manifest)
                    .is_ok_and(|v| v["name"].as_str() == Some(package))
            {
                return Ok(prefix.to_path_buf());
            }
        }
    }
    let target = executable.canonicalize().map_err(|e| e.to_string())?;
    for ancestor in target.ancestors().skip(1) {
        let Some(modules) = ancestor.parent() else {
            continue;
        };
        let modules = if package.starts_with('@') {
            modules.parent().unwrap_or(modules)
        } else {
            modules
        };
        if modules.file_name().is_none_or(|n| n != "node_modules") {
            continue;
        }
        let manifest = ancestor.join("package.json");
        let Ok(raw) = std::fs::read(manifest) else {
            continue;
        };
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
            continue;
        };
        if value["name"].as_str() != Some(package) {
            continue;
        }
        let parent = modules.parent().ok_or("Invalid npm installation prefix")?;
        #[cfg(not(target_os = "windows"))]
        if parent.file_name().is_none_or(|n| n != "lib") {
            return Err("This is not an npm global prefix. Configure its actual package manager or self-update command.".into());
        }
        return Ok(
            if cfg!(not(target_os = "windows")) && parent.file_name().is_some_and(|n| n == "lib") {
                parent
                    .parent()
                    .ok_or("Invalid npm installation prefix")?
                    .to_path_buf()
            } else {
                parent.to_path_buf()
            },
        );
    }
    Err("This executable is not owned by the configured npm package. Select its actual installation method or executable path.".into())
}

fn update_command(record: &SkillTool) -> Result<(String, Vec<String>), String> {
    if let ToolSource::Command { program, args, .. } = &record.source {
        return Ok((program.clone(), args.clone()));
    }
    let (package, manager, kind) = package_source(&record.source).unwrap();
    let manager = if manager.is_empty() { kind } else { manager };
    let args = match &record.source {
        ToolSource::Npm { allow_scripts, .. } => {
            let mut args = vec!["install".into(), "--global".into()];
            if let Ok(path) = resolve_program(&record.executable) {
                args.extend([
                    "--prefix".into(),
                    npm_prefix(&path, package)?.to_string_lossy().to_string(),
                ]);
            }
            let mut scripts = vec![package.to_string()];
            scripts.extend(allow_scripts.iter().cloned());
            args.extend([
                format!("{package}@latest"),
                "--ignore-scripts=false".into(),
                "--include=optional".into(),
                format!("--allow-scripts={}", scripts.join(",")),
            ]);
            args
        }
        ToolSource::Brew { .. } => vec![
            if resolve_program(&record.executable).is_ok() {
                "upgrade"
            } else {
                "install"
            }
            .into(),
            "--formula".into(),
            package.into(),
        ],
        ToolSource::Pipx { .. } => vec!["install".into(), "--force".into(), package.into()],
        ToolSource::Uv { .. } => vec![
            "tool".into(),
            "install".into(),
            "--upgrade".into(),
            package.into(),
        ],
        ToolSource::Command { .. } => unreachable!(),
    };
    Ok((manager.to_string(), args))
}

#[tauri::command]
pub async fn update_skill_tool(id: String) -> Result<SkillToolRunResult, String> {
    let _operation = Operation::begin(&id)?;
    let record = get_record(&id)?;
    update_record(&record).await
}

async fn update_record(record: &SkillTool) -> Result<SkillToolRunResult, String> {
    let before = check(record).await;
    let (program, args) = update_command(record)?;
    let output = tokio::task::spawn_blocking(move || run(&program, &args, 300))
        .await
        .map_err(|e| e.to_string())??;
    let after = check(record).await;
    verify_update(&before, &after, &output)?;
    Ok(SkillToolRunResult {
        check: after,
        output,
    })
}

fn verify_update(
    before: &SkillToolCheck,
    after: &SkillToolCheck,
    output: &str,
) -> Result<(), String> {
    if after.current_version.is_none() {
        return Err(format!(
            "The command finished, but the executable could not be verified: {}\n{output}",
            after.current_error.as_deref().unwrap_or("no version")
        ));
    }
    let target = after
        .latest_version
        .as_ref()
        .or(before.latest_version.as_ref());
    if matches!((target, after.current_version.as_ref()), (Some(l), Some(c)) if newer(l, c)) {
        return Err(format!("The command finished, but this executable is still behind the latest release. Check the executable and package manager paths.\n{output}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> SkillTool {
        SkillTool {
            id: String::new(),
            name: "Desktop tool".into(),
            executable: "agent-desktop".into(),
            version_args: vec!["--version".into()],
            linked_skills: vec!["agent-desktop".into()],
            source: ToolSource::Npm {
                package: "agent-desktop".into(),
                manager: String::new(),
                allow_scripts: Vec::new(),
            },
            uninstall: None,
        }
    }

    #[test]
    fn records_survive_restart_edit_and_removal_without_touching_executables() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tools.json");
        let binary = temp.path().join("agent-desktop");
        std::fs::write(&binary, "keep me").unwrap();
        let mut entry = record();
        entry.executable = binary.to_string_lossy().into();
        let saved = save_record(&path, entry).unwrap();
        assert!(!saved.id.is_empty());
        assert_eq!(read_records(&path).unwrap(), vec![saved.clone()]);
        let mut edited = saved.clone();
        edited.name = "Renamed".into();
        save_record(&path, edited.clone()).unwrap();
        assert_eq!(read_records(&path).unwrap(), vec![edited]);
        remove_record(&path, &saved.id).unwrap();
        assert!(read_records(&path).unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(binary).unwrap(), "keep me");
        assert!(
            save_record(&path, saved).is_err(),
            "a stale editor cannot recreate a removed record"
        );
    }

    #[test]
    fn corrupt_records_are_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("tools.json");
        std::fs::write(&path, "broken JSON").unwrap();
        assert!(save_record(&path, record()).is_err());
        assert!(remove_record(&path, "anything").is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "broken JSON");
    }

    #[test]
    fn package_specs_cannot_supply_options_urls_or_shell_commands() {
        for bad in [
            "--prefix=/tmp",
            "tool@latest",
            "file:/tmp/tool",
            "git+https://evil/tool",
            "foo;touch",
            "../foo",
        ] {
            assert!(!validate_package(bad, true, false), "{bad}");
        }
        assert!(validate_package("@scope/tool", true, false));
        assert!(validate_package("owner/tap/formula", false, true));
        assert!(!validate_program("agent-desktop && echo surprise"));
    }

    #[test]
    fn updates_are_serialized_per_record() {
        let id = uuid::Uuid::new_v4().to_string();
        let first = Operation::begin(&id).unwrap();
        assert!(Operation::begin(&id).is_err());
        drop(first);
        assert!(Operation::begin(&id).is_ok());
    }

    #[test]
    fn npm_native_entry_resolves_the_owning_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("lib/node_modules/agent-desktop");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("package.json"), r#"{"name":"agent-desktop"}"#).unwrap();
        let executable = package.join("bin/agent-desktop");
        std::fs::write(&executable, "native binary").unwrap();
        let expected = if cfg!(windows) {
            temp.path().join("lib")
        } else {
            temp.path().to_path_buf()
        };
        assert_eq!(
            npm_prefix(&executable, "agent-desktop").unwrap(),
            expected.canonicalize().unwrap()
        );
        assert!(npm_prefix(&executable, "different-package").is_err());
    }

    #[test]
    fn npm_scoped_and_windows_shim_prefixes_are_verified() {
        let temp = tempfile::tempdir().unwrap();
        let package = temp.path().join("lib/node_modules/@scope/tool");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("package.json"), r#"{"name":"@scope/tool"}"#).unwrap();
        let executable = package.join("bin/tool");
        std::fs::write(&executable, "native binary").unwrap();
        let expected = if cfg!(windows) {
            temp.path().join("lib")
        } else {
            temp.path().to_path_buf()
        };
        assert_eq!(
            npm_prefix(&executable, "@scope/tool").unwrap(),
            expected.canonicalize().unwrap()
        );
        let shim = temp.path().join("lib/tool.cmd");
        std::fs::write(
            &shim,
            r#"@node "%dp0%\node_modules\@scope\tool\bin\tool.js" %*"#,
        )
        .unwrap();
        assert_eq!(
            npm_prefix(&shim, "@scope/tool").unwrap(),
            temp.path().join("lib")
        );
        std::fs::write(&shim, "unrelated shim").unwrap();
        assert!(npm_prefix(&shim, "@scope/tool").is_err());
    }

    fn status(current: Option<&str>, latest: Option<&str>) -> SkillToolCheck {
        SkillToolCheck {
            id: "test".into(),
            executable_path: None,
            current_version: current.map(str::to_string),
            latest_version: latest.map(str::to_string),
            update_available: false,
            current_error: None,
            latest_error: None,
        }
    }

    #[test]
    fn successful_exit_is_not_enough_when_the_binary_stays_old_or_breaks() {
        let before = status(Some("1.3.0"), Some("1.4.0"));
        assert!(verify_update(&before, &status(Some("1.3.0"), None), "done").is_err());
        assert!(verify_update(&before, &status(None, Some("1.4.0")), "done").is_err());
        assert!(verify_update(&before, &status(Some("1.4.0"), Some("1.4.0")), "done").is_ok());
        assert!(!newer("1.3.0", "1.4.0"));
        assert_eq!(
            extract_version("agent-desktop 1.4.0\n"),
            Some("1.4.0".into())
        );
    }

    #[cfg(unix)]
    #[test]
    fn arguments_are_passed_literally_and_nonzero_exit_is_reported() {
        let output = run(
            "/bin/echo",
            &["$(touch /tmp/should-not-run); & |".into()],
            2,
        )
        .unwrap();
        assert_eq!(output, "$(touch /tmp/should-not-run); & |");
        assert!(run("/usr/bin/false", &[], 2).is_err());
        assert!(run("/bin/sleep", &["5".into()], 1)
            .unwrap_err()
            .contains("timed out"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn custom_self_updater_is_verified_against_the_actual_executable() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("tool");
        std::fs::write(&binary, "#!/bin/sh\necho tool 1.0.0\n").unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut entry = record();
        entry.id = uuid::Uuid::new_v4().to_string();
        entry.executable = binary.to_string_lossy().into();
        entry.source = ToolSource::Command {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "printf '#!/bin/sh\\necho tool 2.0.0\\n' > \"$1\"".into(),
                "update".into(),
                entry.executable.clone(),
            ],
            repository: String::new(),
        };
        let result = update_record(&entry).await.unwrap();
        assert_eq!(result.check.current_version.as_deref(), Some("2.0.0"));
        assert!(result.check.current_error.is_none());
    }

    #[tokio::test]
    #[ignore = "opt-in read-only probe; set CC_SWITCH_SKILL_TOOL_PROBE_RECORD to a JSON record path"]
    async fn probe_configured_local_tool_and_release_source() {
        let path =
            std::env::var("CC_SWITCH_SKILL_TOOL_PROBE_RECORD").expect("JSON record path required");
        let entry: SkillTool = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        validate_record(&entry).unwrap();
        let result = check(&entry).await;
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
        assert!(result.current_error.is_none());
        assert!(result.current_version.is_some());
        assert!(result.latest_error.is_none());
        assert!(result.latest_version.is_some());
    }
}
