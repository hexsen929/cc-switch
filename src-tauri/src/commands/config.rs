use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;

use crate::app_config::AppType;
use crate::codex_config;
use crate::config::{self, ConfigStatus};
use crate::store::AppState;

#[tauri::command]
pub async fn get_config_status(
    state: State<'_, AppState>,
    app: String,
    workbuddy_edition: Option<crate::workbuddy_config::WorkBuddyEdition>,
) -> Result<ConfigStatus, String> {
    match AppType::from_str(&app)? {
        AppType::Claude => Ok(config::get_claude_config_status()),
        AppType::ClaudeDesktop => {
            let status = crate::claude_desktop_config::get_status(
                state.db.as_ref(),
                state.proxy_service.is_running().await,
            )?;
            Ok(ConfigStatus {
                exists: status.configured,
                path: status.config_library_path.unwrap_or_default(),
            })
        }
        AppType::Codex => {
            let auth_path = codex_config::get_codex_auth_path();
            let config_text = codex_config::read_codex_config_text().unwrap_or_default();
            let exists = auth_path.exists() || !config_text.trim().is_empty();
            let path = codex_config::get_codex_config_dir()
                .to_string_lossy()
                .to_string();

            Ok(ConfigStatus { exists, path })
        }
        AppType::Gemini => {
            let env_path = crate::gemini_config::get_gemini_env_path();
            let exists = env_path.exists();
            let path = crate::gemini_config::get_gemini_dir()
                .to_string_lossy()
                .to_string();

            Ok(ConfigStatus { exists, path })
        }
        AppType::GrokBuild => Ok(crate::grok_config::config_status()),
        AppType::OpenCode => {
            let config_path = crate::opencode_config::get_opencode_config_path()?;
            let exists = config_path.try_exists().map_err(|e| e.to_string())?;
            let path = crate::opencode_config::get_opencode_dir()
                .to_string_lossy()
                .to_string();

            Ok(ConfigStatus { exists, path })
        }
        AppType::OpenClaw => {
            let config_path = crate::openclaw_config::get_openclaw_config_path();
            let exists = config_path.exists();
            let path = crate::openclaw_config::get_openclaw_dir()
                .to_string_lossy()
                .to_string();

            Ok(ConfigStatus { exists, path })
        }
        AppType::Hermes => {
            let config_path = crate::hermes_config::get_hermes_config_path();
            let exists = config_path.exists();
            let path = crate::hermes_config::get_hermes_dir()
                .to_string_lossy()
                .to_string();

            Ok(ConfigStatus { exists, path })
        }
        AppType::Dsh => {
            let file = crate::dsh_config::config_path();
            Ok(ConfigStatus {
                exists: file.exists(),
                path: file.to_string_lossy().to_string(),
            })
        }
        AppType::Kimi => {
            let file = crate::kimi_config::config_path();
            Ok(ConfigStatus {
                exists: file.exists(),
                path: file.to_string_lossy().to_string(),
            })
        }
        AppType::Mcode => {
            let file = crate::mcode_config::config_path();
            Ok(ConfigStatus {
                exists: file.exists(),
                path: file.parent().unwrap().to_string_lossy().into_owned(),
            })
        }
        AppType::Pi => {
            let config_path = crate::pi_config::get_pi_models_path()?;
            let path = crate::pi_config::get_pi_agent_dir()?
                .to_string_lossy()
                .to_string();
            Ok(ConfigStatus {
                exists: config_path.exists(),
                path,
            })
        }
        AppType::Agy => Ok(crate::agy_config::config_status()),
        AppType::Omp => {
            let config_path = crate::omp_config::get_omp_models_path()?;
            let path = crate::omp_config::get_omp_agent_dir()?
                .to_string_lossy()
                .to_string();
            Ok(ConfigStatus {
                exists: config_path.exists(),
                path,
            })
        }
        AppType::Copilot => {
            let dir = crate::copilot_config::copilot_dir();
            Ok(ConfigStatus {
                exists: dir.exists(),
                path: dir.to_string_lossy().into_owned(),
            })
        }
        AppType::WorkBuddy => {
            let directory = workbuddy_edition
                .map(crate::workbuddy_config::data_dir_for)
                .unwrap_or_else(crate::workbuddy_config::data_dir);
            Ok(ConfigStatus {
                exists: directory.join("models.json").exists()
                    || crate::workbuddy_config::dir_has_workbuddy_data(&directory),
                path: directory.to_string_lossy().into_owned(),
            })
        }
        AppType::Codebuddy => Ok(ConfigStatus {
            exists: crate::codebuddy_config::config_path().exists()
                || crate::codebuddy_config::settings_path().exists(),
            path: crate::codebuddy_config::data_dir()
                .to_string_lossy()
                .into_owned(),
        }),
        AppType::Qoder => {
            let directory = crate::qoder_config::data_dir(crate::qoder_config::current_edition());
            Ok(ConfigStatus {
                exists: directory.join("settings.json").exists(),
                path: directory.to_string_lossy().into_owned(),
            })
        }
        AppType::ZCode => {
            let provider_config = crate::zcode_config::get_zcode_provider_config_path();
            Ok(ConfigStatus {
                exists: provider_config.exists(),
                path: crate::zcode_config::get_zcode_dir()
                    .to_string_lossy()
                    .into_owned(),
            })
        }
        AppType::StepCode => {
            let config_path = crate::stepcode_config::get_stepcode_models_path()?;
            let path = crate::stepcode_config::get_stepcode_config_root()?
                .to_string_lossy()
                .to_string();
            Ok(ConfigStatus {
                exists: config_path.exists(),
                path,
            })
        }
    }
}

