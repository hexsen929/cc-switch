//! Controlled process lifecycle and protocol adapter for Magpie privacy
//! `privacyModels` / `privacyRules` launchers.
//!
//! Contract verification against Magpie's `internal/pii/serve.go`:
//!
//! 1. The launcher writes one bounded JSON greeting line to stdout. The
//!    greeting contains `device`, `id`, `gpu`, `ms`, `gpuError`, `error`.
//! 2. After the greeting, stdin/stdout switch to a binary protocol, not
//!    JSON-lines. Requests are little-endian u32 text count followed by each
//!    UTF-8 byte length and the raw UTF-8 bytes. Replies start with little-endian
//!    u32 status. Status 1 is followed by a bounded length-prefixed error.
//!    Status 0 is followed by each input's spans: u32 count, then i32 start,
//!    i32 end, f32 score, u8 label length, label bytes.
//!
//! This module deliberately only validates descriptors, starts/stops the
//! helper and offers `find`. It does not connect detections to the privacy
//! masking pipeline. The lifecycle is suitable for a later caller to own and
//! stop when the package is disabled, updated or removed.

use std::{
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use serde::Deserialize;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, ChildStdin, ChildStdout, Command},
    sync::Mutex,
    task::JoinHandle,
};

use super::magpie_extensions::{PluginLauncher, PrivacyModelsDescriptor, PrivacyRulesDescriptor};

const MAX_HELLO_LINE_BYTES: usize = 64 * 1024;
const MAX_PROTOCOL_ERROR_BYTES: usize = 64 * 1024;
const MAX_REQUEST_TEXTS: usize = 4096;
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SPANS_PER_TEXT: usize = 1_000_000;
const HELLO_TIMEOUT: Duration = Duration::from_secs(3 * 60);
const CLASSIFY_BASE_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Verified Magpie `pf-serve` greeting. `gpuError` is diagnostic metadata;
/// it does not mean the helper failed if CPU fallback loaded successfully.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MagpiePrivacyHello {
    pub device: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub gpu: bool,
    #[serde(default)]
    pub ms: i64,
    #[serde(default)]
    pub gpu_error: String,
    #[serde(default)]
    pub error: String,
}

/// A validated detection span returned by a Magpie privacy model.
#[derive(Debug, Clone, PartialEq)]
pub struct MagpiePrivacySpan {
    /// UTF-8 byte offset, inclusive.
    pub start: usize,
    /// UTF-8 byte offset, exclusive.
    pub end: usize,
    pub score: f32,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MagpiePrivacyLaunchInfo {
    pub executable: PathBuf,
    pub args: Vec<String>,
    pub package_root: PathBuf,
    /// PrivacyModels appends the configured weights path after declared args.
    /// PrivacyRules has no weights argument.
    pub weights: Option<PathBuf>,
}

struct ChildTreeGuard(Option<Box<dyn ChildWrapper>>);

impl ChildTreeGuard {
    async fn kill_and_wait(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
        self.0 = None;
    }
}

impl Drop for ChildTreeGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.start_kill();
        }
    }
}

struct RunningPrivacyHelper {
    child: ChildTreeGuard,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    _stderr_drain: JoinHandle<()>,
    #[allow(dead_code)] // Exposed by hello() when Privacy Models are wired.
    hello: MagpiePrivacyHello,
    stopped: bool,
}

/// A single serialized privacy helper process. Magpie's binary protocol is
/// one request/response at a time, so `find` holds this mutex for one turn.
pub struct MagpiePrivacyModelProcess {
    #[allow(dead_code)] // Used by launch_info() for model lifecycle/status UI.
    launch: MagpiePrivacyLaunchInfo,
    child: Mutex<RunningPrivacyHelper>,
}

/// A cancelled classify future must not release a process whose stdout is
/// halfway through a binary reply. Drop kills it synchronously. A normal
/// completion marks the guard done only after the complete reply was read.
struct PrivacyExchangeGuard<'a> {
    running: &'a mut RunningPrivacyHelper,
    complete: bool,
}

