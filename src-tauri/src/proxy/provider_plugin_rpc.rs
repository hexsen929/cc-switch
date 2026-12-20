//! Asynchronous stdio RPC transport for gateway Provider plugins.
//!
//! A plugin process speaks newline-delimited JSON on stdout. Requests use
//! `{id, method, params}`; replies use `{id, result}` or `{id, error}`. A
//! streaming call first emits `{id, event: "head", status, headers}`, then
//! zero or more `{id, event: "chunk", data: "<base64>"}` frames, followed by
//! `{id, result: null}`. Stderr is kept separate from the protocol stream.
//!
//! The stdout dispatcher routes frames by request id. Each request has a small
//! bounded queue, so a slow downstream reader eventually stops the dispatcher
//! and applies pipe backpressure to the plugin. Stream consumers return credit
//! only after taking a decoded chunk. Dropping an unfinished request sends an
//! `abort` notification and schedules host termination as a fallback; the
//! owning manager must start a fresh process before the next call.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    io,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bytes::Bytes;
use futures::Stream;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{broadcast, mpsc, watch, Mutex},
    time,
};

const MAX_RPC_FRAME_BYTES: usize = 1024 * 1024;
const MAX_RPC_HEADERS_BYTES: usize = 64 * 1024;
const MAX_RPC_HEADER_COUNT: usize = 256;
const MAX_RPC_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_RPC_IN_FLIGHT: usize = 64;
const REQUEST_QUEUE_CAPACITY: usize = 2;
const CANCEL_GRACE_PERIOD: Duration = Duration::from_millis(500);

pub type ProviderPluginByteStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, io::Error>> + Send + 'static>>;

#[derive(Debug, Error)]
pub enum ProviderPluginRpcError {
    #[error("failed to start Provider plugin process: {0}")]
    Spawn(#[source] io::Error),
    #[error("Provider plugin RPC host has stopped: {0}")]
    HostStopped(String),
    #[error("Provider plugin RPC timed out")]
    Timeout,
    #[error("Provider plugin RPC frame is invalid: {0}")]
    InvalidFrame(String),
    #[error("Provider plugin returned an RPC error: {0}")]
    Remote(String),
    #[error("Provider plugin response exceeded its size limit")]
    ResponseTooLarge,
    #[error("Provider plugin has too many in-flight requests")]
    TooManyRequests,
}

enum WriterMessage {
    Frame(Value),
}

struct HostInner {
    writer: mpsc::Sender<WriterMessage>,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    closed: watch::Receiver<Option<String>>,
    kill: watch::Sender<bool>,
    events: broadcast::Sender<Value>,
    next_id: AtomicU64,
    timeout: Duration,
}

/// A running plugin subprocess. Cloning this value shares the process and
/// supports concurrent request ids; dropping the final clone closes stdin and
/// terminates the child.
#[derive(Clone)]
pub struct ProviderPluginRpcHost {
    inner: Arc<HostInner>,
}

impl ProviderPluginRpcHost {
    /// Start a long-lived stdio RPC host. Callers should pass an explicit,
    /// minimal environment (for example PATH and a plugin-owned HOME) because
    /// plugin processes execute with the application's user privileges.
    pub fn launch(
        program: &OsStr,
        args: &[OsString],
        env: &[(OsString, OsString)],
        timeout: Duration,
    ) -> Result<Self, ProviderPluginRpcError> {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .envs(env.iter().cloned())
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = command.spawn().map_err(ProviderPluginRpcError::Spawn)?;
        let stdin = child.stdin.take().ok_or_else(|| {
            ProviderPluginRpcError::HostStopped("plugin stdin is unavailable".into())
        })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            ProviderPluginRpcError::HostStopped("plugin stdout is unavailable".into())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            ProviderPluginRpcError::HostStopped("plugin stderr is unavailable".into())
        })?;

        let child = Arc::new(Mutex::new(child));
        let pending = Arc::new(Mutex::new(HashMap::new()));
        let (writer, writer_rx) = mpsc::channel::<WriterMessage>(32);
        let (closed_tx, closed) = watch::channel(None);
        let (kill, kill_rx) = watch::channel(false);
        let (events, _) = broadcast::channel(128);

        spawn_writer(
            stdin,
            writer_rx,
            child.clone(),
            kill_rx.clone(),
            closed_tx.clone(),
        );
        spawn_reader(
            stdout,
            pending.clone(),
            events.clone(),
            kill.clone(),
            closed_tx.clone(),
        );
        spawn_stderr_reader(stderr);
        spawn_child_monitor(child, kill_rx, closed_tx);