/// 本机有没有装这个桌面应用（只查应用本体，不看配置文件）。
#[tauri::command]
pub async fn is_desktop_app_installed(
    app: String,
    workbuddy_edition: Option<crate::workbuddy_config::WorkBuddyEdition>,
) -> Result<bool, String> {
    match AppType::from_str(&app)? {
        AppType::WorkBuddy => {
            let edition =
                workbuddy_edition.unwrap_or_else(crate::workbuddy_config::current_edition);
            tokio::task::spawn_blocking(move || crate::workbuddy_config::is_app_installed(edition))
                .await
                .map_err(|e| format!("检测 {} 失败: {e}", edition.display_name()))
        }
        AppType::ZCode => tokio::task::spawn_blocking(|| crate::desktop_app::is_installed("ZCode"))
            .await
            .map_err(|e| format!("检测 ZCode 失败: {e}")),
        other => Err(format!("{} 不支持桌面应用检测", other.as_str())),
    }
}

#[tauri::command]
pub async fn get_agy_desktop_status() -> Result<crate::desktop_app::DesktopAppStatus, String> {
    tokio::task::spawn_blocking(crate::agy_config::desktop_status)
        .await
        .map_err(|e| format!("检测 Antigravity 桌面应用失败: {e}"))
}

#[tauri::command]
pub async fn get_grokbuild_desktop_status(
) -> Result<crate::grok_desktop::GrokBuildDesktopStatus, String> {
    tokio::task::spawn_blocking(crate::grok_desktop::desktop_status)
        .await
        .map_err(|e| format!("检测 Grok Build 桌面应用失败: {e}"))
}

#[tauri::command]
pub async fn get_dsh_desktop_status() -> Result<crate::desktop_app::DesktopAppStatus, String> {
    tokio::task::spawn_blocking(crate::dsh_config::desktop_status)
        .await
        .map_err(|e| format!("检测 DeepSeek Harness 桌面应用失败: {e}"))
}

#[tauri::command]
pub async fn get_opencode_desktop_status() -> Result<crate::desktop_app::DesktopAppStatus, String> {
    tokio::task::spawn_blocking(crate::opencode_config::desktop_status)
        .await
        .map_err(|e| format!("检测 OpenCode 桌面应用失败: {e}"))
}

