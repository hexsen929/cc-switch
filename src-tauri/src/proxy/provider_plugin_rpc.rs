//! Asynchronous, multiplexed stdio RPC for gateway Provider plugins.
//!
//! Each request owns a byte-bounded inbox and an explicit credit window. The
//! stdout dispatcher never waits for a particular consumer, so a paused stream
//! cannot block unrelated RPC calls. Canceling a request removes only its inbox
//! and sends `abort`; shared processes are stopped only by host lifecycle events.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as StdMutex, OnceLock,
    },
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use bytes::{Bytes, BytesMut};
use futures::Stream;
use serde_json::{json, Value};
use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, watch, Mutex, Notify, OwnedSemaphorePermit, Semaphore},
    time,
};

const MAX_RPC_FRAME_BYTES: usize = 1024 * 1024;
// Proxy requests may be as large as the gateway's bounded inbound body. Leave
// room for JSON escaping and transport envelope fields while staying bounded.
const MAX_OUTGOING_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_RPC_HEADERS_BYTES: usize = 64 * 1024;
const MAX_RPC_HEADER_COUNT: usize = 256;
const MAX_RPC_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_RPC_UPLOAD_BYTES: usize = 200 * 1024 * 1024;
const MAX_RPC_IN_FLIGHT: usize = 64;
const STREAM_CREDIT_BYTES: usize = 512 * 1024;
const MAX_STREAM_CHUNK_BYTES: usize = 64 * 1024;
const COALESCE_CHUNK_BYTES: usize = 16 * 1024;
const MAX_QUEUED_FRAMES: usize = STREAM_CREDIT_BYTES / COALESCE_CHUNK_BYTES + 4;
const CONTROL_SEND_TIMEOUT: Duration = Duration::from_secs(5);

pub type ProviderPluginByteStream =
    Pin<Box<dyn Stream<Item = Result<Bytes, io::Error>> + Send + 'static>>;

/// A prepared plugin launch. Package installation and executable discovery live
/// in `provider_plugin_packages`; the RPC manager owns process/init lifetime.
pub struct ProviderPluginLaunchSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
    /// Null preserves the legacy custom-stdio contract without an init RPC.
    pub init: Value,
    pub fingerprint: String,
}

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
    #[error("Provider plugin has too many in-flight requests")]
    TooManyRequests,
}

enum WriterMessage {
    Frame(Value),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Call,
    Stream,
}

enum IncomingFrame {
    Head(Value),
    Chunk(BytesMut),
    Result(Value),
    Error(String),
}

struct RequestState {
    frames: VecDeque<IncomingFrame>,
    head_received: bool,
    terminal: bool,
    failure: Option<String>,
    available_credit: usize,
    buffered_bytes: usize,
    total_bytes: usize,
    empty_chunks: usize,
}

struct RequestSlot {
    kind: RequestKind,
    state: StdMutex<RequestState>,
    ready: Notify,
    _permit: Option<OwnedSemaphorePermit>,
}

impl RequestSlot {
    fn new(kind: RequestKind) -> Self {
        Self {
            kind,
            state: StdMutex::new(RequestState {
                frames: VecDeque::new(),
                head_received: false,
                terminal: false,
                failure: None,
                available_credit: 0,
                buffered_bytes: 0,
                total_bytes: 0,
                empty_chunks: 0,
            }),
            ready: Notify::new(),
            _permit: None,
        }
    }

