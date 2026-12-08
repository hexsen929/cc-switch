//! Static discovery only: Skill text is data, never a shell program. Scan installed
//! Skills and local executable files; do not run them, query registries or save records.

use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

const TEXT_LIMIT: u64 = 256 * 1024;
const ENTRY_LIMIT: usize = 16_384;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredSkillTool {
    pub name: String,
    pub executable_path: Option<String>,
    pub linked_skills: Vec<String>,
    /// npm / brew / pipx / uv / application / bundled / python / system / unknown / missing.
    pub owner: String,
    pub owner_path: Option<String>,
    pub suggested_record: Option<SkillTool>,
    pub managed_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillToolDiscovery {
    pub tools: Vec<DiscoveredSkillTool>,
    pub scanned_skills: usize,
    pub warnings: Vec<String>,
}

#[derive(Clone)]
struct Located {
    path: PathBuf,
    app: Option<PathBuf>,
}

fn bounded_text(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > TEXT_LIMIT {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > TEXT_LIMIT {
        return None;
    }
    let mut text = String::new();
    file.take(TEXT_LIMIT + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= TEXT_LIMIT).then_some(text)
}

fn command_name(value: &str) -> Option<String> {
    let name = value.trim().trim_matches(['`', '\'', '"']);
    if name.len() < 2
        || name.len() > 100
        || !name.starts_with(|c: char| c.is_ascii_alphabetic())
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
    {
        return None;
    }
    // Shell helpers and shared runtimes are not Skill-specific tool installations.
    let normalized = name.to_ascii_lowercase();
    if [
        "bash",
        "sh",
        "zsh",
        "fish",
        "powershell",
        "cmd",
        "echo",
        "printf",
        "cat",
        "sed",
        "awk",
        "grep",
        "rg",
        "find",
        "head",
        "tail",
        "sort",
        "uniq",
        "wc",
        "ls",
        "pwd",
        "cd",
        "mkdir",
        "rm",
        "cp",
        "mv",
        "chmod",
        "chown",
        "sudo",
        "env",
        "export",
        "source",
        "eval",
        "exec",
        "test",
        "true",
        "false",
        "if",
        "then",
        "else",
        "fi",
        "for",
        "while",
        "do",
        "done",
        "return",
        "exit",
        "read",
        "sleep",
        "kill",
        "ps",
        "ssh",
        "scp",
        "curl",
        "wget",
        "tar",
        "unzip",
        "zip",
        "git",
        "python",
        "python3",
        "node",
        "npm",
        "npx",
        "pnpm",
        "bun",
        "bunx",
        "pip",
        "pip3",
        "pipx",
        "uv",
        "brew",
        "apt",
        "cargo",
        "rustc",
        "go",
        "java",
        "javac",
        "php",
        "ruby",
        "gem",
        "dotnet",
        "make",
        "cmake",
        "xcrun",
        "open",
        "start",
    ]
    .contains(&normalized.as_str())
    {
        return None;
    }
    Some(name.to_string())
}

fn declared_bins(text: &str) -> BTreeSet<String> {
    let mut bins = BTreeSet::new();
    let Some(front) = text
        .strip_prefix("---")
        .and_then(|s| s.split_once("\n---").map(|(front, _)| front))
    else {
        return bins;
    };
    let Ok(metadata) = serde_yaml::from_str::<serde_yaml::Value>(front) else {
        return bins;
    };
    fn collect(value: &serde_yaml::Value, bins: &mut BTreeSet<String>) {
        match value {
            serde_yaml::Value::String(s) => {
                if let Some(name) = command_name(s) {
                    bins.insert(name);
                }
            }
            serde_yaml::Value::Sequence(values) => {
                for value in values {
                    collect(value, bins);
                }
            }
            _ => {}
        }
    }
    collect(&metadata["requirements"], &mut bins);
    for path in [
        &["metadata", "openclaw", "requires", "bins"][..],
        &["metadata", "clawdbot", "requires", "bins"],
        &["metadata", "requires", "bins"],
    ] {
        let mut value = &metadata;
        for key in path {
            value = &value[*key];
        }
        collect(value, &mut bins);
    }
    bins
}

fn mentioned_commands(text: &str) -> BTreeSet<String> {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"`([^`\n]+)`").unwrap());
    let mut commands = BTreeSet::new();
    for capture in INLINE.captures_iter(text) {
        // Bare identifiers are often fields, protocol verbs or subcommands.
        if capture[1].split_whitespace().count() < 2 {
            continue;
        }
        if let Some(name) = capture[1].split_whitespace().next().and_then(command_name) {
            commands.insert(name);
        }
    }
    let mut in_shell = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(language) = trimmed.strip_prefix("```") {
            in_shell = !in_shell
                && matches!(
                    language.trim(),
                    "bash" | "sh" | "shell" | "console" | "zsh" | "powershell" | "pwsh"
                );
            continue;
        }
        if in_shell {
            let command = trimmed.trim_start_matches("$ ");
            if let Some(name) = command.split_whitespace().next().and_then(command_name) {
                commands.insert(name);
            }
        }
    }
    // A CLI guide often abbreviates `program subcommand` to `subcommand` later.
    // Do not mistake those abbreviated invocations for unrelated local tools.
    static PREFIXED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"`([A-Za-z][A-Za-z0-9._+-]*)[ \t]+([A-Za-z][A-Za-z0-9._+-]*)(?:[ \t][^`\n]*)?`")
            .unwrap()
    });
    for capture in PREFIXED.captures_iter(text) {
        if command_name(&capture[1]).is_some() && commands.contains(&capture[1]) {
            commands.remove(&capture[2]);
        }
    }
    commands
}