        Ok(Self {
            inner: Arc::new(HostInner {
                writer,
                pending,
                closed,
                kill,
                events,
                next_id: AtomicU64::new(1),
                timeout,
            }),
        })
    }

    /// Subscribe to uncorrelated plugin events such as `auth`, `log`, or
    /// `toast`. Consumers should avoid logging event payloads because they may
    /// contain account metadata.
    pub fn subscribe_events(&self) -> broadcast::Receiver<Value> {
        self.inner.events.subscribe()
    }

    pub fn is_open(&self) -> bool {
        self.inner.closed.borrow().is_none()
    }

    pub fn terminate(&self) {
        self.inner.kill.send_replace(true);
    }

    /// Call a regular request/response RPC method.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ProviderPluginRpcError> {
        let (id, mut receiver) = self.register_request().await?;
        let mut guard = RequestGuard::new(self.clone(), id);
        self.send_frame(json!({"id": id, "method": method, "params": params}))
            .await?;

        let mut closed = self.inner.closed.clone();
        let frame = self.receive_frame(&mut receiver, &mut closed).await?;
        if frame.get("id").and_then(Value::as_u64) != Some(id) {
            return Err(ProviderPluginRpcError::InvalidFrame(
                "response id does not match the pending request".into(),
            ));
        }
        if let Some(error) = frame.get("error") {
            guard.complete();
            return Err(ProviderPluginRpcError::Remote(rpc_error_text(error)));
        }
        let result = frame.get("result").cloned().ok_or_else(|| {
            ProviderPluginRpcError::InvalidFrame("response has no result or error".into())
        })?;
        guard.complete();
        Ok(result)
    }

    /// Start a streaming RPC and return as soon as response headers arrive.
    /// The body stream is demand driven; consuming a chunk returns that amount
    /// of credit to the plugin. Dropping the stream sends `abort` and schedules
    /// process termination if the plugin does not honor cancellation.
    pub async fn stream(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u16, BTreeMap<String, String>, ProviderPluginByteStream), ProviderPluginRpcError>
    {
        let (id, mut receiver) = self.register_request().await?;
        let guard = RequestGuard::new(self.clone(), id);
        self.send_frame(json!({"id": id, "method": method, "params": params}))
            .await?;

        let mut closed = self.inner.closed.clone();
        loop {
            let frame = self.receive_frame(&mut receiver, &mut closed).await?;
            if frame.get("id").and_then(Value::as_u64) != Some(id) {
                return Err(ProviderPluginRpcError::InvalidFrame(
                    "response id does not match the pending request".into(),
                ));
            }
            if let Some(error) = frame.get("error") {
                return Err(ProviderPluginRpcError::Remote(rpc_error_text(error)));
            }
            match frame.get("event").and_then(Value::as_str) {
                Some("head") => {
                    let status = frame
                        .get("status")
                        .and_then(Value::as_u64)
                        .and_then(|value| u16::try_from(value).ok())
                        .filter(|status| (100..=599).contains(status))
                        .ok_or_else(|| {
                            ProviderPluginRpcError::InvalidFrame(
                                "stream head has an invalid status".into(),
                            )
                        })?;
                    let headers = parse_headers(frame.get("headers"))?;
                    let body = RpcBodyState {
                        id,
                        receiver,
                        closed,
                        guard: Some(guard),
                        host: self.clone(),
                        timeout: self.inner.timeout,
                        received_bytes: 0,
                        completed: false,
                    };
                    let body = async_stream::stream! {
                        let mut body = body;
                        let mut consumed_credit = 0usize;
                        loop {
                            let credit = std::mem::take(&mut consumed_credit);
                            if credit > 0 {
                                if let Err(error) = body.host.send_notification(json!({
                                    "method": "credit",
                                    "params": {"id": body.id, "n": credit}
                                })).await {
                                    yield Err(io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()));
                                    break;
                                }
                            }
                            let next = tokio::select! {
                                changed = body.closed.changed() => {
                                    let message = if changed.is_ok() {
                                        body.closed.borrow().clone().unwrap_or_else(|| "plugin host stopped".into())
                                    } else {
                                        "plugin host stopped".into()
                                    };
                                    yield Err(io::Error::new(io::ErrorKind::BrokenPipe, message));
                                    break;
                                }
                                received = time::timeout(body.timeout, body.receiver.recv()) => received,
                            };
                            let frame = match next {
                                Err(_) => {
                                    yield Err(io::Error::new(io::ErrorKind::TimedOut, "Provider plugin stream timed out"));
                                    break;
                                }
                                Ok(Some(frame)) => frame,
                                Ok(None) => {
                                    yield Err(io::Error::new(io::ErrorKind::BrokenPipe, "Provider plugin stream ended unexpectedly"));
                                    break;
                                }
                            };
                            if let Some(error) = frame.get("error") {
                                body.completed = true;
                                if let Some(guard) = body.guard.as_mut() {
                                    guard.complete();
                                }
                                yield Err(io::Error::other(rpc_error_text(error)));
                                break;
                            }
                            match frame.get("event").and_then(Value::as_str) {
                                Some("chunk") => {
                                    let encoded = match frame.get("data").and_then(Value::as_str) {
                                        Some(data) => data,
                                        None => {
                                            yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin chunk has no data"));
                                            break;
                                        }
                                    };
                                    let bytes = match BASE64.decode(encoded) {
                                        Ok(bytes) => bytes,
                                        Err(_) => {
                                            yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin chunk is not valid base64"));
                                            break;
                                        }
                                    };
                                    body.received_bytes = body.received_bytes.saturating_add(bytes.len());
                                    if body.received_bytes > MAX_RPC_RESPONSE_BYTES {
                                        yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin response exceeded its size limit"));
                                        break;
                                    }
                                    // Credit is returned only when the consumer polls
                                    // again, after it has taken ownership of this chunk.
                                    consumed_credit = bytes.len();
                                    yield Ok(Bytes::from(bytes));
                                }
                                Some("head") => {
                                    yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin sent more than one stream head"));
                                    break;
                                }
                                Some(_) => {
                                    yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin sent an unsupported stream event"));
                                    break;
                                }
                                None if frame.get("result").is_some() => {
                                    body.completed = true;
                                    if let Some(guard) = body.guard.as_mut() {
                                        guard.complete();
                                    }
                                    break;
                                }
                                None => {
                                    yield Err(io::Error::new(io::ErrorKind::InvalidData, "Provider plugin stream frame has no event or result"));
                                    break;
                                }
                            }
                        }
                    };
                    return Ok((status, headers, Box::pin(body) as ProviderPluginByteStream));
                }
                None if frame.get("result").is_some() => {
                    return Err(ProviderPluginRpcError::InvalidFrame(
                        "stream completed before response headers".into(),
                    ));
                }
                Some(_) => {
                    return Err(ProviderPluginRpcError::InvalidFrame(
                        "unexpected stream event before response headers".into(),
                    ));
                }
                None => {
                    return Err(ProviderPluginRpcError::InvalidFrame(
                        "stream response has no event or result".into(),
                    ));
                }
            }
        }
    }

    async fn register_request(
        &self,
    ) -> Result<(u64, mpsc::Receiver<Value>), ProviderPluginRpcError> {
        self.ensure_open()?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        if id == u64::MAX {
            self.inner.kill.send_replace(true);
            return Err(ProviderPluginRpcError::HostStopped(
                "request id space exhausted".into(),
            ));
        }
        let (sender, receiver) = mpsc::channel(REQUEST_QUEUE_CAPACITY);
        let mut pending = self.inner.pending.lock().await;
        if pending.len() >= MAX_RPC_IN_FLIGHT {
            return Err(ProviderPluginRpcError::TooManyRequests);
        }
        pending.insert(id, sender);
        Ok((id, receiver))
    }

    async fn send_frame(&self, frame: Value) -> Result<(), ProviderPluginRpcError> {
        self.ensure_open()?;
        self.inner
            .writer
            .send(WriterMessage::Frame(frame))
            .await
            .map_err(|_| self.closed_error())
    }

    async fn send_notification(&self, frame: Value) -> Result<(), ProviderPluginRpcError> {
        self.send_frame(frame).await
    }

    async fn receive_frame(
        &self,
        receiver: &mut mpsc::Receiver<Value>,
        closed: &mut watch::Receiver<Option<String>>,
    ) -> Result<Value, ProviderPluginRpcError> {
        tokio::select! {
            result = time::timeout(self.inner.timeout, receiver.recv()) => match result {
                Err(_) => Err(ProviderPluginRpcError::Timeout),
                Ok(None) => Err(self.closed_error()),
                Ok(Some(frame)) => Ok(frame),
            },
            changed = closed.changed() => {
                let _ = changed;
                Err(self.closed_error())
            }
        }
    }

    fn ensure_open(&self) -> Result<(), ProviderPluginRpcError> {
        match self.inner.closed.borrow().as_ref() {
            Some(reason) => Err(ProviderPluginRpcError::HostStopped(reason.clone())),
            None => Ok(()),
        }
    }

    fn closed_error(&self) -> ProviderPluginRpcError {
        ProviderPluginRpcError::HostStopped(
            self.inner
                .closed
                .borrow()
                .clone()
                .unwrap_or_else(|| "plugin host stopped".into()),
        )
    }

    fn cancel_request(&self, id: u64) {
        let _ = self.inner.writer.try_send(WriterMessage::Frame(json!({
            "method": "abort",
            "params": {"id": id}
        })));
        // The standard protocol's abort is cooperative. Terminating the child
        // after a short grace period guarantees request resources are released
        // when a plugin ignores it. A host that sends its terminal frame is
        // removed by the stdout dispatcher and remains usable.
        let kill = self.inner.kill.clone();
        let pending = self.inner.pending.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                time::sleep(CANCEL_GRACE_PERIOD).await;
                if pending.lock().await.contains_key(&id) {
                    kill.send_replace(true);
                }
            });
        } else {
            kill.send_replace(true);
        }
    }
}