    /// Accept one decoded frame without awaiting its consumer. A false return
    /// means the request has reached a terminal state and can leave the map.
    fn accept(&self, frame: Value) -> Result<bool, String> {
        let mut state = self.state.lock().map_err(|_| "request inbox unavailable")?;
        if state.terminal {
            return Err("response continued after its terminal frame".into());
        }
        if let Some(error) = frame.get("error") {
            state.terminal = true;
            state
                .frames
                .push_back(IncomingFrame::Error(rpc_error_text(error)));
        } else if let Some(result) = frame.get("result") {
            if self.kind == RequestKind::Stream && !state.head_received {
                return Err("stream completed before response headers".into());
            }
            state.terminal = true;
            state
                .frames
                .push_back(IncomingFrame::Result(result.clone()));
        } else {
            match frame.get("event").and_then(Value::as_str) {
                Some("head") if self.kind == RequestKind::Stream && !state.head_received => {
                    parse_headers(frame.get("headers")).map_err(|error| error.to_string())?;
                    state.head_received = true;
                    state.frames.push_back(IncomingFrame::Head(frame));
                }
                Some("chunk") if self.kind == RequestKind::Stream && state.head_received => {
                    let encoded = frame
                        .get("data")
                        .and_then(Value::as_str)
                        .ok_or("stream chunk has no data")?;
                    // Reject oversized encoded payloads before allocating the
                    // decoded buffer, even when a peer ignores its credit.
                    if encoded.len() > MAX_STREAM_CHUNK_BYTES.div_ceil(3) * 4 {
                        return Err("stream chunk exceeded its size limit".into());
                    }
                    let bytes = BASE64
                        .decode(encoded)
                        .map_err(|_| "stream chunk is not valid base64")?;
                    if bytes.len() > MAX_STREAM_CHUNK_BYTES || bytes.len() > state.available_credit
                    {
                        return Err("stream exceeded its granted byte credit".into());
                    }
                    state.total_bytes = state.total_bytes.saturating_add(bytes.len());
                    if state.total_bytes > MAX_RPC_RESPONSE_BYTES {
                        return Err("stream exceeded its total response size limit".into());
                    }
                    state.available_credit -= bytes.len();
                    state.buffered_bytes += bytes.len();
                    if bytes.is_empty() {
                        state.empty_chunks += 1;
                        if state.empty_chunks > MAX_QUEUED_FRAMES {
                            return Err("stream sent too many empty chunks".into());
                        }
                    } else {
                        match state.frames.back_mut() {
                            Some(IncomingFrame::Chunk(previous))
                                if previous.len() < COALESCE_CHUNK_BYTES =>
                            {
                                previous.extend_from_slice(&bytes);
                            }
                            _ => state
                                .frames
                                .push_back(IncomingFrame::Chunk(BytesMut::from(bytes.as_slice()))),
                        }
                    }
                }
                _ => return Err("unexpected RPC response event".into()),
            }
        }
        if state.frames.len() > MAX_QUEUED_FRAMES || state.buffered_bytes > STREAM_CREDIT_BYTES {
            return Err("stream inbox exceeded its bounded capacity".into());
        }
        let keep = !state.terminal;
        drop(state);
        self.ready.notify_one();
        Ok(keep)
    }

    fn fail(&self, reason: String) {
        if let Ok(mut state) = self.state.lock() {
            state.frames.clear();
            state.buffered_bytes = 0;
            state.failure = Some(reason);
            state.terminal = true;
        }
        self.ready.notify_one();
    }

    fn take_frame(&self) -> Result<Option<IncomingFrame>, ProviderPluginRpcError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProviderPluginRpcError::HostStopped("request inbox unavailable".into()))?;
        if let Some(reason) = &state.failure {
            return Err(ProviderPluginRpcError::InvalidFrame(reason.clone()));
        }
        let frame = state.frames.pop_front();
        if let Some(IncomingFrame::Chunk(bytes)) = &frame {
            state.buffered_bytes -= bytes.len();
        }
        Ok(frame)
    }

    fn add_credit(&self, credit: usize) -> Result<bool, ProviderPluginRpcError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProviderPluginRpcError::HostStopped("request inbox unavailable".into()))?;
        if state.terminal {
            return Ok(false);
        }
        let next = state.available_credit.saturating_add(credit);
        if next.saturating_add(state.buffered_bytes) > STREAM_CREDIT_BYTES {
            return Err(ProviderPluginRpcError::InvalidFrame(
                "host attempted to grant excess stream credit".into(),
            ));
        }
        state.available_credit = next;
        Ok(true)
    }
}

