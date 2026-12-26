//! Interactive `herdr terminal session control` stdio child (Pack 6 G1).
//!
//! Spawns `herdr [--session <name>] terminal session control <target> --cols C --rows R`
//! **without** `--takeover`. Communicates with newline-delimited JSON on stdin/stdout.

use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::error::HerdrError;
use crate::line::{read_limited_line, MAX_HERDR_LINE};
use crate::observe::TerminalFrame;
use crate::paths::named_session;
use crate::HerdrClient;

/// Scroll direction accepted by `herdr terminal session control`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScrollDirection {
    /// Scroll upward into history.
    Up,
    /// Scroll downward toward live output.
    Down,
}

impl ScrollDirection {
    /// Wire string expected by `terminal.scroll`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

#[derive(Debug, Deserialize)]
struct FrameLine {
    seq: u64,
    #[serde(default)]
    encoding: String,
    width: u32,
    height: u32,
    full: bool,
    bytes: String,
}

/// Builds argv for `herdr terminal session control` without `--takeover`.
///
/// # Errors
///
/// Returns [`HerdrError::BadObserveTarget`] if `target` is empty or starts with `-`.
pub fn build_control_argv(
    socket_path: &Path,
    target: &str,
    cols: u16,
    rows: u16,
) -> Result<Vec<String>, HerdrError> {
    if target.is_empty() || target.starts_with('-') {
        return Err(HerdrError::BadObserveTarget);
    }
    let mut argv = Vec::new();
    if let Some(name) = named_session(socket_path) {
        argv.push("--session".into());
        argv.push(name);
    }
    argv.extend([
        "terminal".into(),
        "session".into(),
        "control".into(),
        target.to_owned(),
        "--cols".into(),
        cols.to_string(),
        "--rows".into(),
        rows.to_string(),
    ]);
    Ok(argv)
}

/// Formats one `terminal.input` NDJSON command line (without trailing newline).
pub fn format_input_line(bytes_b64: &str) -> String {
    json!({"type": "terminal.input", "bytes": bytes_b64}).to_string()
}

/// Formats one `terminal.resize` NDJSON command line (without trailing newline).
pub fn format_resize_line(cols: u16, rows: u16) -> String {
    json!({"type": "terminal.resize", "cols": cols, "rows": rows}).to_string()
}

/// Formats one `terminal.scroll` NDJSON command line (without trailing newline).
pub fn format_scroll_line(direction: ScrollDirection, lines: u32) -> String {
    json!({"type": "terminal.scroll", "direction": direction.as_str(), "lines": lines}).to_string()
}

/// Formats one `terminal.release` NDJSON command line (without trailing newline).
pub fn format_release_line() -> String {
    json!({"type": "terminal.release"}).to_string()
}

/// Whether a `terminal.closed` reason signals an active controller conflict.
pub fn is_already_attached_reason(reason: &str) -> bool {
    reason
        .to_ascii_lowercase()
        .contains("already has an attached client")
}

/// Parses one NDJSON line emitted by `herdr terminal session control`.
///
/// Returns `Ok(None)` for unrelated event types, [`HerdrError::AlreadyAttached`]
/// for conflict closures, and [`HerdrError::EmptyResponse`] for other closures.
///
/// # Errors
///
/// Returns [`HerdrError`] on malformed JSON or `terminal.closed`.
pub fn parse_control_line(trimmed: &str) -> Result<Option<TerminalFrame>, HerdrError> {
    let raw: Value = serde_json::from_str(trimmed)?;
    let kind = raw.get("type").and_then(Value::as_str);
    if kind == Some("terminal.closed") {
        let reason = raw.get("reason").and_then(Value::as_str).unwrap_or("");
        return Err(closed_error(reason));
    }
    if kind != Some("terminal.frame") {
        return Ok(None);
    }
    let frame: FrameLine = serde_json::from_value(raw.clone())?;
    Ok(Some(TerminalFrame {
        seq: frame.seq,
        full: frame.full,
        encoding: frame.encoding,
        width: frame.width,
        height: frame.height,
        bytes_b64: frame.bytes,
        raw,
    }))
}

fn closed_error(reason: &str) -> HerdrError {
    if is_already_attached_reason(reason) {
        HerdrError::AlreadyAttached
    } else {
        HerdrError::EmptyResponse
    }
}

/// Standard RFC 4648 base64 encoder (avoids adding a new crate dependency).
fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = usize::from(chunk.first().copied().unwrap_or(0));
        let b1 = usize::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = usize::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 * 65_536) + (b1 * 256) + b2;
        let ch = |idx: usize| char::from(TABLE.get(idx).copied().unwrap_or(b'='));
        out.push(ch((triple >> 18) & 0x3f));
        out.push(ch((triple >> 12) & 0x3f));
        let c2 = if chunk.len() > 1 {
            ch((triple >> 6) & 0x3f)
        } else {
            '='
        };
        let c3 = if chunk.len() > 2 {
            ch(triple & 0x3f)
        } else {
            '='
        };
        out.push(c2);
        out.push(c3);
    }
    out
}