impl Drop for PrivacyExchangeGuard<'_> {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        self.running.stopped = true;
        self.running.stdin.take();
        if let Some(child) = self.running.child.0.as_mut() {
            let _ = child.start_kill();
        }
    }
}

impl MagpiePrivacyModelProcess {
    async fn start_resolved(launch: MagpiePrivacyLaunchInfo) -> Result<Arc<Self>, String> {
        let mut command = Command::new(&launch.executable);
        command
            .args(&launch.args)
            .current_dir(&launch.package_root)
            // Do not inherit access tokens, API keys, or unrelated parent
            // process variables. Helpers receive only a controlled search
            // path and the platform variables below.
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        append_platform_env(&mut command);

        let mut wrapped = CommandWrap::from(command);
        wrapped.wrap(KillOnDrop);
        #[cfg(unix)]
        wrapped.wrap(process_wrap::tokio::ProcessGroup::leader());
        #[cfg(windows)]
        {
            let mut flags = process_wrap::tokio::CreationFlags(Default::default());
            flags.0 .0 = 0x0800_0000; // CREATE_NO_WINDOW
            wrapped.wrap(flags).wrap(process_wrap::tokio::JobObject);
        }
        let mut child = wrapped
            .spawn()
            .map_err(|error| format!("Could not start Magpie privacy helper: {error}"))?;
        let stdin = child
            .stdin()
            .take()
            .ok_or_else(|| "Magpie privacy helper has no stdin".to_owned())?;
        let stdout = child
            .stdout()
            .take()
            .ok_or_else(|| "Magpie privacy helper has no stdout".to_owned())?;
        let stderr = child.stderr().take();
        let stderr_drain = tokio::spawn(drain_stderr(stderr));
        let mut child_guard = ChildTreeGuard(Some(child));
        let mut stdout = BufReader::new(stdout);
        let greeting = match tokio::time::timeout(
            HELLO_TIMEOUT,
            read_bounded_line(&mut stdout, MAX_HELLO_LINE_BYTES),
        )
        .await
        {
            Ok(Ok(greeting)) => greeting,
            Ok(Err(error)) => {
                child_guard.kill_and_wait().await;
                stderr_drain.abort();
                return Err(format!(
                    "Magpie privacy helper did not send a valid greeting: {error}"
                ));
            }
            Err(_) => {
                child_guard.kill_and_wait().await;
                stderr_drain.abort();
                return Err("Magpie privacy helper greeting timed out".into());
            }
        };
        let hello: MagpiePrivacyHello = match serde_json::from_slice(&greeting) {
            Ok(hello) => hello,
            Err(_) => {
                child_guard.kill_and_wait().await;
                stderr_drain.abort();
                return Err("Magpie privacy helper greeting is not valid JSON".into());
            }
        };
        if hello.device.trim().is_empty() || !hello.error.trim().is_empty() {
            child_guard.kill_and_wait().await;
            stderr_drain.abort();
            return Err("Magpie privacy helper reported that model loading failed".into());
        }
        Ok(Arc::new(Self {
            launch,
            child: Mutex::new(RunningPrivacyHelper {
                child: child_guard,
                stdin: Some(stdin),
                stdout,
                _stderr_drain: stderr_drain,
                hello,
                stopped: false,
            }),
        }))
    }

    #[allow(dead_code)]
    pub fn launch_info(&self) -> &MagpiePrivacyLaunchInfo {
        &self.launch
    }

    #[allow(dead_code)]
    pub async fn hello(&self) -> MagpiePrivacyHello {
        self.child.lock().await.hello.clone()
    }