type PendingRequests = Arc<StdMutex<HashMap<u64, Arc<RequestSlot>>>>;

struct HostInner {
    writer: mpsc::Sender<WriterMessage>,
    pending: PendingRequests,
    closed: watch::Receiver<Option<String>>,
    kill: watch::Sender<bool>,
    next_id: AtomicU64,
    timeout: Duration,
    requests: Arc<Semaphore>,
}

impl Drop for HostInner {
    fn drop(&mut self) {
        self.kill.send_replace(true);
    }
}

/// Shared handle to one plugin process. Individual RPC futures and streams own
/// request guards, whose drop cancels that request without stopping other calls.
#[derive(Clone)]
pub struct ProviderPluginRpcHost {
    inner: Arc<HostInner>,
}

impl ProviderPluginRpcHost {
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
        #[cfg(windows)]
        command.creation_flags(0x08000000);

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
        let pending: PendingRequests = Arc::new(StdMutex::new(HashMap::new()));
        let (writer, writer_rx) = mpsc::channel(128);
        let (closed_tx, closed) = watch::channel(None);
        let (kill, kill_rx) = watch::channel(false);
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
            writer.clone(),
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
                next_id: AtomicU64::new(1),
                timeout,
                requests: Arc::new(Semaphore::new(MAX_RPC_IN_FLIGHT)),
            }),
        })
    }

    pub fn is_open(&self) -> bool {
        self.inner.closed.borrow().is_none() && !*self.inner.kill.borrow()
    }

    pub fn terminate(&self) {
        self.inner.kill.send_replace(true);
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, ProviderPluginRpcError> {
        let (id, slot) = self.register_request(RequestKind::Call)?;
        let mut guard = RequestGuard::new(self.clone(), id);
        self.send_frame(json!({"id": id, "method": method, "params": params}))
            .await?;
        match self.receive_frame(&slot).await? {
            IncomingFrame::Result(value) => {
                guard.complete();
                Ok(value)
            }
            IncomingFrame::Error(error) => {
                guard.complete();
                Err(ProviderPluginRpcError::Remote(error))
            }
            _ => Err(ProviderPluginRpcError::InvalidFrame(
                "ordinary RPC returned a streaming frame".into(),
            )),
        }
    }

    /// The peer starts at zero credit. Grant the first bounded window before
    /// waiting for its head, and replenish it only after downstream consumption.
    pub async fn stream(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(u16, BTreeMap<String, String>, ProviderPluginByteStream), ProviderPluginRpcError>
    {
        self.stream_internal(method, params, None).await
    }

    /// Stream an RPC request while uploading its body in bounded stdin frames.
    /// The plugin host must receive `bodyStream.id`, collect `body` frames up
    /// to `bodyEnd`, and only then start its Provider fetch. Upload frames use
    /// the same request id and share the bounded writer with all other RPCs.
    pub async fn stream_with_body(
        &self,
        method: &str,
        mut params: Value,
        body: &[u8],
    ) -> Result<(u16, BTreeMap<String, String>, ProviderPluginByteStream), ProviderPluginRpcError>
    {
        if body.len() > MAX_RPC_UPLOAD_BYTES {
            return Err(ProviderPluginRpcError::InvalidFrame(
                "outgoing Provider request body exceeded its size limit".into(),
            ));
        }
        let object = params.as_object_mut().ok_or_else(|| {
            ProviderPluginRpcError::InvalidFrame("stream request params must be an object".into())
        })?;
        object.remove("body");
        self.stream_internal(method, params, Some(body)).await
    }

    async fn stream_internal(
        &self,
        method: &str,
        mut params: Value,
        body: Option<&[u8]>,
    ) -> Result<(u16, BTreeMap<String, String>, ProviderPluginByteStream), ProviderPluginRpcError>
    {
        let (id, slot) = self.register_request(RequestKind::Stream)?;
        let guard = RequestGuard::new(self.clone(), id);
        if body.is_some() {
            params["bodyStream"] = json!({"id": id});
        }
        // Reserve the window locally before the request enters IPC. A legacy
        // host may emit its first chunk immediately after seeing the request.
        slot.add_credit(STREAM_CREDIT_BYTES)?;
        self.send_frame(json!({"id": id, "method": method, "params": params}))
            .await?;
        self.send_frame(
            json!({"method": "credit", "params": {"id": id, "n": STREAM_CREDIT_BYTES}}),
        )
        .await?;
        if let Some(body) = body {
            for frame in upload_chunk_frames(id, body) {
                self.send_frame(frame).await?;
            }
            self.send_frame(upload_end_frame(id)).await?;
        }
        let head = match self.receive_frame(&slot).await? {
            IncomingFrame::Head(head) => head,
            IncomingFrame::Error(error) => return Err(ProviderPluginRpcError::Remote(error)),
            _ => {
                return Err(ProviderPluginRpcError::InvalidFrame(
                    "stream returned no response head".into(),
                ))
            }
        };
        let status = head
            .get("status")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|status| (100..=599).contains(status))
            .ok_or_else(|| {
                ProviderPluginRpcError::InvalidFrame("stream head has an invalid status".into())
            })?;
        let headers = parse_headers(head.get("headers"))?;
        let host = self.clone();
        let stream = async_stream::stream! {
            let mut guard = guard;
            let mut consumed_credit = 0;
            loop {
                let credit = std::mem::take(&mut consumed_credit);
                if credit > 0 {
                    if let Err(error) = host.grant_credit(id, &slot, credit).await {
                        yield Err(io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()));
                        break;
                    }
                }
                match host.receive_frame(&slot).await {
                    Ok(IncomingFrame::Chunk(bytes)) => {
                        consumed_credit = bytes.len();
                        yield Ok(bytes.freeze());
                    }
                    Ok(IncomingFrame::Result(_)) => {
                        guard.complete();
                        break;
                    }
                    Ok(IncomingFrame::Error(error)) => {
                        guard.complete();
                        yield Err(io::Error::other(error));
                        break;
                    }
                    Ok(IncomingFrame::Head(_)) => {
                        yield Err(io::Error::new(io::ErrorKind::InvalidData, "duplicate plugin response head"));
                        break;
                    }
                    Err(error) => {
                        yield Err(io::Error::new(io::ErrorKind::BrokenPipe, error.to_string()));
                        break;
                    }
                }
            }
        };
        Ok((status, headers, Box::pin(stream)))
    }

    fn register_request(
        &self,
        kind: RequestKind,
    ) -> Result<(u64, Arc<RequestSlot>), ProviderPluginRpcError> {
        self.ensure_open()?;
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        if id == u64::MAX {
            self.terminate();
            return Err(ProviderPluginRpcError::HostStopped(
                "request id space exhausted".into(),
            ));
        }
        let permit = self
            .inner
            .requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| ProviderPluginRpcError::TooManyRequests)?;
        let mut slot = RequestSlot::new(kind);
        slot._permit = Some(permit);
        let slot = Arc::new(slot);
        let mut pending = self.inner.pending.lock().map_err(|_| {
            ProviderPluginRpcError::HostStopped("request registry unavailable".into())
        })?;
        if pending.len() >= MAX_RPC_IN_FLIGHT {
            return Err(ProviderPluginRpcError::TooManyRequests);
        }
        pending.insert(id, slot.clone());
        Ok((id, slot))
    }

    async fn send_frame(&self, frame: Value) -> Result<(), ProviderPluginRpcError> {
        self.ensure_open()?;
        // Check each caller's payload before it enters the shared writer. A
        // single oversized request must not tear down the shared process.
        let bytes = serde_json::to_vec(&frame)
            .map_err(|_| ProviderPluginRpcError::InvalidFrame("could not encode request".into()))?;
        if bytes.len() > MAX_OUTGOING_FRAME_BYTES {
            return Err(ProviderPluginRpcError::InvalidFrame(
                "outgoing RPC frame exceeded its size limit".into(),
            ));
        }
        time::timeout(
            CONTROL_SEND_TIMEOUT,
            self.inner.writer.send(WriterMessage::Frame(frame)),
        )
        .await
        .map_err(|_| ProviderPluginRpcError::Timeout)?
        .map_err(|_| self.closed_error())
    }

    async fn grant_credit(
        &self,
        id: u64,
        slot: &RequestSlot,
        credit: usize,
    ) -> Result<(), ProviderPluginRpcError> {
        if slot.add_credit(credit)? {
            self.send_frame(json!({"method": "credit", "params": {"id": id, "n": credit}}))
                .await?;
        }
        Ok(())
    }

    async fn receive_frame(
        &self,
        slot: &RequestSlot,
    ) -> Result<IncomingFrame, ProviderPluginRpcError> {
        let mut closed = self.inner.closed.clone();
        let deadline = time::Instant::now() + self.inner.timeout;
        loop {
            let notified = slot.ready.notified();
            if let Some(frame) = slot.take_frame()? {
                return Ok(frame);
            }
            if closed.borrow().is_some() {
                return Err(self.closed_error());
            }
            tokio::select! {
                _ = notified => {},
                changed = closed.changed() => { let _ = changed; },
                _ = time::sleep_until(deadline) => return Err(ProviderPluginRpcError::Timeout),
            }
        }
    }

    fn ensure_open(&self) -> Result<(), ProviderPluginRpcError> {
        if self.is_open() {
            Ok(())
        } else {
            Err(self.closed_error())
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
        let removed = self
            .inner
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&id));
        if removed.is_some() {
            queue_abort(&self.inner.writer, id);
        }
    }
}