fn lookup_key(name: &str) -> String {
    if cfg!(windows) {
        name.to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

fn add_path_entries(paths: &[PathBuf], inventory: &mut BTreeMap<String, Located>) {
    for directory in paths.iter().filter(|p| p.is_absolute()) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.take(ENTRY_LIMIT).flatten() {
            let path = entry.path();
            if !path.is_file() || !is_executable(&path) {
                continue;
            }
            let Some(raw) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            #[cfg(windows)]
            let raw = raw
                .strip_suffix(".exe")
                .or_else(|| raw.strip_suffix(".cmd"))
                .or_else(|| raw.strip_suffix(".bat"))
                .unwrap_or(raw);
            if let Some(name) = command_name(raw) {
                inventory
                    .entry(lookup_key(&name))
                    .or_insert(Located { path, app: None });
            }
        }
    }
}

fn collect_app_executables(
    app: &Path,
    current: &Path,
    depth: usize,
    remaining: &mut usize,
    inventory: &mut BTreeMap<String, Located>,
) {
    if depth > 7 || *remaining == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            if matches!(
                entry.file_name().to_str(),
                Some("Frameworks" | "Resources" | "_CodeSignature" | "node_modules")
            ) {
                continue;
            }
            collect_app_executables(app, &path, depth + 1, remaining, inventory);
        } else if current.file_name().is_some_and(|n| n == "MacOS") && is_executable(&path) {
            if let Some(name) = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(command_name)
            {
                inventory.entry(lookup_key(&name)).or_insert(Located {
                    path,
                    app: Some(app.to_path_buf()),
                });
            }
        }
    }
}

fn app_inventory(roots: &[PathBuf], inventory: &mut BTreeMap<String, Located>) {
    let mut remaining = ENTRY_LIMIT;
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            if remaining == 0 {
                break;
            }
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "app") {
                collect_app_executables(
                    &path,
                    &path.join("Contents"),
                    0,
                    &mut remaining,
                    inventory,
                );
            }
        }
    }
}

fn bundled_binaries(
    root: &Path,
    current: &Path,
    depth: usize,
    remaining: &mut usize,
    out: &mut Vec<PathBuf>,
) {
    if depth > 4 || *remaining == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        if *remaining == 0 {
            break;
        }
        *remaining -= 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_symlink() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            if matches!(
                entry.file_name().to_str(),
                Some("node_modules" | "__pycache__" | "target")
            ) {
                continue;
            }
            bundled_binaries(root, &path, depth + 1, remaining, out);
        } else if kind.is_file() && path.starts_with(root) {
            let mut magic = [0; 4];
            if std::fs::File::open(&path)
                .and_then(|mut f| f.read_exact(&mut magic))
                .is_ok()
                && (magic == *b"\x7fELF"
                    || magic[..2] == *b"MZ"
                    || matches!(
                        magic,
                        [0xcf, 0xfa, 0xed, 0xfe]
                            | [0xfe, 0xed, 0xfa, 0xcf]
                            | [0xce, 0xfa, 0xed, 0xfe]
                            | [0xca, 0xfe, 0xba, 0xbe]
                    ))
            {
                out.push(path);
            }
        }
    }
}