    /// Runs Magpie's verified binary request/response protocol without
    /// touching the CC Switch privacy masking pipeline.
    pub async fn find(&self, texts: &[String]) -> Result<Vec<Vec<MagpiePrivacySpan>>, String> {
        if texts.len() > MAX_REQUEST_TEXTS {
            return Err("Magpie privacy request has too many texts".into());
        }
        let total_bytes = texts
            .iter()
            .try_fold(0usize, |total, text| total.checked_add(text.len()))
            .ok_or_else(|| "Magpie privacy request size overflowed".to_owned())?;
        if total_bytes > MAX_REQUEST_BYTES {
            return Err("Magpie privacy request exceeded its size limit".into());
        }
        let timeout =
            CLASSIFY_BASE_TIMEOUT.saturating_add(Duration::from_secs((total_bytes / 4096) as u64));
        let mut running = self.child.lock().await;
        if running.stopped {
            return Err("Magpie privacy helper has been stopped".into());
        }
        let mut guard = PrivacyExchangeGuard {
            running: &mut running,
            complete: false,
        };
        let result = tokio::time::timeout(timeout, exchange(&mut *guard.running, texts)).await;
        match result {
            Ok(Ok(found)) => {
                guard.complete = true;
                Ok(found)
            }
            Ok(Err(error)) => {
                // A malformed reply can leave the binary stream out of sync.
                // Retire the process rather than reuse a dirty protocol pipe.
                guard.running.stop_kill().await;
                guard.complete = true;
                Err(error)
            }
            Err(_) => {
                guard.running.stop_kill().await;
                guard.complete = true;
                Err("Magpie privacy helper exceeded its classification deadline".into())
            }
        }
    }

    /// Gracefully closes stdin and waits for the helper. The process tree is
    /// killed after the grace deadline. This is safe to call more than once.
    pub async fn stop(&self) {
        self.child.lock().await.stop_gracefully().await;
    }
}

impl RunningPrivacyHelper {
    async fn stop_gracefully(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.stdin.take();
        let Some(child) = self.child.0.as_mut() else {
            return;
        };
        if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
            .await
            .is_err()
        {
            self.stop_kill().await;
        } else {
            self.child.0 = None;
        }
    }

    async fn stop_kill(&mut self) {
        if self.stopped && self.child.0.is_none() {
            return;
        }
        self.stopped = true;
        self.stdin.take();
        self.child.kill_and_wait().await;
    }
}

async fn exchange(
    running: &mut RunningPrivacyHelper,
    texts: &[String],
) -> Result<Vec<Vec<MagpiePrivacySpan>>, String> {
    let request = encode_request(texts)?;
    let stdin = running
        .stdin
        .as_mut()
        .ok_or_else(|| "Magpie privacy helper stdin is closed".to_owned())?;
    stdin
        .write_all(&request)
        .await
        .map_err(|_| "Magpie privacy helper could not accept the request".to_owned())?;
    stdin
        .flush()
        .await
        .map_err(|_| "Magpie privacy helper could not flush the request".to_owned())?;

    read_reply(&mut running.stdout, texts).await
}

fn encode_request(texts: &[String]) -> Result<Vec<u8>, String> {
    if texts.len() > MAX_REQUEST_TEXTS {
        return Err("Magpie privacy request has too many texts".into());
    }
    let total = texts
        .iter()
        .try_fold(0usize, |total, text| total.checked_add(text.len()))
        .ok_or_else(|| "Magpie privacy request size overflowed".to_owned())?;
    if total > MAX_REQUEST_BYTES {
        return Err("Magpie privacy request exceeded its size limit".into());
    }
    let capacity = texts
        .iter()
        .fold(4usize, |size, text| size.saturating_add(4 + text.len()));
    if capacity > MAX_REQUEST_BYTES.saturating_add(4 + MAX_REQUEST_TEXTS * 4) {
        return Err("Magpie privacy request exceeded its framing limit".into());
    }
    let mut request = Vec::with_capacity(capacity);
    put_u32(&mut request, texts.len() as u32);
    for text in texts {
        let len =
            u32::try_from(text.len()).map_err(|_| "Magpie privacy text is too large".to_owned())?;
        put_u32(&mut request, len);
        request.extend_from_slice(text.as_bytes());
    }
    Ok(request)
}