fn queue_abort(writer: &mpsc::Sender<WriterMessage>, id: u64) {
    let frame = WriterMessage::Frame(json!({"method": "abort", "params": {"id": id}}));
    match writer.try_send(frame) {
        Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
        Err(mpsc::error::TrySendError::Full(frame)) => {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let writer = writer.clone();
                handle.spawn(async move {
                    let _ = time::timeout(CONTROL_SEND_TIMEOUT, writer.send(frame)).await;
                });
            }
        }
    }
}

fn upload_chunk_frame(id: u64, chunk: &[u8]) -> Value {
    json!({
        "method": "body",
        "params": {"id": id, "data": BASE64.encode(chunk)}
    })
}

fn upload_chunk_frames(id: u64, body: &[u8]) -> impl Iterator<Item = Value> + '_ {
    body.chunks(MAX_STREAM_CHUNK_BYTES)
        .map(move |chunk| upload_chunk_frame(id, chunk))
}

fn upload_end_frame(id: u64) -> Value {
    json!({"method": "bodyEnd", "params": {"id": id}})
}

struct RuntimeHostEntry {
    fingerprint: String,
    host: ProviderPluginRpcHost,
}

struct RuntimeHostSlot {
    entry: StdMutex<Option<RuntimeHostEntry>>,
    launch: Mutex<()>,
    generation: AtomicU64,
}