fn owning_source(path: &Path) -> (String, Option<PathBuf>, Option<ToolSource>) {
    let Ok(real) = path.canonicalize() else {
        return ("unknown".into(), None, None);
    };
    if let Some(app) = real
        .ancestors()
        .filter(|p| p.extension().is_some_and(|e| e == "app"))
        .last()
    {
        return ("application".into(), Some(app.to_path_buf()), None);
    }
    for ancestor in real.ancestors().skip(1) {
        if let Some(text) = bounded_text(&ancestor.join("package.json")) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(package) = value["name"]
                    .as_str()
                    .filter(|p| validate_package(p, true, false))
                {
                    if let Ok(prefix) = npm_prefix(path, package) {
                        return (
                            "npm".into(),
                            Some(prefix),
                            Some(ToolSource::Npm {
                                package: package.into(),
                                manager: String::new(),
                                allow_scripts: Vec::new(),
                            }),
                        );
                    }
                }
            }
        }
        if ancestor
            .parent()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "Cellar"))
        {
            if let Some(package) = ancestor
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|p| validate_package(p, false, true))
            {
                return (
                    "brew".into(),
                    Some(ancestor.to_path_buf()),
                    Some(ToolSource::Brew {
                        package: package.into(),
                        manager: String::new(),
                    }),
                );
            }
        }
        if let Some(raw) = bounded_text(&ancestor.join("pipx_metadata.json")) {
            if let Ok(metadata) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(package) = metadata
                    .pointer("/main_package/package")
                    .and_then(|p| p.as_str())
                    .filter(|p| validate_package(p, false, false))
                {
                    return (
                        "pipx".into(),
                        Some(ancestor.to_path_buf()),
                        Some(ToolSource::Pipx {
                            package: package.into(),
                            manager: String::new(),
                        }),
                    );
                }
            }
        }
        if let Some(raw) = bounded_text(&ancestor.join("uv-receipt.toml")) {
            if let Ok(metadata) = toml::from_str::<toml::Value>(&raw) {
                if let Some(package) = metadata
                    .get("tool")
                    .and_then(|t| t.get("requirements"))
                    .and_then(|r| r.as_array())
                    .and_then(|rs| rs.first())
                    .and_then(|r| r.get("name"))
                    .and_then(|n| n.as_str())
                    .filter(|p| validate_package(p, false, false))
                {
                    return (
                        "uv".into(),
                        Some(ancestor.to_path_buf()),
                        Some(ToolSource::Uv {
                            package: package.into(),
                            manager: String::new(),
                        }),
                    );
                }
            }
        }
    }
    if bounded_text(&real).is_some_and(|s| {
        s.lines()
            .next()
            .is_some_and(|line| line.starts_with("#!") && line.contains("python"))
    }) {
        return ("python".into(), None, None);
    }
    if real.starts_with("/usr/bin") || real.starts_with("/bin") {
        return ("system".into(), None, None);
    }
    ("unknown".into(), None, None)
}

