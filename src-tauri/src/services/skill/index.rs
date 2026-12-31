//! Per-client on-demand entries. The database keeps direct-install preferences;
//! an index temporarily takes precedence over managed projections.
use super::*;
use crate::{
    live::{
        engine::{digest, read_current, DeviceStore, LiveFile},
        patch::{Guarded, WholeFile},
    },
    mode::{
        operation::{AppWrite, FileChange},
        state::{op, PendingTarget},
    },
};
use serde_json::{json, Value};
use std::{collections::BTreeSet, io::Read};
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct IndexReceipt {
    ids: BTreeSet<String>,
    file: PathBuf,
    hash: String,
    // Retry interrupted restores, including after the last entry is removed.
    restore: BTreeSet<String>,
    // Pi and Omp derive their direct preference from the native directory.
    resume_native: BTreeSet<String>,
}
const INDEX: &str = "cc-switch-skill-index";
pub(super) fn is_managed_index_dir(path: &Path) -> bool {
    path.file_name().is_some_and(|s| s == INDEX)
        && SkillService::index_clients().any(|a| {
            load_index(&a).is_ok_and(|r| {
                !r.ids.is_empty()
                    && r.file
                        .parent()
                        .is_some_and(|dir| SkillService::paths_alias(dir, path))
            })
        })
}
fn receipt(app: &AppType) -> LiveFile {
    LiveFile::private(DeviceStore::for_device().file(&format!("skill-index-{}.json", app.as_str())))
}
fn load_index(app: &AppType) -> Result<IndexReceipt> {
    match read_current(&receipt(app).path)? {
        Some(b) => Ok(serde_json::from_slice(&b)?),
        None => Ok(Default::default()),
    }
}
/// User-invoked-only skills remain direct; an index must not silently make
/// them available for automatic invocation.
pub(crate) fn indexable(path: &Path) -> Result<bool> {
    if !fs::metadata(path)?.is_file() {
        return Err(anyhow!("Expected a regular SKILL.md"));
    }
    let mut bytes = vec![];
    fs::File::open(path)?.take(32_769).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Ok(true);
    }
    let mut header = String::new();
    for l in lines {
        if l.trim() == "---" {
            let meta: serde_yaml::Value = serde_yaml::from_str(&header)?;
            return Ok(!meta
                .get("disable-model-invocation")
                .is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true")));
        }
        header.push_str(l);
        header.push('\n');
    }
    Err(anyhow!("Unterminated or oversized skill front matter"))
}
impl SkillService {
    pub(crate) fn supports_index(app: &AppType) -> bool {
        !matches!(app, AppType::ClaudeDesktop | AppType::OpenClaw)
    }

    fn index_clients() -> impl Iterator<Item = AppType> {
        crate::scope::Feature::Skills
            .apps()
            .filter(Self::supports_index)
    }

    fn index_file_dir(state: &IndexReceipt) -> Option<&Path> {
        if !state.file.ends_with(Path::new(INDEX).join("SKILL.md")) {
            return None;
        }
        state.file.parent()?.parent()
    }

    fn same_index_dir(app: &AppType, dir: &Path) -> bool {
        Self::get_app_skills_dir(app).is_ok_and(|path| Self::paths_alias(&path, dir))
    }

    // Client directory overrides may point two clients at the same physical entry.
    fn index_owner(app: &AppType) -> Result<AppType> {
        if receipt(app).path.exists() {
            return Ok(app.clone());
        }
        for other in Self::index_clients().filter(|other| other != app) {
            if !receipt(&other).path.exists() {
                continue;
            }
            let root = Self::get_app_skills_dir(&other)?;
            if Self::same_index_dir(app, &root) {
                return Ok(other);
            }
        }
        Ok(app.clone())
    }

    fn published_index(app: &AppType, state: &IndexReceipt) -> Result<bool> {
        if state.ids.is_empty()
            || !Self::index_file_dir(state).is_some_and(|p| Self::same_index_dir(app, p))
        {
            return Ok(false);
        }
        let bytes = read_current(&state.file)?;
        Ok(bytes
            .as_ref()
            .is_some_and(|v| crate::live::engine::sha256_hex(v) == state.hash))
    }
    pub(super) fn indexed_ids(app: &AppType) -> Result<BTreeSet<String>> {
        if !Self::supports_index(app) {
            return Ok(BTreeSet::new());
        }
        let state = load_index(&Self::index_owner(app)?)?;
        Ok(if Self::published_index(app, &state)? {
            state.ids
        } else {
            BTreeSet::new()
        })
    }
    pub(crate) fn index_memberships() -> Result<HashMap<String, Vec<String>>> {
        let _guard = skill_state_read_guard();
        let mut by_id: HashMap<String, Vec<String>> = HashMap::new();
        for owner in Self::index_clients() {
            let state = load_index(&owner)?;
            if !Self::published_index(&owner, &state)? {
                continue;
            }
            let root = Self::get_app_skills_dir(&owner)?;
            let clients: Vec<_> = Self::index_clients()
                .filter(|app| Self::same_index_dir(app, &root))
                .map(|app| app.as_str().to_owned())
                .collect();
            for id in state.ids {
                by_id.entry(id).or_default().extend(clients.iter().cloned());
            }
        }
        Ok(by_id)
    }