/// Writable stdin handle for a split [`ControlSession`].
#[derive(Debug)]
pub struct ControlWriter {
    stdin: ChildStdin,
}

impl ControlWriter {
    async fn write_line(&mut self, line: &str) -> Result<(), HerdrError> {
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        self.stdin.write_all(&buf).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    /// Sends raw base64-encoded terminal input bytes.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::BadControlInput`] if empty, or I/O error if closed.
    pub async fn send_input_b64(&mut self, bytes_b64: &str) -> Result<(), HerdrError> {
        if bytes_b64.is_empty() {
            return Err(HerdrError::BadControlInput("empty input payload".into()));
        }
        self.write_line(&format_input_line(bytes_b64)).await
    }

    /// Encodes and sends raw terminal input bytes.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::BadControlInput`] if empty, or I/O error if closed.
    pub async fn send_input(&mut self, bytes: &[u8]) -> Result<(), HerdrError> {
        if bytes.is_empty() {
            return Err(HerdrError::BadControlInput("empty input bytes".into()));
        }
        self.send_input_b64(&encode_base64(bytes)).await
    }

    /// Sends a terminal resize command.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::Io`] if stdin is closed.
    pub async fn send_resize(&mut self, cols: u16, rows: u16) -> Result<(), HerdrError> {
        self.write_line(&format_resize_line(cols, rows)).await
    }

    /// Sends a scroll command.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::Io`] if stdin is closed.
    pub async fn send_scroll(
        &mut self,
        direction: ScrollDirection,
        lines: u32,
    ) -> Result<(), HerdrError> {
        self.write_line(&format_scroll_line(direction, lines)).await
    }

    /// Sends `terminal.release` so `herdr` detaches cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::Io`] if stdin is closed.
    pub async fn release(&mut self) -> Result<(), HerdrError> {
        self.write_line(&format_release_line()).await
    }
}

/// Readable stdout/child handle for a split [`ControlSession`].
#[derive(Debug)]
pub struct ControlReader {
    child: Child,
    stdout: BufReader<ChildStdout>,
}

async fn wait_closed_err(child: &mut Child) -> HerdrError {
    let status = child.wait().await.ok();
    HerdrError::CliFailed {
        status: status.and_then(|s| s.code()).unwrap_or(1),
        stderr: "control stdout closed".into(),
    }
}

async fn read_control_line(
    stdout: &mut BufReader<ChildStdout>,
    child: &mut Child,
) -> Result<String, HerdrError> {
    match read_limited_line(stdout, MAX_HERDR_LINE).await {
        Ok(line) => Ok(line),
        Err(HerdrError::EmptyResponse) => Err(wait_closed_err(child).await),
        Err(err) => Err(err),
    }
}

fn parse_nonempty_control(line: &str) -> Result<Option<TerminalFrame>, HerdrError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    parse_control_line(trimmed)
}