fn discover(
    skills: &[(String, PathBuf)],
    paths: &[PathBuf],
    apps: &[PathBuf],
    records: &[SkillTool],
) -> SkillToolDiscovery {
    let mut inventory = BTreeMap::new();
    add_path_entries(paths, &mut inventory);
    app_inventory(apps, &mut inventory);
    let mut found: BTreeMap<String, DiscoveredSkillTool> = BTreeMap::new();
    let mut warnings = Vec::new();
    for (directory, root) in skills {
        let Some(text) = bounded_text(&root.join("SKILL.md")) else {
            warnings.push(format!(
                "Could not read {directory}/SKILL.md (missing, unreadable or over 256 KiB)"
            ));
            continue;
        };
        let declared = declared_bins(&text);
        let commands = declared
            .iter()
            .cloned()
            .chain(mentioned_commands(&text))
            .collect::<BTreeSet<_>>();
        for command in commands {
            let located = inventory.get(&lookup_key(&command));
            if located.is_none() && !declared.contains(&command) {
                continue;
            }
            let key = located
                .map(|l| {
                    l.path
                        .canonicalize()
                        .unwrap_or_else(|_| l.path.clone())
                        .to_string_lossy()
                        .into_owned()
                })
                .unwrap_or_else(|| format!("missing:{command}"));
            let entry = found.entry(key).or_insert_with(|| {
                let (owner, owner_path, source) = located
                    .map(|l| {
                        if let Some(app) = &l.app {
                            ("application".into(), Some(app.clone()), None)
                        } else {
                            owning_source(&l.path)
                        }
                    })
                    .unwrap_or_else(|| ("missing".into(), None, None));
                let path = located.map(|l| l.path.to_string_lossy().into_owned());
                let suggested_record = source.map(|source| SkillTool {
                    id: String::new(),
                    name: command.clone(),
                    executable: path.clone().unwrap(),
                    version_args: vec!["--version".into()],
                    linked_skills: Vec::new(),
                    source,
                    uninstall: None,
                });
                let managed_id = located
                    .and_then(|l| {
                        records.iter().find(|r| {
                            Path::new(&r.executable) == l.path
                                || inventory
                                    .get(&lookup_key(&r.executable))
                                    .is_some_and(|other| other.path == l.path)
                                || Path::new(&r.executable)
                                    .canonicalize()
                                    .ok()
                                    .is_some_and(|p| Some(p) == l.path.canonicalize().ok())
                        })
                    })
                    .map(|r| r.id.clone());
                DiscoveredSkillTool {
                    name: command,
                    executable_path: path,
                    linked_skills: Vec::new(),
                    owner,
                    owner_path: owner_path.map(|p| p.to_string_lossy().into_owned()),
                    suggested_record,
                    managed_id,
                }
            });
            entry.linked_skills.push(directory.clone());
        }
        let mut binaries = Vec::new();
        bundled_binaries(root, root, 0, &mut 1024, &mut binaries);
        for binary in binaries {
            let key = binary.to_string_lossy().into_owned();
            let name = binary
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            found.entry(key.clone()).or_insert(DiscoveredSkillTool {
                name,
                executable_path: Some(key),
                linked_skills: vec![directory.clone()],
                owner: "bundled".into(),
                owner_path: Some(root.to_string_lossy().into_owned()),
                suggested_record: None,
                managed_id: None,
            });
        }
    }
    let mut tools: Vec<_> = found.into_values().collect();
    for tool in &mut tools {
        tool.linked_skills.sort();
        tool.linked_skills.dedup();
        if let Some(record) = &mut tool.suggested_record {
            record.linked_skills = tool.linked_skills.clone();
        }
    }
    tools.sort_by(|a, b| (&a.name, &a.executable_path).cmp(&(&b.name, &b.executable_path)));
    SkillToolDiscovery {
        tools,
        scanned_skills: skills.len(),
        warnings,
    }
}