struct RuntimeHostEntry {
    content_sha256: String,
    host: ProviderPluginRpcHost,
}

/// Process-wide manager for enabled plugin hosts. Processes are reused for
/// their plugin id and package hash so OAuth sessions and refresh state can
/// survive individual RPC calls. Replacing or disabling a plugin invalidates
/// its entry, and the last host handle closing ends the child process.
pub struct ProviderPluginRuntimeManager {
    hosts: StdMutex<HashMap<String, RuntimeHostEntry>>,
}

impl ProviderPluginRuntimeManager {
    pub fn global() -> &'static Self {
        static MANAGER: OnceLock<ProviderPluginRuntimeManager> = OnceLock::new();
        MANAGER.get_or_init(|| ProviderPluginRuntimeManager {
            hosts: StdMutex::new(HashMap::new()),
        })
    }

    pub fn host_for(
        &self,
        plugin_id: &str,
        plugin: &crate::proxy::provider_plugins::InstalledProviderPlugin,
    ) -> Result<ProviderPluginRpcHost, ProviderPluginRpcError> {
        if !plugin.enabled || !plugin.granted_permissions.process_execution {
            return Err(ProviderPluginRpcError::HostStopped(
                "plugin process execution has not been granted".into(),
            ));
        }
        let runtime = plugin.bundle.manifest.runtime.as_ref().ok_or_else(|| {
            ProviderPluginRpcError::HostStopped("plugin has no stdio runtime".into())
        })?;
        let mut hosts = self.hosts.lock().map_err(|_| {
            ProviderPluginRpcError::HostStopped("plugin runtime manager is unavailable".into())
        })?;
        if let Some(entry) = hosts.get(plugin_id) {
            if entry.content_sha256 == plugin.content_sha256 && entry.host.is_open() {
                return Ok(entry.host.clone());
            }
        }
        if let Some(entry) = hosts.remove(plugin_id) {
            entry.host.terminate();
        }
        let args: Vec<OsString> = runtime.args.iter().map(OsString::from).collect();
        let plugin_dir = crate::config::get_app_config_dir()
            .join("provider-plugins")
            .join(plugin_id);
        std::fs::create_dir_all(&plugin_dir).map_err(|error| {
            ProviderPluginRpcError::HostStopped(format!(
                "plugin data directory could not be created: {error}"
            ))
        })?;
        let mut env = vec![(
            OsString::from("PATH"),
            std::env::var_os("PATH").unwrap_or_default(),
        )];
        #[cfg(windows)]
        {
            env.push((OsString::from("USERPROFILE"), plugin_dir.as_os_str().into()));
            env.push((OsString::from("APPDATA"), plugin_dir.as_os_str().into()));
        }
        #[cfg(not(windows))]
        {
            env.push((OsString::from("HOME"), plugin_dir.as_os_str().into()));
            env.push((
                OsString::from("XDG_CONFIG_HOME"),
                plugin_dir.as_os_str().into(),
            ));
            env.push((
                OsString::from("XDG_DATA_HOME"),
                plugin_dir.as_os_str().into(),
            ));
        }
        let host = ProviderPluginRpcHost::launch(
            OsStr::new(&runtime.command),
            &args,
            &env,
            Duration::from_secs(120),
        )?;
        hosts.insert(
            plugin_id.to_owned(),
            RuntimeHostEntry {
                content_sha256: plugin.content_sha256.clone(),
                host: host.clone(),
            },
        );
        Ok(host)
    }

    pub fn invalidate(&self, plugin_id: &str) {
        if let Ok(mut hosts) = self.hosts.lock() {
            if let Some(entry) = hosts.remove(plugin_id) {
                entry.host.terminate();
            }
        }
    }

    pub fn terminate_all(&self) {
        if let Ok(mut hosts) = self.hosts.lock() {
            for (_, entry) in hosts.drain() {
                entry.host.terminate();
            }
        }
    }
}

