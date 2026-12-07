//! Preview, revalidate and uninstall the installation actually used by a record.
//! Skills, records and user configuration are retained. Unknown binaries require
//! a user-configured uninstaller; no arbitrary file deletion is inferred.

use super::*;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillToolUninstallPlan {
    pub record: SkillTool,
    pub executable_path: String,
    pub real_path: String,
    pub program: String,
    pub args: Vec<String>,
    pub owned_path: Option<String>,
    pub affected_skills: Vec<String>,
    pub other_records: Vec<String>,
}

fn absolute_output(output: &str) -> Result<PathBuf, String> {
    let path = Path::new(output.trim());
    if !path.is_absolute() || !path.is_dir() {
        return Err(
            "The package manager did not return an existing absolute installation path".into(),
        );
    }
    path.canonicalize().map_err(|e| e.to_string())
}

fn normalized_python_package(package: &str) -> String {
    static SEPARATORS: LazyLock<Regex> = LazyLock::new(|| Regex::new("[-_.]+").unwrap());
    SEPARATORS
        .replace_all(&package.to_ascii_lowercase(), "-")
        .into_owned()
}

fn python_owned_path(root: &Path, real: &Path, package: &str, uv: bool) -> Result<PathBuf, String> {
    let name = normalized_python_package(package);
    let owned = root.join(&name).canonicalize().map_err(|e| e.to_string())?;
    if !real.starts_with(&owned) {
        return Err("The selected Python package environment does not own this executable".into());
    }
    let package_matches = if uv {
        let raw =
            std::fs::read_to_string(owned.join("uv-receipt.toml")).map_err(|e| e.to_string())?;
        let metadata: toml::Value = toml::from_str(&raw).map_err(|e| e.to_string())?;
        metadata
            .get("tool")
            .and_then(|t| t.get("requirements"))
            .and_then(|r| r.as_array())
            .is_some_and(|requirements| {
                requirements.iter().any(|r| {
                    r.get("name")
                        .and_then(|v| v.as_str())
                        .is_some_and(|p| normalized_python_package(p) == name)
                })
            })
    } else {
        let raw = std::fs::read(owned.join("pipx_metadata.json")).map_err(|e| e.to_string())?;
        let metadata: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
        metadata
            .pointer("/main_package/package")
            .and_then(|p| p.as_str())
            .is_some_and(|p| normalized_python_package(p) == name)
    };
    if !package_matches {
        return Err("The Python package installation receipt does not match this record".into());
    }
    Ok(owned)
}

fn uninstall_command(
    record: &SkillTool,
    executable: &Path,
    real: &Path,
) -> Result<(String, Vec<String>, Option<PathBuf>), String> {
    if let ToolSource::Command { .. } = &record.source {
        let command = record
            .uninstall
            .as_ref()
            .ok_or("Configure an explicit uninstall command for this standalone tool first")?;
        return Ok((
            resolve_program(&command.program)?.to_string_lossy().into(),
            command.args.clone(),
            None,
        ));
    }
    let (package, manager, kind) = package_source(&record.source).unwrap();
    let program = resolve_program(if manager.is_empty() { kind } else { manager })?
        .to_string_lossy()
        .to_string();
    let (args, owned) = match &record.source {
        ToolSource::Npm { .. } => {
            let prefix = npm_prefix(executable, package)?;
            let modules = if cfg!(windows) {
                "node_modules"
            } else {
                "lib/node_modules"
            };
            let owned = prefix
                .join(modules)
                .join(package)
                .canonicalize()
                .map_err(|e| e.to_string())?;
            // A verified shim can be outside the package; a native executable must be inside it.
            if !real.starts_with(&owned)
                && !matches!(
                    executable.extension().and_then(|e| e.to_str()),
                    Some("cmd" | "ps1")
                )
            {
                return Err("The npm package does not own this executable".into());
            }
            (
                vec![
                    "uninstall".into(),
                    "--global".into(),
                    "--prefix".into(),
                    prefix.to_string_lossy().into(),
                    package.into(),
                ],
                owned,
            )
        }
        ToolSource::Brew { .. } => {
            let output = run(
                &program,
                &["--prefix".into(), "--installed".into(), package.into()],
                20,
            )?;
            let owned = absolute_output(&output)?;
            if !real.starts_with(&owned) {
                return Err("The Homebrew formula does not own this executable".into());
            }
            (
                vec!["uninstall".into(), "--formula".into(), package.into()],
                owned,
            )
        }
        ToolSource::Pipx { .. } => {
            let output = run(
                &program,
                &["environment".into(), "--value".into(), "PIPX_HOME".into()],
                20,
            )?;
            let root = absolute_output(&output)?.join("venvs");
            let owned = python_owned_path(&root, real, package, false)?;
            (vec!["uninstall".into(), package.into()], owned)
        }
        ToolSource::Uv { .. } => {
            let output = run(&program, &["tool".into(), "dir".into()], 20)?;
            let owned = python_owned_path(&absolute_output(&output)?, real, package, true)?;
            (
                vec!["tool".into(), "uninstall".into(), package.into()],
                owned,
            )
        }
        ToolSource::Command { .. } => unreachable!(),
    };
    Ok((program, args, Some(owned)))
}