/// 开着网关、会压过 CC Switch 设置的 Antigravity 系统级配置的路径；没有则为 `None`。
/// 只返回路径，文件里的地址和 Key 不出后端。
#[tauri::command]
pub async fn get_agy_admin_gateway_path() -> Result<Option<String>, String> {
    tokio::task::spawn_blocking(|| {
        crate::agy_config::admin_gateway_path().map(|path| path.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| format!("检测 Antigravity 系统级配置失败: {e}"))
}

#[tauri::command]
pub async fn get_config_dir(
    app: String,
    qoder_edition: Option<crate::qoder_config::QoderEdition>,
    workbuddy_edition: Option<crate::workbuddy_config::WorkBuddyEdition>,
) -> Result<String, String> {
    if app == "qoder" {
        if let Some(edition) = qoder_edition {
            return Ok(crate::qoder_config::data_dir(edition)
                .to_string_lossy()
                .into_owned());
        }
    }
    if app == "workbuddy" {
        if let Some(edition) = workbuddy_edition {
            return Ok(crate::workbuddy_config::data_dir_for(edition)
                .to_string_lossy()
                .into_owned());
        }
    }
    Ok(app_config_dir(&app)?.to_string_lossy().to_string())
}

/// 每个应用的配置目录（设置页显示的默认/生效路径）。
fn app_config_dir(app: &str) -> Result<std::path::PathBuf, String> {
    let dir = match AppType::from_str(app)? {
        AppType::Claude => config::get_claude_config_dir(),
        AppType::ClaudeDesktop => crate::claude_desktop_config::get_config_library_path()?,
        AppType::Codex => codex_config::get_codex_config_dir(),
        AppType::Gemini => crate::gemini_config::get_gemini_dir(),
        AppType::GrokBuild => crate::grok_config::get_grok_config_dir(),
        AppType::OpenCode => crate::opencode_config::get_opencode_dir(),
        AppType::OpenClaw => crate::openclaw_config::get_openclaw_dir(),
        AppType::Hermes => crate::hermes_config::get_hermes_dir(),
        AppType::Pi => crate::pi_config::get_pi_agent_dir()?,
        AppType::Dsh => crate::dsh_config::data_dir(),
        AppType::Kimi => crate::kimi_config::data_dir(),
        AppType::Omp => crate::omp_config::get_omp_agent_dir()?,
        AppType::Mcode => crate::mcode_config::config_path()
            .parent()
            .unwrap()
            .to_path_buf(),
        AppType::Agy => crate::agy_config::effective_config_dir(),
        AppType::Copilot => crate::copilot_config::copilot_dir(),
        AppType::WorkBuddy => crate::workbuddy_config::data_dir(),
        AppType::Codebuddy => crate::codebuddy_config::data_dir(),
        AppType::ZCode => crate::zcode_config::get_zcode_dir(),
        AppType::Qoder => crate::qoder_config::data_dir(crate::qoder_config::current_edition()),
        AppType::StepCode => crate::stepcode_config::get_stepcode_config_root()?,
    };

    Ok(dir)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CodexInstructionsFileState {
    Valid,
    Missing,
    NotFile,
    Unreadable,
    Empty,
    Invalid,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstructionsFileStatus {
    pub configured_path: String,
    pub resolved_path: String,
    pub state: CodexInstructionsFileState,
    pub exists: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub readable: bool,
    pub size_bytes: Option<u64>,
    pub modified_at: Option<u64>,
    pub sha256: Option<String>,
    pub error: Option<String>,
}

impl CodexInstructionsFileStatus {
    fn new(configured_path: String, resolved_path: PathBuf) -> Self {
        Self {
            configured_path,
            resolved_path: resolved_path.to_string_lossy().to_string(),
            state: CodexInstructionsFileState::Invalid,
            exists: false,
            is_file: false,
            is_symlink: false,
            readable: false,
            size_bytes: None,
            modified_at: None,
            sha256: None,
            error: None,
        }
    }
}

fn resolve_codex_instructions_path(configured_path: &str, config_dir: &Path) -> PathBuf {
    let path = PathBuf::from(configured_path);
    let resolved = if path.is_absolute() {
        path
    } else {
        config_dir.join(path)
    };

    resolved.components().collect()
}

fn validated_codex_instructions_path(
    configured_path: &str,
    config_dir: &Path,
) -> Result<PathBuf, String> {
    let configured_path = configured_path.trim();
    if configured_path.is_empty() {
        return Err("Model instructions file path is empty".to_string());
    }

    Ok(resolve_codex_instructions_path(configured_path, config_dir))
}

fn read_codex_instructions_file_at(
    configured_path: &str,
    config_dir: &Path,
) -> Result<Option<String>, String> {
    let resolved_path = validated_codex_instructions_path(configured_path, config_dir)?;
    match std::fs::read_to_string(&resolved_path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "Failed to read Codex model instructions file {}: {error}",
            resolved_path.display()
        )),
    }
}

fn write_codex_instructions_file_at(
    configured_path: &str,
    content: &str,
    config_dir: &Path,
) -> Result<CodexInstructionsFileStatus, String> {
    let resolved_path = validated_codex_instructions_path(configured_path, config_dir)?;

    match std::fs::symlink_metadata(&resolved_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let target_path = std::fs::canonicalize(&resolved_path).map_err(|error| {
                format!(
                    "Failed to resolve Codex model instructions symlink {}: {error}",
                    resolved_path.display()
                )
            })?;
            let target_metadata = std::fs::metadata(&target_path).map_err(|error| {
                format!(
                    "Failed to inspect Codex model instructions symlink target {}: {error}",
                    target_path.display()
                )
            })?;
            if !target_metadata.is_file() {
                return Err(format!(
                    "Codex model instructions path is not a file: {}",
                    resolved_path.display()
                ));
            }
            crate::config::write_text_file(&target_path, content)
                .map_err(|error| error.to_string())?;
        }
        Ok(metadata) if !metadata.is_file() => {
            return Err(format!(
                "Codex model instructions path is not a file: {}",
                resolved_path.display()
            ));
        }
        Ok(_) => {
            crate::config::write_text_file(&resolved_path, content)
                .map_err(|error| error.to_string())?;
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            crate::config::write_text_file(&resolved_path, content)
                .map_err(|error| error.to_string())?;
        }
        Err(error) => {
            return Err(format!(
                "Failed to inspect Codex model instructions file {}: {error}",
                resolved_path.display()
            ));
        }
    }

    Ok(inspect_codex_instructions_file_at(
        configured_path,
        config_dir,
    ))
}

fn delete_codex_instructions_file_at(
    configured_path: &str,
    config_dir: &Path,
) -> Result<bool, String> {
    let resolved_path = validated_codex_instructions_path(configured_path, config_dir)?;
    let metadata = match std::fs::symlink_metadata(&resolved_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "Failed to inspect Codex model instructions file {}: {error}",
                resolved_path.display()
            ));
        }
    };

    let file_type = metadata.file_type();
    if !file_type.is_file() && !file_type.is_symlink() {
        return Err(format!(
            "Codex model instructions path is not a file: {}",
            resolved_path.display()
        ));
    }

    std::fs::remove_file(&resolved_path).map_err(|error| {
        format!(
            "Failed to delete Codex model instructions file {}: {error}",
            resolved_path.display()
        )
    })?;
    Ok(true)
}