struct RequestGuard {
    host: ProviderPluginRpcHost,
    id: u64,
    completed: bool,
}

impl RequestGuard {
    fn new(host: ProviderPluginRpcHost, id: u64) -> Self {
        Self {
            host,
            id,
            completed: false,
        }
    }

    fn complete(&mut self) {
        self.completed = true;
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.host.cancel_request(self.id);
        }
    }
}

struct RpcBodyState {
    id: u64,
    receiver: mpsc::Receiver<Value>,
    closed: watch::Receiver<Option<String>>,
    guard: Option<RequestGuard>,
    host: ProviderPluginRpcHost,
    timeout: Duration,
    received_bytes: usize,
    completed: bool,
}

impl Drop for RpcBodyState {
    fn drop(&mut self) {
        if !self.completed {
            // Dropping the guard sends abort and schedules process cleanup.
            self.guard.take();
        }
    }
}

fn parse_headers(raw: Option<&Value>) -> Result<BTreeMap<String, String>, ProviderPluginRpcError> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    let object = raw.as_object().ok_or_else(|| {
        ProviderPluginRpcError::InvalidFrame("stream headers are not an object".into())
    })?;
    if object.len() > MAX_RPC_HEADER_COUNT {
        return Err(ProviderPluginRpcError::InvalidFrame(
            "stream has too many response headers".into(),
        ));
    }
    let mut headers = BTreeMap::new();
    let mut size = 0usize;
    for (name, value) in object {
        let value = value.as_str().ok_or_else(|| {
            ProviderPluginRpcError::InvalidFrame("response header value is not text".into())
        })?;
        size = size.saturating_add(name.len()).saturating_add(value.len());
        if size > MAX_RPC_HEADERS_BYTES
            || name.contains(['\r', '\n'])
            || value.contains(['\r', '\n'])
        {
            return Err(ProviderPluginRpcError::InvalidFrame(
                "stream response headers are invalid or too large".into(),
            ));
        }
        headers.insert(name.clone(), value.to_owned());
    }
    Ok(headers)
}