fn build_plan(record: SkillTool, records: &[SkillTool]) -> Result<SkillToolUninstallPlan, String> {
    validate_record(&record)?;
    let executable = resolve_program(&record.executable)?;
    let real = executable.canonicalize().map_err(|e| e.to_string())?;
    let (program, args, owned) = uninstall_command(&record, &executable, &real)?;
    let mut affected_skills = record.linked_skills.clone();
    let mut other_records = Vec::new();
    for other in records.iter().filter(|r| r.id != record.id) {
        if resolve_program(&other.executable)
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p == real || owned.as_ref().is_some_and(|root| p.starts_with(root)))
        {
            other_records.push(other.name.clone());
            affected_skills.extend(other.linked_skills.iter().cloned());
        }
    }
    affected_skills.sort();
    affected_skills.dedup();
    other_records.sort();
    other_records.dedup();
    Ok(SkillToolUninstallPlan {
        record,
        executable_path: executable.to_string_lossy().into(),
        real_path: real.to_string_lossy().into(),
        program,
        args,
        owned_path: owned.map(|p| p.to_string_lossy().into()),
        affected_skills,
        other_records,
    })
}

fn current_records() -> Result<Vec<SkillTool>, String> {
    let _guard = STORE_LOCK.lock().map_err(|e| e.to_string())?;
    read_records(&store_path())
}

fn plan_for_id(id: &str) -> Result<SkillToolUninstallPlan, String> {
    let records = current_records()?;
    let record = records
        .iter()
        .find(|r| r.id == id)
        .cloned()
        .ok_or("Tool record no longer exists")?;
    build_plan(record, &records)
}

#[tauri::command]
pub async fn plan_skill_tool_uninstall(id: String) -> Result<SkillToolUninstallPlan, String> {
    let _operation = Operation::begin(&id)?;
    tokio::task::spawn_blocking(move || plan_for_id(&id))
        .await
        .map_err(|e| e.to_string())?
}

fn verify_uninstalled(plan: &SkillToolUninstallPlan) -> Result<(), String> {
    let remaining = plan.owned_path.as_deref().unwrap_or(&plan.real_path);
    if Path::new(remaining).exists() {
        return Err(format!("The uninstall command finished but the selected installation still exists: {remaining}"));
    }
    Ok(())
}

fn execute_plan(
    expected: &SkillToolUninstallPlan,
    fresh: &SkillToolUninstallPlan,
) -> Result<String, String> {
    if fresh != expected {
        return Err("The tool record or installation changed. Review a new uninstall plan before continuing.".into());
    }
    let output = run(&fresh.program, &fresh.args, 300)?;
    verify_uninstalled(fresh)?;
    Ok(output)
}

