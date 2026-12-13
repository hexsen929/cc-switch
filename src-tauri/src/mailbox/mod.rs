//! Local agent mailbox. Only the HTTP transport can post. Only the desktop
//! can change policy or delete messages. Client selection uses normal MCP sync.
mod protocol;
mod storage;

use crate::{
    app_config::{AppType, McpApps, McpServer},
    proxy::{gateway_auth::is_loopback_ip, server::listen_socket_addr},
    services::McpService,
    settings,
    store::AppState,
    AppError,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};
use storage::{Channel, Page, Scope};
use tokio::sync::{Mutex, Notify};

pub(crate) use protocol::handle_mcp;
pub(crate) const MCP_PATH: &str = "/mcp/cc-switch/mailbox";
const ID: &str = "cc-switch-mailbox";
const TOOLS: [&str; 4] = ["list_channels", "post", "read", "wait"];
static CHANGED: Notify = Notify::const_new();
static CONFIG_LOCK: Mutex<()> = Mutex::const_new(());

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MailboxConfig {
    pub enabled: bool,
    retention_days: u16,
    disabled_tools: BTreeSet<String>,
}

impl Default for MailboxConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            retention_days: 14,
            disabled_tools: BTreeSet::new(),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailboxView {
    config: MailboxConfig,
    endpoint: Option<String>,
    running: bool,
}

fn endpoint(address: &str, port: u16) -> Option<String> {
    let mut socket = listen_socket_addr(address, port).ok()?;
    match socket.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => socket.set_ip(Ipv4Addr::LOCALHOST.into()),
        IpAddr::V6(ip) if ip.is_unspecified() => socket.set_ip(Ipv6Addr::LOCALHOST.into()),
        ip if !is_loopback_ip(ip) => return None,
        _ => {}
    }
    Some(format!("http://{socket}{MCP_PATH}"))
}

async fn view(state: &AppState) -> Result<MailboxView, String> {
    let status = state.proxy_service.get_status().await?;
    let url = if status.running {
        endpoint(&status.address, status.port)
    } else {
        let proxy = state.proxy_service.get_config().await?;
        endpoint(&proxy.listen_address, proxy.listen_port)
    };
    Ok(MailboxView {
        config: settings::mailbox_config(),
        endpoint: url,
        running: status.running,
    })
}

#[tauri::command]
pub async fn get_mailbox_config(state: tauri::State<'_, AppState>) -> Result<MailboxView, String> {
    view(&state).await
}

async fn ensure_running(state: &AppState) -> Result<String, String> {
    let current = view(state).await?;
    let unavailable = "Mailbox requires a loopback or wildcard gateway listener";
    let url = current.endpoint.ok_or(unavailable)?;
    if current.running {
        return Ok(url);
    }
    let started = state.proxy_service.start().await?;
    endpoint(&started.address, started.port).ok_or_else(|| unavailable.to_owned())
}

#[tauri::command]
pub async fn set_mailbox_config(
    state: tauri::State<'_, AppState>,
    config: MailboxConfig,
) -> Result<MailboxView, String> {
    let _guard = CONFIG_LOCK.lock().await;
    if !(1..=365).contains(&config.retention_days)
        || config
            .disabled_tools
            .iter()
            .any(|tool| !TOOLS.contains(&tool.as_str()))
    {
        return Err("Invalid Mailbox retention or tool selection".into());
    }
    if config.enabled {
        ensure_running(&state).await?;
    }
    settings::set_mailbox_config(config)?;
    CHANGED.notify_waiters();
    cleanup().await;
    view(&state).await
}

fn install(state: &AppState, url: String, apps: Vec<String>) -> Result<(), AppError> {
    let mut selected = McpApps::default();
    for name in apps {
        let app: AppType = name.parse()?;
        selected.set_enabled_for(&app, true);
        if !selected.is_enabled_for(&app) {
            return Err(AppError::InvalidInput("Unsupported MCP client".into()));
        }
    }
    if selected.enabled_apps().is_empty() {
        return Err(AppError::InvalidInput(
            "Select at least one MCP client".into(),
        ));
    }

    let rows = state.db.get_mcp_server_rows()?;
    let mut server = if let Some(previous) = rows.get(ID)? {
        // A user-created server may have the same id. Never repurpose it or
        // overwrite a custom transport (including its headers).
        let local = previous.server["url"]
            .as_str()
            .and_then(|v| v.strip_prefix("http://"))
            .and_then(|v| v.strip_suffix(MCP_PATH))
            .and_then(|v| v.parse::<std::net::SocketAddr>().ok())
            .is_some_and(|addr| is_loopback_ip(addr.ip()));
        if !local
            || previous.server["type"] != "http"
            || !previous.tags.iter().any(|s| s == "mailbox")
        {
            return Err(AppError::Conflict(
                "An unrelated MCP already uses cc-switch-mailbox".into(),
            ));
        }
        previous.clone()
    } else {
        let discovery = McpService::scan_unmanaged(state)?;
        if discovery.servers.iter().any(|s| s.id == ID) {
            return Err(AppError::Conflict(
                "An unmanaged MCP already uses cc-switch-mailbox".into(),
            ));
        }
        McpServer {
            id: ID.into(),
            name: "CC Switch Mailbox".into(),
            server: json!({"type":"http"}),
            apps: McpApps::default(),
            description: None,
            homepage: None,
            docs: None,
            tags: vec!["mailbox".into()],
        }
    };
    server.apps = selected;
    server.server["url"] = url.into();
    McpService::upsert_server(state, server)
}

#[tauri::command]
pub async fn add_mailbox_to_apps(
    state: tauri::State<'_, AppState>,
    apps: Vec<String>,
) -> Result<(), String> {
    let _guard = CONFIG_LOCK.lock().await;
    if !settings::mailbox_config().enabled {
        return Err("Enable Mailbox first".into());
    }
    let url = ensure_running(&state).await?;
    let state = state.inner().clone();
    tokio::task::spawn_blocking(move || install(&state, url, apps))
        .await
        .map_err(|_| "Mailbox installation interrupted".to_owned())?
        .map_err(String::from)
}

#[tauri::command]
pub async fn list_mailbox_channels() -> Result<Vec<Channel>, String> {
    if !storage::path().try_exists().map_err(|e| e.to_string())? {
        return Ok(vec![]);
    }
    storage::run(None, |db| storage::list(db, None))
        .await
        .map_err(String::from)
}

#[tauri::command]
pub async fn read_mailbox_channel(
    folder: String,
    channel: String,
    before: Option<i64>,
) -> Result<Page, String> {
    storage::run(None, move |db| {
        Scope { folder, channel }.read(db, None, before, 50)
    })
    .await
    .map_err(String::from)
}

#[tauri::command]
pub async fn delete_mailbox_messages(
    folder: String,
    channel: String,
    id: Option<i64>,
    through: i64,
) -> Result<usize, String> {
    storage::run(None, move |db| {
        Scope { folder, channel }.delete(db, id, through)
    })
    .await
    .map_err(String::from)
}

async fn cleanup() {
    if storage::path().exists() && storage::run(None, |_| Ok(())).await.is_err() {
        log::warn!("Mailbox expiration could not run; retrying on next access");
    }
}

pub(crate) fn start_maintenance() {
    tauri::async_runtime::spawn(async {
        loop {
            cleanup().await;
            tokio::time::sleep(Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(test)]
mod tests;