/// Hosts initialize once per plugin version. Preparation and init use a lock
/// for that plugin only, so a slow installation cannot stall other providers.
pub struct ProviderPluginRuntimeManager {
    hosts: StdMutex<HashMap<String, Arc<RuntimeHostSlot>>>,
    /// None blocks launches. Some(fingerprint) admits only this exact installed package.
    /// An absent entry is allowed for legacy stdio bundles and app startup.
    blocked: StdMutex<HashMap<String, Option<String>>>,
}

impl ProviderPluginRuntimeManager {
    pub fn global() -> &'static Self {
        static MANAGER: OnceLock<ProviderPluginRuntimeManager> = OnceLock::new();
        MANAGER.get_or_init(|| Self {
            hosts: StdMutex::new(HashMap::new()),
            blocked: StdMutex::new(HashMap::new()),
        })
    }

    pub async fn host_for(
        &self,
        plugin_id: &str,
        plugin: &crate::proxy::provider_plugins::InstalledProviderPlugin,
    ) -> Result<ProviderPluginRpcHost, ProviderPluginRpcError> {
        if !plugin.enabled || !plugin.granted_permissions.process_execution {
            return Err(ProviderPluginRpcError::HostStopped(
                "plugin process execution has not been granted".into(),
            ));
        }
        self.check_allowed(plugin_id, &plugin.content_sha256)?;
        let slot = {
            let mut hosts = self.hosts.lock().map_err(|_| {
                ProviderPluginRpcError::HostStopped("plugin runtime manager unavailable".into())
            })?;
            hosts
                .entry(plugin_id.to_owned())
                .or_insert_with(|| {
                    Arc::new(RuntimeHostSlot {
                        entry: StdMutex::new(None),
                        launch: Mutex::new(()),
                        generation: AtomicU64::new(0),
                    })
                })
                .clone()
        };
        let generation = slot.generation.load(Ordering::Acquire);
        let _launch = slot.launch.lock().await;
        ensure_generation(&slot, generation)?;
        self.check_allowed(plugin_id, &plugin.content_sha256)?;
        {
            let mut entry = slot.entry.lock().map_err(|_| {
                ProviderPluginRpcError::HostStopped("plugin runtime entry unavailable".into())
            })?;
            if let Some(current) = entry.as_ref() {
                if current.fingerprint == plugin.content_sha256 && current.host.is_open() {
                    return Ok(current.host.clone());
                }
            }
            if let Some(previous) = entry.take() {
                previous.host.terminate();
            }
        }
        let spec = crate::proxy::provider_plugin_packages::prepare_runtime(plugin_id, plugin)
            .await
            .map_err(ProviderPluginRpcError::HostStopped)?;
        ensure_generation(&slot, generation)?;
        self.check_allowed(plugin_id, &spec.fingerprint)?;
        let host = ProviderPluginRpcHost::launch(
            spec.program.as_os_str(),
            &spec.args,
            &spec.env,
            Duration::from_secs(120),
        )?;
        let mut startup = StartupGuard {
            host: host.clone(),
            published: false,
        };
        if !spec.init.is_null() {
            host.call("provider.init", spec.init).await?;
        }
        ensure_generation(&slot, generation)?;
        {
            let mut entry = slot.entry.lock().map_err(|_| {
                ProviderPluginRpcError::HostStopped("plugin runtime entry unavailable".into())
            })?;
            // Invalidation changes the generation while holding this same
            // lock, closing the race between final validation and publication.
            ensure_generation(&slot, generation)?;
            self.check_allowed(plugin_id, &spec.fingerprint)?;
            *entry = Some(RuntimeHostEntry {
                fingerprint: spec.fingerprint,
                host: host.clone(),
            });
        }
        startup.published = true;
        Ok(host)
    }

    pub fn invalidate(&self, plugin_id: &str) {
        if let Ok(mut blocked) = self.blocked.lock() {
            blocked.insert(plugin_id.to_owned(), None);
        }
        if let Ok(mut hosts) = self.hosts.lock() {
            if let Some(slot) = hosts.remove(plugin_id) {
                invalidate_slot(&slot);
            }
        }
    }

    pub fn activate(&self, plugin_id: &str, fingerprint: String) {
        if let Ok(mut blocked) = self.blocked.lock() {
            blocked.insert(plugin_id.to_owned(), Some(fingerprint));
        }
    }

    fn check_allowed(
        &self,
        plugin_id: &str,
        fingerprint: &str,
    ) -> Result<(), ProviderPluginRpcError> {
        if let Ok(blocked) = self.blocked.lock() {
            match blocked.get(plugin_id) {
                Some(None) => {
                    return Err(ProviderPluginRpcError::HostStopped(
                        "plugin is disabled or removed".into(),
                    ))
                }
                Some(Some(allowed)) if allowed != fingerprint => {
                    return Err(ProviderPluginRpcError::HostStopped(
                        "plugin changed while this request was being prepared".into(),
                    ))
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn terminate_all(&self) {
        if let Ok(mut hosts) = self.hosts.lock() {
            for (_, slot) in hosts.drain() {
                invalidate_slot(&slot);
            }
        }
    }
}

fn ensure_generation(
    slot: &RuntimeHostSlot,
    generation: u64,
) -> Result<(), ProviderPluginRpcError> {
    if slot.generation.load(Ordering::Acquire) == generation {
        Ok(())
    } else {
        Err(ProviderPluginRpcError::HostStopped(
            "plugin was disabled or replaced during startup".into(),
        ))
    }
}

fn invalidate_slot(slot: &RuntimeHostSlot) {
    if let Ok(mut entry) = slot.entry.lock() {
        slot.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(entry) = entry.take() {
            entry.host.terminate();
        }
    }
}

struct StartupGuard {
    host: ProviderPluginRpcHost,
    published: bool,
}
impl Drop for StartupGuard {
    fn drop(&mut self) {
        if !self.published {
            self.host.terminate();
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
    error
        .as_str()
        .or_else(|| error.get("message").and_then(Value::as_str))
        .map(|message| message.chars().take(1024).collect())
        .unwrap_or_else(|| "remote error".into())
}

async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
    line: &mut Vec<u8>,
) -> io::Result<usize> {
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
    mut stdin: tokio::process::ChildStdin,
    mut messages: mpsc::Receiver<WriterMessage>,
    child: Arc<Mutex<Child>>,
    mut kill: watch::Receiver<bool>,
    closed: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                biased;
                changed = kill.changed() => { let _ = changed; break; },
                message = messages.recv() => match message { Some(message) => message, None => break },
            };
            let WriterMessage::Frame(frame) = message;
            let mut bytes = match serde_json::to_vec(&frame) {
                Ok(bytes) => bytes,
                Err(_) => {
                    closed.send_replace(Some("failed to encode plugin RPC frame".into()));
                    break;
                }
            };
            bytes.push(b'\n');
            let result = tokio::select! {
                biased;
                changed = kill.changed() => { let _ = changed; break; },
                result = time::timeout(CONTROL_SEND_TIMEOUT, async {
                    stdin.write_all(&bytes).await?;
                    stdin.flush().await
                }) => result,
            };
            match result {
                Ok(Ok(())) => {}
                Ok(Err(_)) => {
                    closed.send_replace(Some("failed to write plugin RPC input".into()));
                    break;
                }
                Err(_) => {
                    closed.send_replace(Some("plugin RPC input stalled".into()));
                    break;
                }
            }
        }
        let _ = child.lock().await.start_kill();
    });
}