fn set_file_access_error(status: &mut CodexInstructionsFileStatus, error: std::io::Error) {
    status.state = match error.kind() {
        ErrorKind::NotFound => CodexInstructionsFileState::Missing,
        ErrorKind::PermissionDenied => CodexInstructionsFileState::Unreadable,
        _ => CodexInstructionsFileState::Invalid,
    };
    status.error = Some(error.to_string());
}

fn inspect_codex_instructions_file_at(
    configured_path: &str,
    config_dir: &Path,
) -> CodexInstructionsFileStatus {
    let configured_path = configured_path.trim().to_string();
    let resolved_path = resolve_codex_instructions_path(&configured_path, config_dir);
    let mut status = CodexInstructionsFileStatus::new(configured_path, resolved_path.clone());

    if status.configured_path.is_empty() {
        status.error = Some("Model instructions file path is empty".to_string());
        return status;
    }

    let link_metadata = match std::fs::symlink_metadata(&resolved_path) {
        Ok(metadata) => metadata,
        Err(error) => {
            set_file_access_error(&mut status, error);
            return status;
        }
    };

    status.exists = true;
    status.is_symlink = link_metadata.file_type().is_symlink();
    let metadata = if status.is_symlink {
        match std::fs::metadata(&resolved_path) {
            Ok(metadata) => metadata,
            Err(error) => {
                set_file_access_error(&mut status, error);
                return status;
            }
        }
    } else {
        link_metadata
    };

    status.is_file = metadata.is_file();
    status.size_bytes = Some(metadata.len());
    status.modified_at = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs());

    if !status.is_file {
        status.state = CodexInstructionsFileState::NotFile;
        status.error = Some("Configured path does not point to a file".to_string());
        return status;
    }

    let bytes = match std::fs::read(&resolved_path) {
        Ok(bytes) => bytes,
        Err(error) => {
            status.state = CodexInstructionsFileState::Unreadable;
            status.error = Some(error.to_string());
            return status;
        }
    };

    status.readable = true;
    status.sha256 = Some(format!("{:x}", Sha256::digest(&bytes)));
    match std::str::from_utf8(&bytes) {
        Ok(content) if content.trim().is_empty() => {
            status.state = CodexInstructionsFileState::Empty;
        }
        Ok(_) => {
            status.state = CodexInstructionsFileState::Valid;
        }
        Err(error) => {
            status.state = CodexInstructionsFileState::Invalid;
            status.error = Some(format!(
                "Model instructions file is not valid UTF-8: {error}"
            ));
        }
    }

    status
}