impl ControlReader {
    /// Reads the next `terminal.frame` from stdout.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::AlreadyAttached`] on attach conflict, or
    /// [`HerdrError::EmptyResponse`] / [`HerdrError::CliFailed`] on close.
    pub async fn next_frame(&mut self) -> Result<TerminalFrame, HerdrError> {
        loop {
            let line = read_control_line(&mut self.stdout, &mut self.child).await?;
            if let Some(frame) = parse_nonempty_control(&line)? {
                return Ok(frame);
            }
        }
    }
}

/// `herdr terminal session control` stdio child. Always spawned without `--takeover`.
#[derive(Debug)]
pub struct ControlSession {
    /// Full argv passed to `Command::new`.
    pub argv: Vec<String>,
    /// True when a test fake binary was spawned rather than `herdr`.
    pub fake_binary: bool,
    writer: ControlWriter,
    reader: ControlReader,
}

impl ControlSession {
    /// Splits this session into independent stdin writer and stdout reader halves.
    pub fn split(self) -> (ControlWriter, ControlReader) {
        (self.writer, self.reader)
    }

    /// Reads the next `terminal.frame` from stdout.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::AlreadyAttached`] on attach conflict, or close error.
    pub async fn next_frame(&mut self) -> Result<TerminalFrame, HerdrError> {
        self.reader.next_frame().await
    }

    /// Sends base64-encoded input bytes.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError`] if empty or closed.
    pub async fn send_input_b64(&mut self, bytes_b64: &str) -> Result<(), HerdrError> {
        self.writer.send_input_b64(bytes_b64).await
    }

    /// Sends raw input bytes.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError`] if empty or closed.
    pub async fn send_input(&mut self, bytes: &[u8]) -> Result<(), HerdrError> {
        self.writer.send_input(bytes).await
    }

    /// Sends a resize command.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError`] if closed.
    pub async fn send_resize(&mut self, cols: u16, rows: u16) -> Result<(), HerdrError> {
        self.writer.send_resize(cols, rows).await
    }

    /// Sends a scroll command.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError`] if closed.
    pub async fn send_scroll(
        &mut self,
        direction: ScrollDirection,
        lines: u32,
    ) -> Result<(), HerdrError> {
        self.writer.send_scroll(direction, lines).await
    }

    /// Sends `terminal.release`.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError`] if closed.
    pub async fn release(&mut self) -> Result<(), HerdrError> {
        self.writer.release().await
    }
}

fn spawn_control_stderr(child: &mut Child) {
    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut sink = [0u8; 4096];
            loop {
                match stderr.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        });
    }
}

fn take_control_pipes(
    child: &mut Child,
) -> Result<(ChildStdin, BufReader<ChildStdout>), HerdrError> {
    let stdin = child.stdin.take().ok_or_else(|| HerdrError::CliFailed {
        status: 1,
        stderr: "control stdin was not piped".into(),
    })?;
    let stdout = child
        .stdout
        .take()
        .map(BufReader::new)
        .ok_or_else(|| HerdrError::CliFailed {
            status: 1,
            stderr: "control stdout was not piped".into(),
        })?;
    Ok((stdin, stdout))
}