#[tauri::command]
pub async fn uninstall_skill_tool(
    plan: SkillToolUninstallPlan,
) -> Result<SkillToolRunResult, String> {
    let _operation = Operation::begin(&plan.record.id)?;
    let record = plan.record.clone();
    let output = tokio::task::spawn_blocking(move || {
        let fresh = plan_for_id(&plan.record.id)?;
        execute_plan(&plan, &fresh)
    })
    .await
    .map_err(|e| e.to_string())??;
    let mut after = check(&record).await;
    if after.executable_path.is_none() {
        after.current_error = None;
    }
    // Keep the record so the user can reinstall later. Skill files and configuration are untouched.
    Ok(SkillToolRunResult {
        check: after,
        output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn npm_fixture(root: &Path) -> SkillTool {
        let modules = if cfg!(windows) {
            "node_modules"
        } else {
            "lib/node_modules"
        };
        let package = root.join(modules).join("desktop-helper");
        fixture(
            &package.join("package.json"),
            r#"{"name":"desktop-helper"}"#,
        );
        let exe = package.join("bin/helper");
        fixture(&exe, "#!/bin/sh\necho helper 1.0.0\n");
        let manager = root.join("npm-test");
        fixture(&manager, "#!/bin/sh\necho no change\n");
        SkillTool {
            id: uuid::Uuid::new_v4().to_string(),
            name: "Desktop".into(),
            executable: exe.to_string_lossy().into(),
            version_args: vec!["--version".into()],
            linked_skills: vec!["desktop-skill".into()],
            source: ToolSource::Npm {
                package: "desktop-helper".into(),
                manager: manager.to_string_lossy().into(),
                allow_scripts: Vec::new(),
            },
            uninstall: None,
        }
    }

    #[test]
    fn npm_uninstall_targets_the_verified_prefix_and_reports_shared_skills() {
        let temp = tempfile::tempdir().unwrap();
        let record = npm_fixture(&temp.path().join("a prefix with spaces"));
        let mut shared = record.clone();
        shared.id = uuid::Uuid::new_v4().to_string();
        shared.name = "Shared".into();
        shared.linked_skills = vec!["other-skill".into()];
        let plan = build_plan(record.clone(), &[record, shared]).unwrap();
        assert_eq!(plan.args[..3], ["uninstall", "--global", "--prefix"]);
        assert_eq!(
            Path::new(&plan.args[3]),
            temp.path()
                .join("a prefix with spaces")
                .canonicalize()
                .unwrap()
        );
        assert_eq!(plan.args[4], "desktop-helper");
        assert_eq!(plan.affected_skills, ["desktop-skill", "other-skill"]);
        assert_eq!(plan.other_records, ["Shared"]);
        assert!(verify_uninstalled(&plan).is_err());
        let mut wrong = plan.record.clone();
        if let ToolSource::Npm { package, .. } = &mut wrong.source {
            *package = "wrong-package".into();
        }
        assert!(build_plan(wrong, &[]).is_err());
    }

    #[test]
    fn python_uninstall_requires_matching_receipt_and_owning_environment() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let environment = root.join("my-tool");
        let exe = environment.join("bin/tool");
        fixture(&exe, "binary");
        fixture(
            &environment.join("pipx_metadata.json"),
            r#"{"main_package":{"package":"My_Tool"}}"#,
        );
        fixture(
            &environment.join("uv-receipt.toml"),
            "[tool]\nrequirements = [{name = 'my-tool'}]\n",
        );
        let real = exe.canonicalize().unwrap();
        assert!(python_owned_path(root, &real, "My.Tool", false).is_ok());
        assert!(python_owned_path(root, &real, "My.Tool", true).is_ok());
        assert!(python_owned_path(root, &root.join("someone-else"), "my-tool", true).is_err());
        fixture(
            &environment.join("pipx_metadata.json"),
            r#"{"main_package":{"package":"different"}}"#,
        );
        assert!(python_owned_path(root, &real, "my-tool", false).is_err());
        fixture(
            &environment.join("uv-receipt.toml"),
            "[tool]\nrequirements = [{name = 'different'}]\n",
        );
        assert!(python_owned_path(root, &real, "my-tool", true).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_successful_exit_without_removing_the_installation_is_not_success() {
        let temp = tempfile::tempdir().unwrap();
        let record = npm_fixture(temp.path());
        let plan = build_plan(record, &[]).unwrap();
        assert!(execute_plan(&plan, &plan)
            .unwrap_err()
            .contains("still exists"));
    }

    #[cfg(unix)]
    #[test]
    fn standalone_uninstall_is_explicit_and_keeps_unrelated_files() {
        let temp = tempfile::tempdir().unwrap();
        let mut record = npm_fixture(temp.path());
        record.source = ToolSource::Command {
            program: "/bin/echo".into(),
            args: vec!["update".into()],
            repository: String::new(),
        };
        assert!(build_plan(record.clone(), &[]).is_err());
        let unrelated = temp.path().join("SKILL.md");
        fixture(&unrelated, "keep Skill");
        record.uninstall = Some(SkillToolCommand {
            program: "/bin/rm".into(),
            args: vec![record.executable.clone()],
        });
        let plan = build_plan(record, &[]).unwrap();
        let mut stale = plan.clone();
        stale.args = vec![unrelated.to_string_lossy().into()];
        assert!(execute_plan(&stale, &plan).unwrap_err().contains("changed"));
        execute_plan(&plan, &plan).unwrap();
        assert!(unrelated.exists());
        assert!(!Path::new(&plan.real_path).exists());
        assert!(temp.path().join("npm-test").exists());
    }
}