#[tauri::command]
pub async fn inspect_codex_instructions_file(
    configured_path: String,
) -> Result<CodexInstructionsFileStatus, String> {
    let config_dir = codex_config::get_codex_config_dir();
    tauri::async_runtime::spawn_blocking(move || {
        inspect_codex_instructions_file_at(&configured_path, &config_dir)
    })
    .await
    .map_err(|error| format!("Failed to inspect Codex model instructions file: {error}"))
}

#[tauri::command]
pub async fn read_codex_instructions_file(
    configured_path: String,
) -> Result<Option<String>, String> {
    let config_dir = codex_config::get_codex_config_dir();
    tauri::async_runtime::spawn_blocking(move || {
        read_codex_instructions_file_at(&configured_path, &config_dir)
    })
    .await
    .map_err(|error| format!("Failed to read Codex model instructions file: {error}"))?
}

#[tauri::command]
pub async fn write_codex_instructions_file(
    configured_path: String,
    content: String,
) -> Result<CodexInstructionsFileStatus, String> {
    let config_dir = codex_config::get_codex_config_dir();
    tauri::async_runtime::spawn_blocking(move || {
        write_codex_instructions_file_at(&configured_path, &content, &config_dir)
    })
    .await
    .map_err(|error| format!("Failed to write Codex model instructions file: {error}"))?
}

#[tauri::command]
pub async fn delete_codex_instructions_file(configured_path: String) -> Result<bool, String> {
    let config_dir = codex_config::get_codex_config_dir();
    tauri::async_runtime::spawn_blocking(move || {
        delete_codex_instructions_file_at(&configured_path, &config_dir)
    })
    .await
    .map_err(|error| format!("Failed to delete Codex model instructions file: {error}"))?
}