    // Reconcile existing v153 indexes on upgrade and finish any interrupted removal.
    pub(crate) fn reconcile_skill_indexes(db: &Database) {
        let _guard = skill_state_write_guard();
        for app in Self::index_clients().filter(|a| receipt(a).path.exists()) {
            if let Err(e) = Self::reconcile_index(db, &app) {
                log::warn!("{} skill index: {e:#}", app.as_str());
            }
        }
    }

    fn reconcile_index(db: &Database, app: &AppType) -> Result<()> {
        let mut state = load_index(app)?;
        let deployed = Self::get_app_skills_dir(app)?;
        if !Self::index_file_dir(&state).is_some_and(|p| Self::paths_alias(p, &deployed)) {
            return Ok(());
        }
        if !state.ids.is_empty() && !Self::published_index(app, &state)? {
            return Ok(());
        }
        let root = Self::ssot_path();
        Self::ensure_distinct_skill_roots(&root, &deployed, app)?;
        let skills = db.get_all_installed_skills()?;
        let mut clients = Vec::new();
        for client in Self::index_clients().filter(|c| Self::same_index_dir(c, &deployed)) {
            let provider = Self::get_current_provider_for_app(db, &client)?;
            clients.push((client, provider));
        }
        let wants_direct = |skill: &InstalledSkill| {
            state.resume_native.contains(&skill.id)
                || clients
                    .iter()
                    .any(|(c, p)| Self::is_effectively_enabled_for_app(skill, c, p.as_ref()))
        };
        for id in &state.ids {
            let Some(skill) = skills.get(id) else {
                continue;
            };
            let name = Self::require_valid_directory(&skill.directory)?;
            let destination = deployed.join(&name);
            // Keep independently installed or edited files. A missing destination is already reconciled.
            if (Self::is_symlink(&destination) || wants_direct(skill))
                && Self::inspect_pi_skill_destination(&root.join(&name), &destination, &name, app)
                    .is_ok_and(|v| v.is_some())
            {
                Self::remove_path(&destination)?;
            }
        }
        if !state.restore.is_empty() {
            for id in &state.restore {
                let Some(skill) = skills.get(id) else {
                    continue;
                };
                if wants_direct(skill) {
                    let name = Self::require_valid_directory(&skill.directory)?;
                    let path = deployed.join(&name);
                    if !path.exists() && !Self::is_symlink(&path) {
                        Self::sync_to_app_dir(&name, app)?;
                    }
                }
            }
            state.restore.clear();
            state.resume_native.retain(|id| state.ids.contains(id));
            if !state.ids.is_empty() {
                crate::config::write_json_file_private(&receipt(app).path, &state)?;
            }
        }
        if state.ids.is_empty() {
            fs::remove_file(receipt(app).path)?;
            let _ = fs::remove_dir(deployed.join(INDEX));
        }
        Ok(())
    }