async fn read_reply<R: AsyncRead + Unpin>(
    stream: &mut R,
    texts: &[String],
) -> Result<Vec<Vec<MagpiePrivacySpan>>, String> {
    let mut reader = BoundedProtocolReader::new(stream);
    let status = reader.read_u32().await?;
    if status == 1 {
        let _bounded_error = reader.read_string32(MAX_PROTOCOL_ERROR_BYTES).await?;
        return Err("Magpie privacy helper reported a classification error".into());
    }
    if status != 0 {
        return Err("Magpie privacy helper returned an invalid protocol status".into());
    }
    let mut output = Vec::with_capacity(texts.len());
    for text in texts {
        let count = reader.read_u32().await? as usize;
        if count > text.len().saturating_add(1) || count > MAX_SPANS_PER_TEXT {
            return Err("Magpie privacy helper returned too many spans".into());
        }
        let mut spans = Vec::with_capacity(count);
        for _ in 0..count {
            let start = reader.read_i32().await?;
            let end = reader.read_i32().await?;
            let score = reader.read_f32().await?;
            let label_len = reader.read_u8().await? as usize;
            let label = reader.read_exact_bytes(label_len).await?;
            let label = String::from_utf8(label)
                .map_err(|_| "Magpie privacy label is not valid UTF-8".to_owned())?;
            if start < 0
                || end <= start
                || end as usize > text.len()
                || !text.is_char_boundary(start as usize)
                || !text.is_char_boundary(end as usize)
                || !score.is_finite()
                || !(0.0..=1.0).contains(&score)
            {
                return Err("Magpie privacy helper returned an invalid span".into());
            }
            spans.push(MagpiePrivacySpan {
                start: start as usize,
                end: end as usize,
                score,
                label,
            });
        }
        output.push(spans);
    }
    Ok(output)
}

struct BoundedProtocolReader<'a, R> {
    reader: &'a mut R,
    bytes_read: usize,
}

impl<'a, R: AsyncRead + Unpin> BoundedProtocolReader<'a, R> {
    fn new(reader: &'a mut R) -> Self {
        Self {
            reader,
            bytes_read: 0,
        }
    }

    async fn read_exact_bytes(&mut self, size: usize) -> Result<Vec<u8>, String> {
        let next = self
            .bytes_read
            .checked_add(size)
            .ok_or_else(|| "Magpie privacy response size overflowed".to_owned())?;
        if next > MAX_RESPONSE_BYTES {
            return Err("Magpie privacy response exceeded its size limit".into());
        }
        let mut bytes = vec![0; size];
        self.reader
            .read_exact(&mut bytes)
            .await
            .map_err(|_| "Magpie privacy helper response ended unexpectedly".to_owned())?;
        self.bytes_read = next;
        Ok(bytes)
    }

    async fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_exact_bytes(1).await?[0])
    }

    async fn read_u32(&mut self) -> Result<u32, String> {
        let bytes = self.read_exact_bytes(4).await?;
        Ok(u32::from_le_bytes(bytes.try_into().expect("four bytes")))
    }

    async fn read_i32(&mut self) -> Result<i32, String> {
        let bytes = self.read_exact_bytes(4).await?;
        Ok(i32::from_le_bytes(bytes.try_into().expect("four bytes")))
    }

    async fn read_f32(&mut self) -> Result<f32, String> {
        let bytes = self.read_exact_bytes(4).await?;
        Ok(f32::from_le_bytes(bytes.try_into().expect("four bytes")))
    }

    async fn read_string32(&mut self, max: usize) -> Result<String, String> {
        let length = self.read_u32().await? as usize;
        if length > max {
            return Err("Magpie privacy protocol error exceeds its size limit".into());
        }
        String::from_utf8(self.read_exact_bytes(length).await?)
            .map_err(|_| "Magpie privacy protocol error is not valid UTF-8".into())
    }
}

async fn read_bounded_line<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "greeting ended before newline",
            ));
        }
        let count = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if line.len().saturating_add(count) > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "greeting exceeds its size limit",
            ));
        }
        line.extend_from_slice(&available[..count]);
        reader.consume(count);
        if line.last() == Some(&b'\n') {
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(line);
        }
    }
}

fn put_u32(output: &mut Vec<u8>, value: u32) {
    output.extend_from_slice(&value.to_le_bytes());
}

fn canonical_package_root(root: &Path) -> Result<PathBuf, String> {
    let root = root
        .canonicalize()
        .map_err(|_| "Magpie privacy package directory is unavailable".to_owned())?;
    if !root.is_dir() {
        return Err("Magpie privacy package root is not a directory".into());
    }
    Ok(root)
}