fn spawn_reader(
    stdout: tokio::process::ChildStdout,
    pending: PendingRequests,
    writer: mpsc::Sender<WriterMessage>,
    kill: watch::Sender<bool>,
    closed: watch::Sender<Option<String>>,
) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = Vec::with_capacity(4096);
            let count = match read_bounded_line(&mut reader, MAX_RPC_FRAME_BYTES, &mut line).await {
                Ok(count) => count,
                Err(_) => {
                    closed.send_replace(Some(
                        "plugin RPC output exceeded its frame limit or could not be read".into(),
                    ));
                    kill.send_replace(true);
                    return;
                }
            };
            if count == 0 || line.last() != Some(&b'\n') {
                closed.send_replace(Some("plugin RPC process closed stdout".into()));
                kill.send_replace(true);
                return;
            }
            let frame = match serde_json::from_slice::<Value>(&line) {
                Ok(frame) if frame.is_object() => frame,
                _ => {
                    closed.send_replace(Some("plugin stdout contained malformed RPC JSON".into()));
                    kill.send_replace(true);
                    return;
                }
            };
            let Some(id) = frame.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let slot = pending
                .lock()
                .ok()
                .and_then(|pending| pending.get(&id).cloned());
            let Some(slot) = slot else {
                continue;
            };
            let keep = match slot.accept(frame) {
                Ok(keep) => keep,
                Err(reason) => {
                    slot.fail(reason);
                    queue_abort(&writer, id);
                    false
                }
            };
            if !keep {
                if let Ok(mut pending) = pending.lock() {
                    pending.remove(&id);
                }
            }
        }
    });
}