#[tauri::command]
pub async fn pick_directory(
    app: AppHandle,
    #[allow(non_snake_case)] defaultPath: Option<String>,
) -> Result<Option<String>, String> {
    let initial = defaultPath
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty());

    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut builder = app.dialog().file();
        if let Some(path) = initial {
            builder = builder.set_directory(path);
        }
        builder.blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("弹出目录选择器失败: {e}"))?;

    match result {
        Some(file_path) => {
            let resolved = file_path
                .simplified()
                .into_path()
                .map_err(|e| format!("解析选择的目录失败: {e}"))?;
            Ok(Some(resolved.to_string_lossy().to_string()))
        }
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn open_app_config_folder(handle: AppHandle) -> Result<bool, String> {
    let config_dir = config::get_app_config_dir();

    if !config_dir.exists() {
        std::fs::create_dir_all(&config_dir).map_err(|e| format!("创建目录失败: {e}"))?;
    }

    crate::host_open::open_path(&handle, &config_dir)
        .map_err(|e| format!("打开文件夹失败: {e}"))?;

    Ok(true)
}

/// 在文件管理器中定位应用诊断日志 cc-switch.log；文件还没生成时打开日志目录
#[tauri::command]
pub async fn reveal_app_log_file() -> Result<bool, String> {
    let log_dir = crate::panic_hook::get_log_dir();
    let log_file = log_dir.join("cc-switch.log");

    let target = if log_file.exists() {
        log_file
    } else {
        std::fs::create_dir_all(&log_dir).map_err(|e| format!("创建目录失败: {e}"))?;
        log_dir
    };

    tauri_plugin_opener::reveal_item_in_dir(&target).map_err(|e| format!("打开文件夹失败: {e}"))?;

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{
        delete_codex_instructions_file_at, get_config_dir, inspect_codex_instructions_file_at,
        read_codex_instructions_file_at, write_codex_instructions_file_at,
        CodexInstructionsFileState,
    };
    use crate::{qoder_config::QoderEdition, test_support::TestHome};
    use std::path::PathBuf;

    #[test]
    fn inspect_codex_instructions_file_resolves_relative_valid_file() {
        let temp = tempfile::tempdir().expect("create temp directory");
        std::fs::write(
            temp.path().join("instructions.md"),
            "Use concise answers.\n",
        )
        .expect("write instructions file");

        let status = inspect_codex_instructions_file_at("./instructions.md", temp.path());

        assert_eq!(status.state, CodexInstructionsFileState::Valid);
        assert!(status.exists);
        assert!(status.is_file);
        assert!(status.readable);
        assert_eq!(status.size_bytes, Some(21));
        assert_eq!(status.sha256.as_deref().map(str::len), Some(64));
        assert_eq!(
            PathBuf::from(status.resolved_path),
            temp.path().join("instructions.md")
        );
    }

    #[test]
    fn inspect_codex_instructions_file_distinguishes_invalid_states() {
        let temp = tempfile::tempdir().expect("create temp directory");
        std::fs::create_dir(temp.path().join("directory")).expect("create directory");
        std::fs::write(temp.path().join("empty.md"), "  \n")
            .expect("write empty instructions file");
        std::fs::write(temp.path().join("invalid.md"), [0xff, 0xfe])
            .expect("write invalid instructions file");

        let missing = inspect_codex_instructions_file_at("missing.md", temp.path());
        let not_file = inspect_codex_instructions_file_at("directory", temp.path());
        let empty = inspect_codex_instructions_file_at("empty.md", temp.path());
        let invalid = inspect_codex_instructions_file_at("invalid.md", temp.path());

        assert_eq!(missing.state, CodexInstructionsFileState::Missing);
        assert!(!missing.exists);
        assert_eq!(not_file.state, CodexInstructionsFileState::NotFile);
        assert!(not_file.exists);
        assert!(!not_file.is_file);
        assert_eq!(empty.state, CodexInstructionsFileState::Empty);
        assert!(empty.readable);
        assert_eq!(invalid.state, CodexInstructionsFileState::Invalid);
        assert!(invalid.readable);
        assert!(invalid.error.is_some());
    }

    #[test]
    fn codex_instructions_file_crud_uses_config_dir_for_relative_paths() {
        let temp = tempfile::tempdir().expect("create temp directory");

        assert_eq!(
            read_codex_instructions_file_at("./nested/instructions.md", temp.path())
                .expect("read missing file"),
            None
        );

        let status = write_codex_instructions_file_at(
            "./nested/instructions.md",
            "Use concise answers.\n",
            temp.path(),
        )
        .expect("write instructions file");
        assert_eq!(status.state, CodexInstructionsFileState::Valid);
        assert_eq!(
            read_codex_instructions_file_at("./nested/instructions.md", temp.path())
                .expect("read instructions file")
                .as_deref(),
            Some("Use concise answers.\n")
        );

        assert!(
            delete_codex_instructions_file_at("./nested/instructions.md", temp.path())
                .expect("delete instructions file")
        );
        assert!(
            !delete_codex_instructions_file_at("./nested/instructions.md", temp.path())
                .expect("delete missing instructions file")
        );
    }

    #[test]
    fn codex_instructions_file_write_and_delete_reject_directories() {
        let temp = tempfile::tempdir().expect("create temp directory");
        std::fs::create_dir(temp.path().join("directory")).expect("create directory");

        assert!(write_codex_instructions_file_at("directory", "content", temp.path()).is_err());
        assert!(delete_codex_instructions_file_at("directory", temp.path()).is_err());
        assert!(temp.path().join("directory").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn codex_instructions_symlink_edit_preserves_target_and_delete_removes_link_only() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().expect("create temp directory");
        let target = temp.path().join("target.md");
        let link = temp.path().join("instructions.md");
        std::fs::write(&target, "old").expect("write target");
        symlink(&target, &link).expect("create symlink");

        write_codex_instructions_file_at("instructions.md", "new", temp.path())
            .expect("write through symlink");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert!(link.is_symlink());

        assert!(
            delete_codex_instructions_file_at("instructions.md", temp.path())
                .expect("delete symlink")
        );
        assert!(!link.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn qoder_directory_query_can_target_an_unsaved_edition() {
        let home = TestHome::new();
        let global = home
            .path()
            .join("qoder-global")
            .to_string_lossy()
            .into_owned();
        let cn = home.path().join("qoder-cn").to_string_lossy().into_owned();
        let mut settings = crate::settings::get_settings();
        settings.qoder_edition = Some(QoderEdition::Global);
        settings.qoder_config_dir = Some(global.clone());
        settings.qoder_cn_config_dir = Some(cn.clone());
        crate::settings::update_settings(settings).unwrap();

        for (requested, expected) in [
            (Some(QoderEdition::Cn), &cn),
            (Some(QoderEdition::Global), &global),
            (None, &global),
        ] {
            assert_eq!(
                get_config_dir("qoder".into(), requested, None)
                    .await
                    .unwrap(),
                *expected
            );
        }
        assert_eq!(crate::qoder_config::current_edition(), QoderEdition::Global);

        let mut settings = crate::settings::get_settings();
        settings.qoder_edition = Some(QoderEdition::Cn);
        crate::settings::update_settings(settings).unwrap();
        assert_eq!(
            get_config_dir("qoder".into(), None, None).await.unwrap(),
            cn
        );
        assert_eq!(
            get_config_dir("qoder".into(), Some(QoderEdition::Global), None)
                .await
                .unwrap(),
            global
        );
        assert_eq!(crate::qoder_config::current_edition(), QoderEdition::Cn);
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn workbuddy_directory_query_can_target_an_unsaved_edition() {
        let home = TestHome::new();
        let cn = home
            .path()
            .join("workbuddy-cn")
            .to_string_lossy()
            .into_owned();
        let global = home
            .path()
            .join("workbuddy-ai")
            .to_string_lossy()
            .into_owned();
        let mut settings = crate::settings::get_settings();
        settings.workbuddy_edition = Some(crate::workbuddy_config::WorkBuddyEdition::Cn);
        settings.workbuddy_config_dir = Some(cn.clone());
        settings.workbuddy_ai_config_dir = Some(global.clone());
        crate::settings::update_settings(settings).unwrap();

        for (requested, expected) in [
            (
                Some(crate::workbuddy_config::WorkBuddyEdition::Global),
                &global,
            ),
            (Some(crate::workbuddy_config::WorkBuddyEdition::Cn), &cn),
            (None, &cn),
        ] {
            assert_eq!(
                get_config_dir("workbuddy".into(), None, requested)
                    .await
                    .unwrap(),
                *expected
            );
        }
        assert_eq!(
            crate::workbuddy_config::current_edition(),
            crate::workbuddy_config::WorkBuddyEdition::Cn
        );

        let mut settings = crate::settings::get_settings();
        settings.workbuddy_edition = Some(crate::workbuddy_config::WorkBuddyEdition::Global);
        crate::settings::update_settings(settings).unwrap();
        assert_eq!(
            get_config_dir("workbuddy".into(), None, None)
                .await
                .unwrap(),
            global
        );
        assert_eq!(
            get_config_dir(
                "workbuddy".into(),
                None,
                Some(crate::workbuddy_config::WorkBuddyEdition::Cn),
            )
            .await
            .unwrap(),
            cn
        );
        assert_eq!(
            crate::workbuddy_config::current_edition(),
            crate::workbuddy_config::WorkBuddyEdition::Global
        );
    }
}