fn rpc_error_text(error: &Value) -> String {
    if let Some(message) = error.as_str() {
        return message.chars().take(1024).collect();
    }
    error
        .get("message")
        .and_then(Value::as_str)
        .map(|message| message.chars().take(1024).collect())
        .unwrap_or_else(|| "remote error".into())
}

async fn read_bounded_line<R>(
    reader: &mut R,
    max_bytes: usize,
    line: &mut Vec<u8>,
) -> io::Result<usize>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut total = 0usize;
    loop {
        let (take, ends_line) = {
            let available = reader.fill_buf().await?;
            if available.is_empty() {
                return Ok(total);
            }
            let take = available
                .iter()
                .position(|byte| *byte == b'\n')
                .map(|index| index + 1)
                .unwrap_or(available.len());
            if total.saturating_add(take) > max_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "plugin RPC line exceeded its size limit",
                ));
            }
            line.extend_from_slice(&available[..take]);
            (take, available[take - 1] == b'\n')
        };
        reader.consume(take);
        total += take;
        if ends_line {
            return Ok(total);
        }
    }
}

fn spawn_writer(
    stdin: tokio::process::ChildStdin,
    mut messages: mpsc::Receiver<WriterMessage>,
    child: Arc<Mutex<Child>>,
    mut kill: watch::Receiver<bool>,
    closed: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        let mut stdin = stdin;
        loop {
            tokio::select! {
                biased;
                changed = kill.changed() => {
                    let _ = changed;
                    if *kill.borrow() {
                        let _ = child.lock().await.start_kill();
                        break;
                    }
                }
                message = messages.recv() => match message {
                    Some(WriterMessage::Frame(frame)) => {
                        let mut bytes = match serde_json::to_vec(&frame) {
                            Ok(bytes) => bytes,
                            Err(_) => {
                                closed.send_replace(Some("failed to encode plugin RPC frame".into()));
                                let _ = child.lock().await.start_kill();
                                break;
                            }
                        };
                        if bytes.len() > MAX_RPC_FRAME_BYTES {
                            closed.send_replace(Some("outgoing plugin RPC frame exceeded its size limit".into()));
                            let _ = child.lock().await.start_kill();
                            break;
                        }
                        bytes.push(b'\n');
                        if let Err(error) = stdin.write_all(&bytes).await {
                            closed.send_replace(Some(format!("failed to write plugin RPC frame: {error}")));
                            let _ = child.lock().await.start_kill();
                            break;
                        }
                        if let Err(error) = stdin.flush().await {
                            closed.send_replace(Some(format!("failed to flush plugin RPC frame: {error}")));
                            let _ = child.lock().await.start_kill();
                            break;
                        }
                    }
                    None => {
                        let _ = child.lock().await.start_kill();
                        break;
                    }
                }
            }
        }
    });
}