fn spawn_stderr_reader(mut stderr: tokio::process::ChildStderr) {
    tokio::spawn(async move {
        // Drain arbitrary plugin logging continuously, including very long
        // lines, without retaining secret-valued log messages or blocking IPC.
        use tokio::io::AsyncReadExt;
        let mut bytes = [0u8; 8192];
        loop {
            match stderr.read(&mut bytes).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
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
            let should_kill = *kill.borrow();
            if should_kill {
                let _ = child.lock().await.start_kill();
            }
            let child_status = { child.lock().await.try_wait() };
            match child_status {
                Ok(Some(status)) => {
                    closed.send_replace(Some(format!("plugin process exited with {status}")));
                    return;
                }
                Ok(None) => {}
                Err(_) => {
                    closed.send_replace(Some("failed to monitor plugin process".into()));
                    let _ = child.lock().await.start_kill();
                    return;
                }
            }
            tokio::select! {
                _ = time::sleep(Duration::from_millis(100)) => {},
                changed = kill.changed() => { let _ = changed; },
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_frames_split_binary_body_and_preserve_request_id() {
        let body: Vec<u8> = (0..MAX_STREAM_CHUNK_BYTES + 3)
            .map(|index| (index % 251) as u8)
            .collect();
        let frames: Vec<_> = upload_chunk_frames(42, &body).collect();
        assert_eq!(frames.len(), 2);
        let decoded: Vec<Vec<u8>> = frames
            .iter()
            .map(|frame| {
                assert_eq!(frame["method"], "body");
                assert_eq!(frame["params"]["id"], 42);
                BASE64
                    .decode(frame["params"]["data"].as_str().unwrap())
                    .unwrap()
            })
            .collect();
        assert!(decoded
            .iter()
            .all(|chunk| chunk.len() <= MAX_STREAM_CHUNK_BYTES));
        assert_eq!(
            [decoded[0].as_slice(), decoded[1].as_slice()].concat(),
            body
        );
        assert_eq!(
            upload_end_frame(42),
            json!({"method":"bodyEnd","params":{"id":42}})
        );
        assert_eq!(upload_chunk_frames(42, &[]).count(), 0);
    }

    #[test]
    fn stream_requires_host_credit_and_bounds_each_chunk() {
        let slot = RequestSlot::new(RequestKind::Stream);
        slot.accept(json!({"event":"head","status":200,"headers":{}}))
            .unwrap();
        assert!(slot
            .accept(json!({"event":"chunk","data":BASE64.encode(b"hello")}))
            .is_err());
        assert!(slot.add_credit(STREAM_CREDIT_BYTES).unwrap());
        assert!(slot
            .accept(json!({"event":"chunk","data":BASE64.encode(b"hello")}))
            .is_ok());
        assert!(slot.add_credit(STREAM_CREDIT_BYTES).is_err());
    }

    #[test]
    fn paused_stream_does_not_block_another_inbox() {
        let slow = RequestSlot::new(RequestKind::Stream);
        slow.accept(json!({"event":"head","status":200,"headers":{}}))
            .unwrap();
        slow.add_credit(STREAM_CREDIT_BYTES).unwrap();
        for _ in 0..STREAM_CREDIT_BYTES / MAX_STREAM_CHUNK_BYTES {
            slow.accept(
                json!({"event":"chunk","data":BASE64.encode(vec![1; MAX_STREAM_CHUNK_BYTES])}),
            )
            .unwrap();
        }
        let independent = RequestSlot::new(RequestKind::Call);
        assert!(!independent.accept(json!({"result":"ready"})).unwrap());
        assert!(
            matches!(independent.take_frame().unwrap(), Some(IncomingFrame::Result(Value::String(value))) if value == "ready")
        );
        assert!(slow
            .accept(json!({"event":"chunk","data":BASE64.encode(b"x")}))
            .is_err());
    }
}