fn resolve_launcher(
    package_root: &Path,
    launcher: &PluginLauncher,
    weights: Option<PathBuf>,
) -> Result<MagpiePrivacyLaunchInfo, String> {
    let executable = if let Some(package_file) = &launcher.package_file {
        let real = package_file
            .resolved
            .canonicalize()
            .map_err(|_| "Magpie privacy package launcher is unavailable".to_owned())?;
        if !real.starts_with(package_root) || !real.is_file() {
            return Err("Magpie privacy launcher must stay inside its package".into());
        }
        real
    } else if Path::new(&launcher.command).is_absolute() {
        let executable = PathBuf::from(&launcher.command)
            .canonicalize()
            .map_err(|_| "Magpie privacy launcher executable is unavailable".to_owned())?;
        if !executable.is_file() {
            return Err("Magpie privacy launcher is not a regular file".into());
        }
        executable
    } else {
        // Bare executable names are passed directly to Command; no shell or
        // interpolation is involved. Keep the original spelling for PATH lookup.
        PathBuf::from(&launcher.command)
    };
    let mut args = launcher.args.clone();
    if let Some(weights) = weights.as_ref() {
        args.push(weights.to_string_lossy().into_owned());
    }
    Ok(MagpiePrivacyLaunchInfo {
        executable,
        args,
        package_root: package_root.to_owned(),
        weights,
    })
}