#[tauri::command]
pub async fn discover_skill_tools(
    state: tauri::State<'_, crate::store::AppState>,
) -> Result<SkillToolDiscovery, String> {
    let db = state.db.clone();
    tokio::task::spawn_blocking(move || {
        let ssot =
            crate::services::skill::SkillService::get_ssot_dir().map_err(|e| e.to_string())?;
        let mut skills = Vec::new();
        for skill in db
            .get_all_installed_skills()
            .map_err(|e| e.to_string())?
            .into_values()
        {
            let directory = Path::new(&skill.directory);
            if directory.components().count() != 1
                || directory.file_name().is_none()
                || skill.directory.starts_with('.')
            {
                continue;
            }
            let root = ssot.join(directory);
            if root.is_dir() && !root.is_symlink() {
                skills.push((skill.directory, root));
            }
        }
        let records = {
            let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
            read_records(&store_path())?
        };
        // Static PATH plus common user bin directories. No login shell or discovered executable is run.
        #[cfg(windows)]
        let path: std::ffi::OsString = super::super::misc::effective_path_string().into();
        #[cfg(not(windows))]
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut paths: Vec<_> = std::env::split_paths(&path).collect();
        let home = crate::config::get_home_dir();
        paths.extend([
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join(".bun/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
        #[cfg(windows)]
        {
            paths.push(home.join("AppData/Roaming/npm"));
        }
        if let Ok(versions) = std::fs::read_dir(home.join("Library/Python")) {
            paths.extend(versions.take(32).flatten().map(|v| v.path().join("bin")));
        }
        let apps = [PathBuf::from("/Applications"), home.join("Applications")];
        Ok(discover(&skills, &paths, &apps, &records))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: impl AsRef<[u8]>) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn declarations_inline_commands_and_shell_blocks_are_parsed_without_guessing_packages() {
        let text = "---\nrequirements: [desktop-helper]\nmetadata:\n  openclaw:\n    requires:\n      bins: [media-helper]\n---\nUse `custom-cli status`.\n```bash\n$ image-helper photo.png\nrm -rf /tmp/no\n```\n```python\nnot_a_cli('x')\n```\n";
        assert_eq!(
            declared_bins(text),
            BTreeSet::from(["desktop-helper".into(), "media-helper".into()])
        );
        let mentioned = mentioned_commands(text);
        assert!(mentioned.contains("custom-cli"));
        assert!(mentioned.contains("image-helper"));
        assert!(!mentioned.contains("rm"));
        assert!(!mentioned.contains("not_a_cli"));
        assert!(!mentioned.contains("photo.png"));
        assert!(command_name("tool; touch file").is_none());
        assert!(mentioned_commands(
            "The `TRACE`, `File`, `mcp`, `type` and `write` fields are identifiers."
        )
        .is_empty());
        let shortened = mentioned_commands(
            "Run `custom-cli mcp` then `mcp --headed`. Inspect `custom-cli trace` or `trace show`.",
        );
        assert!(shortened.contains("custom-cli"));
        assert!(!shortened.contains("mcp"));
        assert!(!shortened.contains("trace"));
    }

    #[cfg(unix)]
    #[test]
    fn command_case_distinguishes_an_app_from_its_cli() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("Applications/Terminal.app");
        write(&app.join("Contents/MacOS/Terminal"), "#!/bin/sh\nexit 1");
        let cli = app.join("Contents/Helpers/Server/Contents/MacOS/terminal");
        write(&cli, "#!/bin/sh\nexit 1");
        let skill = temp.path().join("skill");
        write(
            &skill.join("SKILL.md"),
            "Run `terminal whoami`. The `Terminal` app and `File` are not CLI invocations.",
        );
        let result = discover(
            &[("skill".into(), skill)],
            &[],
            &[temp.path().join("Applications")],
            &[],
        );
        assert_eq!(result.tools.len(), 1);
        assert_eq!(
            result.tools[0].executable_path.as_deref(),
            Some(cli.to_str().unwrap())
        );
    }

    #[test]
    fn installed_skills_are_matched_to_local_executables_and_deduplicated() {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        let command = bin.join("shared-cli");
        let marker = temp.path().join("must-not-run");
        write(
            &command,
            format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
        );
        let one = temp.path().join("skill-one");
        let two = temp.path().join("skill-two");
        write(
            &one.join("SKILL.md"),
            "---\nrequirements: [shared-cli, missing-cli]\n---\n",
        );
        write(
            &two.join("SKILL.md"),
            "Use `shared-cli --help` and `nonexistent-example run`.",
        );
        let result = discover(
            &[("one".into(), one), ("two".into(), two)],
            &[bin],
            &[],
            &[],
        );
        assert!(!marker.exists(), "discovery must not run an executable");
        assert_eq!(result.tools.len(), 2);
        let tool = result
            .tools
            .iter()
            .find(|t| t.name == "shared-cli")
            .unwrap();
        assert_eq!(tool.linked_skills, ["one", "two"]);
        assert!(
            tool.suggested_record.is_none(),
            "names do not establish package ownership"
        );
        let missing = result
            .tools
            .iter()
            .find(|t| t.name == "missing-cli")
            .unwrap();
        assert_eq!(missing.owner, "missing");
        assert!(missing.executable_path.is_none());
    }

    #[test]
    fn npm_ownership_is_inferred_from_the_installed_manifest() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("prefix");
        let package = root.join(if cfg!(windows) {
            "node_modules/@scope/helper"
        } else {
            "lib/node_modules/@scope/helper"
        });
        let executable = package.join("bin/desktop-helper");
        write(&executable, "#!/bin/sh\necho version 1.0.0");
        write(&package.join("package.json"), r#"{"name":"@scope/helper"}"#);
        let source = owning_source(&executable);
        assert_eq!(source.0, "npm");
        assert!(
            matches!(source.2, Some(ToolSource::Npm { package, .. }) if package == "@scope/helper")
        );
    }

    #[test]
    fn application_tools_and_foreign_bundled_binaries_are_inventory_only() {
        let temp = tempfile::tempdir().unwrap();
        let app = temp.path().join("Applications/Example Beta.app");
        let tool = app.join("Contents/Helpers/Server.rex/Contents/MacOS/example-cli");
        write(&tool, "#!/bin/sh\nexit 99\n");
        let skill = temp.path().join("skills/example");
        write(&skill.join("SKILL.md"), "Use `example-cli status`.\n");
        write(&skill.join("foreign-helper"), b"\x7fELFAndroid binary");
        let result = discover(
            &[("example".into(), skill)],
            &[],
            &[temp.path().join("Applications")],
            &[],
        );
        assert_eq!(result.tools.len(), 2);
        assert!(result.tools.iter().any(|t| t.owner == "application"
            && t.owner_path
                .as_deref()
                .and_then(|p| Path::new(p).canonicalize().ok())
                == app.canonicalize().ok()));
        assert!(result
            .tools
            .iter()
            .any(|t| t.owner == "bundled" && t.name == "foreign-helper"));
        assert!(result.tools.iter().all(|t| t.suggested_record.is_none()));
    }

    #[cfg(unix)]
    #[test]
    fn managed_symlinks_match_and_bundled_scan_does_not_follow_external_directories() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        let real = temp.path().join("actual-tool");
        write(&real, "#!/bin/sh\nexit 99");
        std::fs::create_dir_all(&bin).unwrap();
        symlink(&real, bin.join("helper-cli")).unwrap();
        let skill = temp.path().join("skill");
        write(&skill.join("SKILL.md"), "Use `helper-cli --help`.");
        let outside = temp.path().join("outside");
        write(&outside.join("must-not-scan"), b"\x7fELFexternal");
        symlink(&outside, skill.join("external")).unwrap();
        let record = SkillTool {
            id: uuid::Uuid::new_v4().to_string(),
            name: "Helper".into(),
            executable: real.to_string_lossy().into(),
            version_args: vec!["--version".into()],
            linked_skills: vec!["skill".into()],
            source: ToolSource::Command {
                program: "helper-cli".into(),
                args: vec!["update".into()],
                repository: String::new(),
            },
            uninstall: None,
        };
        let result = discover(
            &[("skill".into(), skill)],
            &[bin],
            &[],
            std::slice::from_ref(&record),
        );
        assert_eq!(result.tools.len(), 1);
        assert_eq!(
            result.tools[0].managed_id.as_deref(),
            Some(record.id.as_str())
        );
    }

    #[test]
    fn oversized_skill_text_is_reported_and_does_not_hide_other_skills() {
        let temp = tempfile::tempdir().unwrap();
        let huge = temp.path().join("huge");
        write(&huge.join("SKILL.md"), vec![b'x'; TEXT_LIMIT as usize + 1]);
        let valid = temp.path().join("valid");
        write(
            &valid.join("SKILL.md"),
            "---\nrequirements: [missing-tool]\n---\n",
        );
        let result = discover(
            &[("huge".into(), huge), ("valid".into(), valid)],
            &[],
            &[],
            &[],
        );
        assert_eq!(result.warnings.len(), 1);
        assert_eq!(result.tools.len(), 1);
    }

    #[test]
    #[ignore = "read-only local Skill dependency scan; set CC_SWITCH_SKILL_TOOL_SCAN_ROOT"]
    fn scan_installed_local_skills() {
        let root = PathBuf::from(std::env::var("CC_SWITCH_SKILL_TOOL_SCAN_ROOT").unwrap());
        let skills: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.path().join("SKILL.md").is_file())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect();
        let mut paths: Vec<_> =
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
        paths.extend([
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ]);
        let result = discover(&skills, &paths, &[PathBuf::from("/Applications")], &[]);
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
        assert!(result
            .tools
            .iter()
            .any(|t| t.name == "agent-desktop" && t.owner == "npm"));
        assert!(result
            .tools
            .iter()
            .any(|t| t.name == "rex" && t.owner == "application"));
        assert!(result
            .tools
            .iter()
            .any(|t| t.name == "panda-dex-dumper" && t.owner == "bundled"));
    }
}