impl HerdrClient {
    /// Spawns `herdr [--session <name>] terminal session control <target> --cols N --rows N`.
    ///
    /// Never passes `--takeover`. Isolates `HERDR_SOCKET_PATH` and clears `HERDR_SESSION`.
    ///
    /// # Errors
    ///
    /// Returns [`HerdrError::BadObserveTarget`] for invalid targets or spawn I/O errors.
    pub async fn control(
        &self,
        target: &str,
        cols: u16,
        rows: u16,
    ) -> Result<ControlSession, HerdrError> {
        let argv = build_control_argv(self.socket_path(), target, cols, rows)?;
        let mut cmd = Command::new(self.herdr_bin_path());
        cmd.args(&argv)
            .env("HERDR_SOCKET_PATH", self.socket_path())
            .env_remove("HERDR_SESSION")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(|e| HerdrError::CliFailed {
            status: 1,
            stderr: format!("spawn control failed: {e}"),
        })?;
        spawn_control_stderr(&mut child);
        let (stdin, stdout) = take_control_pipes(&mut child)?;
        let fake_binary =
            self.herdr_bin_path().file_name().and_then(|n| n.to_str()) != Some("herdr");
        let mut full_argv = vec![self.herdr_bin_path().to_string_lossy().into_owned()];
        full_argv.extend(argv);
        Ok(ControlSession {
            argv: full_argv,
            fake_binary,
            writer: ControlWriter { stdin },
            reader: ControlReader { child, stdout },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn shell_quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }

    #[test]
    fn pure_argv_ndjson_and_base64_helpers() {
        let sock = Path::new("/tmp/.config/herdr/sessions/s1/herdr.sock");
        let argv = build_control_argv(sock, "w1:p2", 100, 30).ok();
        assert_eq!(
            argv,
            Some(vec![
                "--session".into(),
                "s1".into(),
                "terminal".into(),
                "session".into(),
                "control".into(),
                "w1:p2".into(),
                "--cols".into(),
                "100".into(),
                "--rows".into(),
                "30".into(),
            ])
        );
        assert!(argv.is_some_and(|a| !a.iter().any(|s| s == "--takeover")));
        assert!(matches!(
            build_control_argv(sock, "-bad", 80, 24),
            Err(HerdrError::BadObserveTarget)
        ));
        assert!(matches!(
            build_control_argv(sock, "", 80, 24),
            Err(HerdrError::BadObserveTarget)
        ));
    }

    #[test]
    fn ndjson_formatters_and_base64_match_schema() {
        assert_eq!(
            format_input_line("YQ=="),
            r#"{"bytes":"YQ==","type":"terminal.input"}"#
        );
        assert_eq!(
            format_resize_line(100, 30),
            r#"{"cols":100,"rows":30,"type":"terminal.resize"}"#
        );
        assert_eq!(
            format_scroll_line(ScrollDirection::Up, 5),
            r#"{"direction":"up","lines":5,"type":"terminal.scroll"}"#
        );
        assert_eq!(
            format_scroll_line(ScrollDirection::Down, 2),
            r#"{"direction":"down","lines":2,"type":"terminal.scroll"}"#
        );
        assert_eq!(format_release_line(), r#"{"type":"terminal.release"}"#);
        assert_eq!(encode_base64(b"a"), "YQ==");
        assert_eq!(encode_base64(b"ab"), "YWI=");
        assert_eq!(encode_base64(b"abc"), "YWJj");
    }

    #[test]
    fn parse_control_line_maps_frames_closed_and_already_attached() {
        assert!(is_already_attached_reason(
            "terminal attach failed: terminal term_1 already has an attached client; retry with --takeover"
        ));
        assert!(!is_already_attached_reason("detached"));

        let frame = parse_control_line(
            r#"{"type":"terminal.frame","seq":1,"encoding":"ansi","width":80,"height":24,"full":true,"bytes":"G1tI"}"#,
        );
        assert!(matches!(frame, Ok(Some(f)) if f.seq == 1 && f.full && f.bytes_b64 == "G1tI"));
        assert!(matches!(
            parse_control_line(r#"{"type":"terminal.notice"}"#),
            Ok(None)
        ));
        assert!(matches!(
            parse_control_line(
                r#"{"type":"terminal.closed","reason":"terminal term_1 already has an attached client; retry with --takeover"}"#
            ),
            Err(HerdrError::AlreadyAttached)
        ));
        assert!(matches!(
            parse_control_line(r#"{"type":"terminal.closed","reason":"detached"}"#),
            Err(HerdrError::EmptyResponse)
        ));
    }

    #[tokio::test]
    async fn control_transcript_sends_ndjson_without_takeover() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else {
            return;
        };
        let argv_log = dir.path().join("argv.txt");
        let stdin_log = dir.path().join("stdin.ndjson");
        let script = dir.path().join("fake-herdr");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nprintf '%s\\n' '{{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":80,\"height\":24,\"full\":true,\"bytes\":\"G1tI\"}}'\ncat > {}\n",
            shell_quote(&argv_log),
            shell_quote(&stdin_log),
        );
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(meta) = std::fs::metadata(&script) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            assert!(std::fs::set_permissions(&script, perms).is_ok());
        }

        let sock = dir
            .path()
            .join(".config/herdr/sessions/pendant-p6-test/herdr.sock");
        let client = HerdrClient::with_herdr_bin(&sock, &script);
        let session_res = client.control("w1:p1", 80, 24).await;
        assert!(session_res.is_ok());
        if let Ok(mut session) = session_res {
            assert!(session.fake_binary);
            assert!(!session.argv.iter().any(|a| a == "--takeover"));
            assert!(session.next_frame().await.is_ok());
            assert!(session.send_input(b"hi").await.is_ok());
            assert!(session.send_input_b64("YQ==").await.is_ok());
            assert!(session.send_resize(100, 30).await.is_ok());
            assert!(session.send_scroll(ScrollDirection::Up, 5).await.is_ok());
            assert!(session.release().await.is_ok());
            wait_for_stdin(&stdin_log, "terminal.release").await;
            drop(session);
        }
        verify_transcript_logs(&argv_log, &stdin_log).await;
    }

    async fn wait_for_stdin(stdin_log: &Path, needle: &str) {
        for _ in 0..100 {
            if std::fs::read_to_string(stdin_log)
                .unwrap_or_default()
                .contains(needle)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    async fn verify_transcript_logs(argv_log: &Path, stdin_log: &Path) {
        let logged_argv = std::fs::read_to_string(argv_log).unwrap_or_default();
        assert!(logged_argv.contains("control"));
        assert!(!logged_argv.contains("--takeover"));
        let logged_in = std::fs::read_to_string(stdin_log).unwrap_or_default();
        assert!(logged_in.contains(r#""type":"terminal.input""#));
        assert!(logged_in.contains(r#""bytes":"aGk=""#));
        assert!(logged_in.contains(r#""bytes":"YQ==""#));
        assert!(logged_in.contains(r#""type":"terminal.resize""#));
        assert!(logged_in.contains(r#""type":"terminal.scroll""#));
        assert!(logged_in.contains(r#""type":"terminal.release""#));
    }

    #[tokio::test]
    async fn control_maps_already_attached_closed_event() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else {
            return;
        };
        let script = dir.path().join("fake-herdr");
        let body = "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"terminal.closed\",\"reason\":\"terminal attach failed: terminal term_1 already has an attached client; retry with --takeover\"}'\n";
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(meta) = std::fs::metadata(&script) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            assert!(std::fs::set_permissions(&script, perms).is_ok());
        }
        let client = HerdrClient::with_herdr_bin(dir.path().join("herdr.sock"), &script);
        let session_res = client.control("w1:p1", 80, 24).await;
        assert!(session_res.is_ok());
        if let Ok(mut session) = session_res {
            let res = session.next_frame().await;
            assert!(matches!(res, Err(HerdrError::AlreadyAttached)));
        }
    }

    #[tokio::test]
    async fn control_drains_large_stderr_without_blocking() {
        let Some(dir) = tempfile::tempdir().ok() else {
            return;
        };
        let script = dir.path().join("fake-herdr");
        let body = r##"#!/bin/sh
yes 0123456789012345678901234567890123456789012345678901234567890123 | head -n 2000 >&2
printf '%s\n' '{"type":"terminal.frame","seq":1,"encoding":"ansi","width":80,"height":24,"full":true,"bytes":"G1tI"}'
"##;
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(meta) = std::fs::metadata(&script) {
            let mut perms = meta.permissions();
            perms.set_mode(0o755);
            assert!(std::fs::set_permissions(&script, perms).is_ok());
        }
        let client = HerdrClient::with_herdr_bin(dir.path().join("herdr.sock"), &script);
        let Ok(mut session) = client.control("w1:p1", 80, 24).await else {
            unreachable!("spawn failed");
        };
        let frame =
            tokio::time::timeout(std::time::Duration::from_secs(2), session.next_frame()).await;
        assert!(matches!(frame, Ok(Ok(f)) if f.seq == 1));
    }
}