fn spawn_reader(
    stdout: tokio::process::ChildStdout,
    pending: Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>,
    events: broadcast::Sender<Value>,
    kill: watch::Sender<bool>,
    closed: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = Vec::with_capacity(4096);
            let read = read_bounded_line(&mut reader, MAX_RPC_FRAME_BYTES, &mut line).await;
            let count = match read {
                Ok(count) => count,
                Err(error) => {
                    closed.send_replace(Some(format!("failed to read plugin RPC output: {error}")));
                    kill.send_replace(true);
                    return;
                }
            };
            if count == 0 {
                closed.send_replace(Some("plugin RPC process closed stdout".into()));
                kill.send_replace(true);
                return;
            }
            if line.last() != Some(&b'\n') {
                closed.send_replace(Some(
                    "plugin RPC frame exceeded its size limit or lacked a newline".into(),
                ));
                kill.send_replace(true);
                return;
            }
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            let frame: Value = match serde_json::from_slice::<Value>(&line) {
                Ok(frame) if frame.is_object() => frame,
                _ => {
                    closed
                        .send_replace(Some("plugin stdout contained a malformed RPC frame".into()));
                    kill.send_replace(true);
                    return;
                }
            };
            let Some(id) = frame.get("id").and_then(Value::as_u64) else {
                let _ = events.send(frame);
                continue;
            };
            let sender = pending.lock().await.get(&id).cloned();
            let Some(sender) = sender else {
                continue;
            };
            let terminal = frame.get("error").is_some() || frame.get("result").is_some();
            if sender.send(frame).await.is_err() || terminal {
                pending.lock().await.remove(&id);
            }
        }
    });
}

fn spawn_stderr_reader(stderr: tokio::process::ChildStderr) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        loop {
            let mut line = Vec::new();
            match read_bounded_line(&mut reader, 8192, &mut line).await {
                Ok(0) | Err(_) => break,
                Ok(length) => {
                    // Keep plugin output out of stdout protocol frames and avoid
                    // forwarding potentially sensitive log contents into app logs.
                    log::debug!("Provider plugin wrote {} bytes to stderr", length);
                }
            }
        }
    });
}

fn spawn_child_monitor(
    child: Arc<Mutex<Child>>,
    mut kill: watch::Receiver<bool>,
    closed: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        loop {
            if *kill.borrow() {
                let _ = child.lock().await.start_kill();
            }
            match child.lock().await.try_wait() {
                Ok(Some(status)) => {
                    closed.send_replace(Some(format!("plugin process exited with {status}")));
                    return;
                }
                Ok(None) => {}
                Err(error) => {
                    closed.send_replace(Some(format!("failed to monitor plugin process: {error}")));
                    let _ = child.lock().await.start_kill();
                    return;
                }
            }
            tokio::select! {
                _ = time::sleep(Duration::from_millis(100)) => {}
                changed = kill.changed() => {
                    let _ = changed;
                }
            }
        }
    });
}