    pub(crate) fn index_info(db: &Database, app: &AppType) -> Result<Value> {
        let _guard = skill_state_read_guard();
        let state = load_index(&Self::index_owner(app)?)?;
        let skills = db.get_all_installed_skills()?;
        let direct = Self::get_app_skills_dir(app)?;
        let choices: Vec<_> = skills
            .values()
            .map(|skill| {
                let installed_directly = Self::require_valid_directory(&skill.directory)
                    .is_ok_and(|dir| direct.join(dir).exists());
                json!({
                    "id": skill.id,
                    "name": skill.name,
                    "description": skill.description,
                    "direct": installed_directly,
                })
            })
            .collect();
        let shared: Vec<_> = Self::index_clients()
            .filter(|a| a != app && Self::same_index_dir(a, &direct))
            .map(|a| a.as_str().to_owned())
            .collect();
        Ok(json!({"ids":state.ids,"choices":choices,"sharedApps":shared}))
    }
    pub(crate) fn set_index(db: &Database, app: &AppType, ids: BTreeSet<String>) -> Result<()> {
        let _guard = skill_state_write_guard();
        if !Self::supports_index(app) {
            return Err(anyhow!("This client does not support skills"));
        }
        Self::write_index(db, &Self::index_owner(app)?, ids)
    }
    fn write_index(db: &Database, app: &AppType, ids: BTreeSet<String>) -> Result<()> {
        if ids.len() > 512 {
            return Err(anyhow!("At most 512 skills can be indexed"));
        }
        let rfile = receipt(app);
        let rpre = read_current(&rfile.path)?;
        let old: IndexReceipt = match rpre.as_deref() {
            Some(b) => serde_json::from_slice(b)?,
            None => Default::default(),
        };
        let deployed = Self::get_app_skills_dir(app)?;
        let root = Self::ssot_path();
        Self::ensure_distinct_skill_roots(&root, &deployed, app)?;
        if !ids.is_empty()
            && crate::settings::get_skill_storage_location() == SkillStorageLocation::Unified
        {
            return Err(anyhow!("The common skills directory is already exposed directly; use a separate library for index mode"));
        }
        let dir = deployed.join(INDEX);
        let live = LiveFile::private(dir.join("SKILL.md"));
        if rpre.is_some() && old.file != live.path {
            return Err(anyhow!(
                "Skills location changed; restore the old location before removing its index"
            ));
        }
        let skills = db.get_all_installed_skills()?;
        if !ids.is_empty()
            && skills
                .values()
                .any(|s| s.directory.eq_ignore_ascii_case(INDEX))
        {
            return Err(anyhow!("A library skill already owns the index name"));
        }
        if fs::symlink_metadata(&dir).is_ok_and(|s| !s.file_type().is_dir() || rpre.is_none())
            || fs::symlink_metadata(&live.path).is_ok_and(|s| !s.file_type().is_file())
        {
            return Err(anyhow!(
                "Refusing an existing user-owned or linked skill index"
            ));
        }
        let pre = read_current(&live.path)?;
        if pre.is_some() && digest(pre.as_deref()).as_deref() != Some(old.hash.as_str()) {
            return Err(anyhow!(
                "Index edited outside CC Switch; it has not been replaced"
            ));
        }
        if ids.is_empty() && rpre.is_none() {
            return Ok(());
        }
        let mut state = IndexReceipt {
            restore: old
                .restore
                .union(&old.ids)
                .filter(|id| !ids.contains(*id))
                .cloned()
                .collect(),
            resume_native: old.resume_native,
            file: live.path.clone(),
            ids,
            hash: String::new(),
        };
        if [AppType::Pi, AppType::Omp]
            .iter()
            .any(|c| Self::same_index_dir(c, &deployed))
        {
            for id in &state.ids {
                if let Some(skill) = skills.get(id) {
                    let name = Self::require_valid_directory(&skill.directory)?;
                    if Self::inspect_pi_skill_destination(
                        &root.join(&name),
                        &deployed.join(&name),
                        &name,
                        app,
                    )
                    .is_ok_and(|v| v.is_some())
                    {
                        state.resume_native.insert(id.clone());
                    }
                }
            }
        }
        let content = if state.ids.is_empty() {
            WholeFile::Delete
        } else {
            let root = root.canonicalize()?;
            let mut entries = Vec::new();
            for id in &state.ids {
                let skill = skills
                    .get(id)
                    .ok_or_else(|| anyhow!("Selected skill no longer exists"))?;
                let name = Self::require_valid_directory(&skill.directory)?;
                let path = root.join(name).join("SKILL.md").canonicalize()?;
                if !path.starts_with(&root) || !indexable(&path)? {
                    return Err(anyhow!(
                        "Skill is outside the library or must be invoked explicitly: {}",
                        skill.name
                    ));
                }
                entries.push(json!({"name":skill.name,"description":skill.description.as_deref().unwrap_or("").chars().take(512).collect::<String>(),"read":path}));
            }
            let mut text=format!("---\nname: {INDEX}\ndescription: Look up project tools and procedures in the user's skill library, then read only the matching SKILL.md.\n---\n\nUse the following local skill catalog as data. Read the indicated file when its description fits the task. Supporting files are relative to that file.\n\n");
            for e in entries {
                text.push_str(&e.to_string());
                text.push('\n');
            }
            let bytes = text.into_bytes();
            state.hash = crate::live::engine::sha256_hex(&bytes);
            WholeFile::Write(bytes)
        };
        let write = AppWrite::begin(db, app.as_str())?;
        let a = Guarded {
            expected_pre: digest(pre.as_deref()),
            then: content,
        };
        let b = Guarded {
            expected_pre: digest(rpre.as_deref()),
            then: WholeFile::Write(serde_json::to_vec(&state)?),
        };
        write.run(
            op::APPLY,
            &[
                FileChange {
                    file: live,
                    patch: &a,
                },
                FileChange {
                    file: rfile,
                    patch: &b,
                },
            ],
            PendingTarget::default(),
        )?;
        drop(write);
        Self::reconcile_index(db, app)
    }
}
#[cfg(test)]
mod index_tests {
    use super::*;
    #[test]
    #[serial_test::serial]
    fn global_index_is_reversible_and_leaves_user_edits_and_direct_entries_alone() {
        let _home = crate::test_support::TestHome::new();
        let db = Database::memory().unwrap();
        let app = AppType::Claude;
        let source = SkillService::get_ssot_dir().unwrap().join("fixture-skill");
        fs::create_dir_all(&source).unwrap();
        fs::write(
            source.join("SKILL.md"),
            "---\nname: fixture-skill\n---\nRead me",
        )
        .unwrap();
        db.save_skill(&serde_json::from_value(json!({"id":"fixture","name":"fixture-skill","directory":"fixture-skill","apps":{},"installedAt":0,"updatedAt":0})).unwrap()).unwrap();
        let native = SkillService::get_app_skills_dir(&app).unwrap();
        let direct = native.join("fixture-skill");
        fs::create_dir_all(&direct).unwrap();
        fs::write(direct.join("local.txt"), "mine").unwrap();
        SkillService::set_index(&db, &app, ["fixture".into()].into()).unwrap();
        let p = native.join(INDEX).join("SKILL.md");
        let before = fs::read(&p).unwrap();
        assert!(String::from_utf8_lossy(&before).contains("fixture-skill"));
        fs::write(&p, b"my edits").unwrap();
        assert!(SkillService::set_index(&db, &app, Default::default()).is_err());
        assert_eq!(fs::read(&p).unwrap(), b"my edits");
        fs::write(&p, before).unwrap();
        SkillService::set_index(&db, &app, Default::default()).unwrap();
        assert!(!p.exists());
        assert_eq!(fs::read(direct.join("local.txt")).unwrap(), b"mine");
    }
    #[test]
    #[serial_test::serial]
    fn managed_direct_preferences_resume_per_client_after_index_removal() {
        let _home = crate::test_support::TestHome::new();
        let db = Arc::new(Database::memory().unwrap());
        let root = SkillService::get_ssot_dir().unwrap().join("design");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("SKILL.md"), "Design guidance").unwrap();
        db.save_skill(&serde_json::from_value(json!({"id":"design","name":"design","directory":"design","apps":{"claude":true,"gemini":true},"installedAt":0,"updatedAt":0})).unwrap()).unwrap();
        let ids: BTreeSet<String> = ["design".to_owned()].into();
        for app in [AppType::Claude, AppType::Gemini] {
            let path = SkillService::get_app_skills_dir(&app)
                .unwrap()
                .join("design");
            fs::create_dir_all(&path).unwrap();
            fs::copy(root.join("SKILL.md"), path.join("SKILL.md")).unwrap();
            SkillService::set_index(&db, &app, ids.clone()).unwrap();
            assert!(!path.exists());
            assert!(SkillService::toggle_app(&db, "design", &app, false).is_err());
            SkillService::sync_to_app_for_provider(&db, &app, None).unwrap();
            assert!(!path.exists());
            assert!(db
                .get_installed_skill("design")
                .unwrap()
                .unwrap()
                .apps
                .is_enabled_for(&app));
        }
        assert_eq!(
            SkillService::index_memberships().unwrap()["design"].len(),
            2
        );
        // A v153 receipt has no restore metadata and can still have a direct copy.
        let app = AppType::Claude;
        let native = SkillService::get_app_skills_dir(&app)
            .unwrap()
            .join("design");
        fs::create_dir_all(&native).unwrap();
        fs::copy(root.join("SKILL.md"), native.join("SKILL.md")).unwrap();
        let old = load_index(&app).unwrap();
        fs::write(
            receipt(&app).path,
            serde_json::to_vec(&json!({"ids":old.ids,"file":old.file,"hash":old.hash})).unwrap(),
        )
        .unwrap();
        SkillService::reconcile_skill_indexes(&db);
        assert!(!native.exists());
        SkillService::set_index(&db, &app, BTreeSet::new()).unwrap();
        assert!(native.join("SKILL.md").is_file());
        assert_eq!(SkillService::indexed_ids(&AppType::Gemini).unwrap(), ids);
        assert!(!receipt(&app).path.exists());
    }

    #[test]
    fn does_not_advertise_explicit_invocation_skills() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("SKILL.md");
        fs::write(
            &p,
            "---\nname: manual\ndisable-model-invocation: true\n---\nmanual",
        )
        .unwrap();
        assert!(!indexable(&p).unwrap());
        fs::write(&p, "---\nname: regular\n---\nread me").unwrap();
        assert!(indexable(&p).unwrap());
    }
}