fn append_platform_env(command: &mut Command) {
    #[cfg(windows)]
    for key in [
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "TEMP",
        "TMP",
        "ProgramFiles",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    #[cfg(not(windows))]
    for key in ["LANG", "LC_ALL", "TMPDIR", "SSL_CERT_FILE", "SSL_CERT_DIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
}

async fn drain_stderr(stderr: Option<ChildStderr>) {
    if let Some(mut stderr) = stderr {
        let mut bytes = [0u8; 8192];
        loop {
            match stderr.read(&mut bytes).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
        }
    }
}

/// Utility for launcher descriptor callers who hold separate `privacyModels`
/// and `privacyRules` descriptors. Rules never append model weights.
#[allow(dead_code)] // privacyModels launch exists, but no model-selection UI is wired yet.
pub async fn start_privacy_models(
    package_root: impl AsRef<Path>,
    descriptor: &PrivacyModelsDescriptor,
    weights: PathBuf,
) -> Result<Arc<MagpiePrivacyModelProcess>, String> {
    let root = canonical_package_root(package_root.as_ref())?;
    let launch = resolve_launcher(&root, &descriptor.launcher, Some(weights))?;
    MagpiePrivacyModelProcess::start_resolved(launch).await
}

pub async fn start_privacy_rules(
    package_root: impl AsRef<Path>,
    descriptor: &PrivacyRulesDescriptor,
) -> Result<Arc<MagpiePrivacyModelProcess>, String> {
    let root = canonical_package_root(package_root.as_ref())?;
    let launch = resolve_launcher(&root, &descriptor.launcher, None)?;
    MagpiePrivacyModelProcess::start_resolved(launch).await
}

#[cfg(test)]
mod tests {
    use super::{
        encode_request, read_bounded_line, read_reply, resolve_launcher, MagpiePrivacySpan,
        MAX_HELLO_LINE_BYTES,
    };
    use crate::proxy::magpie_extensions::{PackageFile, PluginLauncher};
    use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn encodes_magpie_request_as_little_endian_byte_lengths() {
        let texts = vec!["A".to_owned(), "é".to_owned()];
        let encoded = encode_request(&texts).unwrap();
        let mut expected = Vec::new();
        expected.extend_from_slice(&2u32.to_le_bytes());
        expected.extend_from_slice(&1u32.to_le_bytes());
        expected.extend_from_slice(b"A");
        expected.extend_from_slice(&2u32.to_le_bytes());
        expected.extend_from_slice("é".as_bytes());
        assert_eq!(encoded, expected);
    }

    #[tokio::test]
    async fn reads_bounded_json_greeting_line_without_consuming_binary_tail() {
        let (mut writer, reader) = tokio::io::duplex(256);
        let mut reader = BufReader::new(reader);
        writer
            .write_all(b"{\"device\":\"CPU\"}\n\x01\x02")
            .await
            .unwrap();
        let line = read_bounded_line(&mut reader, MAX_HELLO_LINE_BYTES)
            .await
            .unwrap();
        assert_eq!(line, br#"{"device":"CPU"}"#);
        let mut binary = [0u8; 2];
        reader.read_exact(&mut binary).await.unwrap();
        assert_eq!(binary, [1, 2]);
    }

    #[tokio::test]
    async fn refuses_an_oversized_greeting_before_unbounded_reading() {
        let (mut writer, reader) = tokio::io::duplex(128);
        let mut reader = BufReader::new(reader);
        writer.write_all(b"123456789\n").await.unwrap();
        assert!(read_bounded_line(&mut reader, 8).await.is_err());
    }

    #[tokio::test]
    async fn decodes_binary_span_reply_with_utf8_byte_offsets() {
        let texts = vec!["AéB".to_owned()];
        let (mut writer, mut reader) = tokio::io::duplex(256);
        let mut response = Vec::new();
        response.extend_from_slice(&0u32.to_le_bytes());
        response.extend_from_slice(&1u32.to_le_bytes());
        response.extend_from_slice(&1i32.to_le_bytes());
        response.extend_from_slice(&3i32.to_le_bytes());
        response.extend_from_slice(&0.875f32.to_le_bytes());
        response.push(6);
        response.extend_from_slice(b"PERSON");
        writer.write_all(&response).await.unwrap();
        let found = read_reply(&mut reader, &texts).await.unwrap();
        assert_eq!(
            found,
            vec![vec![MagpiePrivacySpan {
                start: 1,
                end: 3,
                score: 0.875,
                label: "PERSON".into(),
            }]]
        );
    }

    #[tokio::test]
    async fn rejects_spans_inside_utf8_codepoints_or_outside_text() {
        for (start, end) in [(1i32, 2i32), (0, 4)] {
            let (mut writer, mut reader) = tokio::io::duplex(128);
            let mut response = Vec::new();
            response.extend_from_slice(&0u32.to_le_bytes());
            response.extend_from_slice(&1u32.to_le_bytes());
            response.extend_from_slice(&start.to_le_bytes());
            response.extend_from_slice(&end.to_le_bytes());
            response.extend_from_slice(&0.9f32.to_le_bytes());
            response.push(1);
            response.push(b'X');
            writer.write_all(&response).await.unwrap();
            assert!(read_reply(&mut reader, &["é".into()]).await.is_err());
        }
    }

    #[tokio::test]
    async fn bounds_protocol_error_frame_and_does_not_surface_helper_text() {
        let (mut writer, mut reader) = tokio::io::duplex(128);
        let mut response = Vec::new();
        response.extend_from_slice(&1u32.to_le_bytes());
        response.extend_from_slice(&4u32.to_le_bytes());
        response.extend_from_slice(b"oops");
        writer.write_all(&response).await.unwrap();
        let error = read_reply(&mut reader, &["text".into()]).await.unwrap_err();
        assert!(error.contains("classification error"));
        assert!(!error.contains("oops"));
    }

    #[test]
    fn appends_weights_only_for_privacy_models() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let executable = bin.join("privacy");
        std::fs::write(&executable, b"fixture").unwrap();
        let launcher = PluginLauncher {
            command: "./bin/privacy".into(),
            package_file: Some(PackageFile {
                relative: "bin/privacy".into(),
                resolved: executable,
            }),
            args: vec!["--stdio".into()],
        };
        let weights = root.path().join("model.gguf");
        let models = resolve_launcher(root.path(), &launcher, Some(weights.clone())).unwrap();
        assert_eq!(models.args, ["--stdio", weights.to_string_lossy().as_ref()]);
        assert_eq!(models.weights, Some(weights));
        let rules = resolve_launcher(root.path(), &launcher, None).unwrap();
        assert_eq!(rules.args, ["--stdio"]);
        assert_eq!(rules.weights, None);
    }
}
