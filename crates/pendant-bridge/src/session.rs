//! One phone WebSocket. Envelope version is 1, multiplexed by pane id.
//!
//! `input`, `resize`, and `scroll` require a signed `attach` and active grant.

use std::collections::{BTreeMap, HashMap, VecDeque};

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use pendant_herdr::{ControlReader, ControlWriter, HerdrClient, HerdrError, TerminalFrame};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::control::{
    attached_json, parse_control_cmd, refused_json, validate_pane_id, ControlCmd, ControlFields,
    ControlReject,
};
use crate::AppState;

pub const ENVELOPE_VERSION: u32 = 1;

/// Terminal frame envelope serialized over the bridge WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireFrame {
    pub full: bool,
    pub seq: u64,
    pub bytes: String,
    pub width: u32,
    pub height: u32,
}

/// Per-phone frame queue. A seq gap or a flooded queue yields one `full` frame.
#[derive(Debug)]
pub struct PhoneQueue {
    cap: usize,
    items: VecDeque<WireFrame>,
    need_full: bool,
    last_full: Option<WireFrame>,
    expect: Option<u64>,
}

impl PhoneQueue {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            items: VecDeque::new(),
            need_full: false,
            last_full: None,
            expect: None,
        }
    }

    pub fn push_observed(&mut self, frame: WireFrame) {
        let gap = self
            .expect
            .is_some_and(|prev| frame.seq > prev.saturating_add(1));
        self.expect = Some(frame.seq);
        if frame.full {
            self.last_full = Some(frame.clone());
        }
        if gap {
            if let Some(full) = self.last_full.clone() {
                self.enqueue(full);
            }
            return;
        }
        self.enqueue(frame);
    }

    fn enqueue(&mut self, frame: WireFrame) {
        if self.items.len() >= self.cap {
            if !frame.full {
                self.need_full = true;
                return;
            }
            self.items.clear();
            self.need_full = false;
        } else if self.need_full && !frame.full {
            return;
        }
        if frame.full {
            self.need_full = false;
        }
        self.items.push_back(frame);
    }

    pub fn pop(&mut self) -> Option<WireFrame> {
        let item = self.items.pop_front()?;
        if self.items.is_empty() && self.need_full {
            self.need_full = false;
            if let Some(full) = self.last_full.clone() {
                self.items.push_back(full);
            }
        }
        Some(item)
    }
}

#[derive(Debug, Deserialize)]
struct Up {
    v: u32,
    pane: String,
    #[serde(rename = "type")]
    kind: String,
    cols: Option<u16>,
    rows: Option<u16>,
    /// Accepted and ignored on reserved verbs. `attach` verifies it.
    #[serde(default)]
    sig: Option<String>,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    challenge: Option<String>,
    #[serde(default)]
    bytes: Option<String>,
    #[serde(default)]
    direction: Option<String>,
    #[serde(default)]
    lines: Option<u32>,
}

struct ActiveControl {
    writer: ControlWriter,
    abort: tokio::task::AbortHandle,
}

type FullMap = std::sync::Arc<std::sync::Mutex<HashMap<String, WireFrame>>>;

struct SocketCtx {
    state: AppState,
    tx: mpsc::Sender<String>,
    fulls: FullMap,
    watches: BTreeMap<String, tokio::task::AbortHandle>,
    watch_sizes: BTreeMap<String, (u16, u16)>,
    controls: BTreeMap<String, ActiveControl>,
    attached: Option<String>,
}

pub async fn run_socket(socket: WebSocket, state: AppState) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<String>(64);
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let mut ctx = SocketCtx {
        state,
        tx,
        fulls: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
        watches: BTreeMap::new(),
        watch_sizes: BTreeMap::new(),
        controls: BTreeMap::new(),
        attached: None,
    };

    while let Some(Ok(msg)) = stream.next().await {
        let Message::Text(text) = msg else {
            continue;
        };
        let Ok(up) = serde_json::from_str::<Up>(text.as_str()) else {
            continue;
        };
        if up.v != ENVELOPE_VERSION {
            continue;
        }
        dispatch_up(&mut ctx, up).await;
    }

    for (_, handle) in std::mem::take(&mut ctx.watches) {
        handle.abort();
    }
    release_all_controls(&mut ctx).await;
    writer.abort();
}

fn spawn_watch(
    herdr: HerdrClient,
    tx: mpsc::Sender<String>,
    pane: String,
    cols: u16,
    rows: u16,
    cap: usize,
    fulls: std::sync::Arc<std::sync::Mutex<HashMap<String, WireFrame>>>,
) -> tokio::task::AbortHandle {
    let task = tokio::spawn(async move {
        let mut obs = match herdr.observe(&pane, cols, rows).await {
            Ok(obs) => obs,
            Err(_) => return,
        };
        let mut queue = PhoneQueue::new(cap);
        loop {
            let frame = match obs.next_frame().await {
                Ok(frame) => frame,
                Err(_) => break,
            };
            queue.push_observed(WireFrame {
                full: frame.full,
                seq: frame.seq,
                bytes: frame.bytes_b64,
                width: frame.width,
                height: frame.height,
            });
            while let Some(out) = queue.pop() {
                if out.full {
                    if let Ok(mut map) = fulls.lock() {
                        map.insert(pane.clone(), out.clone());
                    }
                }
                if tx.send(frame_json(&pane, &out)).await.is_err() {
                    return;
                }
            }
        }
    });
    task.abort_handle()
}

async fn dispatch_up(ctx: &mut SocketCtx, up: Up) {
    match up.kind.as_str() {
        "watch" => handle_watch(ctx, up).await,
        "unwatch" => handle_unwatch(ctx, &up.pane).await,
        "resync" => handle_resync(ctx, &up.pane).await,
        _ => dispatch_control_up(ctx, &up).await,
    }
}

async fn dispatch_control_up(ctx: &mut SocketCtx, up: &Up) {
    match up.kind.as_str() {
        "attach" => handle_attach(ctx, up).await,
        "detach" => release_all_controls(ctx).await,
        "input" | "resize" | "scroll" => handle_control_op(ctx, up).await,
        _ => {}
    }
}

async fn handle_watch(ctx: &mut SocketCtx, up: Up) {
    let already = ctx.watches.contains_key(&up.pane);
    if admit_watch(ctx.watches.len(), already, &up.pane).is_err() {
        send_line(&ctx.tx, refused_json(&up.pane, "watch", None)).await;
        return;
    }
    let cols = up.cols.unwrap_or(80);
    let rows = up.rows.unwrap_or(24);
    ctx.watch_sizes.insert(up.pane.clone(), (cols, rows));
    if let Some(prev) = ctx.watches.remove(&up.pane) {
        prev.abort();
    }
    send_scrollback(&ctx.state.herdr, &ctx.tx, &up.pane).await;
    let handle = spawn_watch(
        ctx.state.herdr.clone(),
        ctx.tx.clone(),
        up.pane.clone(),
        cols,
        rows,
        ctx.state.queue_cap,
        std::sync::Arc::clone(&ctx.fulls),
    );
    ctx.watches.insert(up.pane, handle);
}

async fn handle_unwatch(ctx: &mut SocketCtx, pane: &str) {
    if let Some(prev) = ctx.watches.remove(pane) {
        prev.abort();
    }
    stop_control(ctx, pane);
}

fn stop_control(ctx: &mut SocketCtx, pane: &str) {
    ctx.watch_sizes.remove(pane);
    if let Some(active) = ctx.controls.remove(pane) {
        graceful_release(active);
    }
}

async fn handle_resync(ctx: &SocketCtx, pane: &str) {
    if let Some(full) = ctx.fulls.lock().ok().and_then(|map| map.get(pane).cloned()) {
        send_line(&ctx.tx, frame_json(pane, &full)).await;
    }
}

async fn handle_attach(ctx: &mut SocketCtx, up: &Up) {
    let ok = up.device_id.as_deref().is_some_and(|id| {
        ctx.state
            .pairing
            .attach(id, up.sig.as_deref(), up.challenge.as_deref())
    });
    if ok {
        ctx.attached = up.device_id.clone();
        send_line(&ctx.tx, attached_json(&up.pane)).await;
    } else {
        send_line(&ctx.tx, refused_json(&up.pane, "attach", None)).await;
    }
}

async fn send_line(tx: &mpsc::Sender<String>, line: String) {
    drop(tx.send(line).await);
}

async fn refuse_control(ctx: &SocketCtx, pane: &str, op: &str, reject: ControlReject) {
    send_line(&ctx.tx, refused_json(pane, op, Some(reject.reason()))).await;
}

fn graceful_release(mut active: ActiveControl) {
    tokio::spawn(async move {
        drop(active.writer.release().await);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        active.abort.abort();
    });
}

async fn release_all_controls(ctx: &mut SocketCtx) {
    for (_, active) in std::mem::take(&mut ctx.controls) {
        graceful_release(active);
    }
    if let Some(id) = ctx.attached.take() {
        ctx.state.pairing.release(&id);
    }
}

async fn check_control_gate(ctx: &mut SocketCtx, pane: &str) -> Option<ControlReject> {
    let Some(device_id) = ctx.attached.as_deref() else {
        return Some(ControlReject::Unattached);
    };
    if !ctx.state.pairing.grant_active(device_id) {
        release_all_controls(ctx).await;
        return Some(ControlReject::GrantInactive);
    }
    validate_pane_id(pane).err()
}

async fn handle_control_op(ctx: &mut SocketCtx, up: &Up) {
    if let Some(reject) = check_control_gate(ctx, &up.pane).await {
        refuse_control(ctx, &up.pane, &up.kind, reject).await;
        return;
    }
    let fields = ControlFields {
        op: &up.kind,
        bytes: up.bytes.as_deref(),
        cols: up.cols,
        rows: up.rows,
        direction: up.direction.as_deref(),
        lines: up.lines,
    };
    let cmd = match parse_control_cmd(&fields) {
        Ok(cmd) => cmd,
        Err(reject) => {
            refuse_control(ctx, &up.pane, &up.kind, reject).await;
            return;
        }
    };
    if !ctx.controls.contains_key(&up.pane) {
        if let Err(reject) = open_control_pane(ctx, &up.pane).await {
            refuse_control(ctx, &up.pane, &up.kind, reject).await;
            return;
        }
    }
    send_control_cmd(ctx, &up.pane, &up.kind, cmd).await;
}

async fn open_control_pane(ctx: &mut SocketCtx, pane: &str) -> Result<(), ControlReject> {
    let (cols, rows) = ctx.watch_sizes.get(pane).copied().unwrap_or((80, 24));
    let mut session = ctx
        .state
        .herdr
        .control(pane, cols, rows)
        .await
        .map_err(|_e| ControlReject::Unavailable)?;
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), session.next_frame())
        .await
        .map_err(|_e| ControlReject::Unavailable)?
        .map_err(|e| map_herdr_control_err(&e))?;
    if let Some(prev) = ctx.watches.remove(pane) {
        prev.abort();
    }
    let (writer, reader) = session.split();
    let abort = spawn_control_reader(
        reader,
        ctx.tx.clone(),
        pane.to_owned(),
        ctx.state.queue_cap,
        std::sync::Arc::clone(&ctx.fulls),
        first,
    );
    ctx.controls
        .insert(pane.to_owned(), ActiveControl { writer, abort });
    Ok(())
}

fn map_herdr_control_err(err: &HerdrError) -> ControlReject {
    if matches!(err, HerdrError::AlreadyAttached) {
        ControlReject::AlreadyAttached
    } else {
        ControlReject::Unavailable
    }
}

async fn write_control_cmd(
    watch_sizes: &mut BTreeMap<String, (u16, u16)>,
    active: &mut ActiveControl,
    pane: &str,
    cmd: ControlCmd,
) -> Result<(), HerdrError> {
    match cmd {
        ControlCmd::Input { bytes_b64 } => active.writer.send_input_b64(&bytes_b64).await,
        ControlCmd::Resize { cols, rows } => {
            watch_sizes.insert(pane.to_owned(), (cols, rows));
            active.writer.send_resize(cols, rows).await
        }
        ControlCmd::Scroll { direction, lines } => {
            active.writer.send_scroll(direction, lines).await
        }
    }
}

fn drop_dead_control(ctx: &mut SocketCtx, pane: &str) {
    if let Some(dead) = ctx.controls.remove(pane) {
        dead.abort.abort();
    }
}

async fn send_control_cmd(ctx: &mut SocketCtx, pane: &str, op: &str, cmd: ControlCmd) {
    if ctx
        .controls
        .get(pane)
        .is_some_and(|active| active.abort.is_finished())
    {
        drop_dead_control(ctx, pane);
        refuse_control(ctx, pane, op, ControlReject::Unavailable).await;
        return;
    }
    let Some(active) = ctx.controls.get_mut(pane) else {
        refuse_control(ctx, pane, op, ControlReject::Unavailable).await;
        return;
    };
    if write_control_cmd(&mut ctx.watch_sizes, active, pane, cmd)
        .await
        .is_err()
    {
        drop_dead_control(ctx, pane);
        refuse_control(ctx, pane, op, ControlReject::Unavailable).await;
    }
}

fn spawn_control_reader(
    mut reader: ControlReader,
    tx: mpsc::Sender<String>,
    pane: String,
    cap: usize,
    fulls: FullMap,
    first: TerminalFrame,
) -> tokio::task::AbortHandle {
    let task = tokio::spawn(async move {
        let mut queue = PhoneQueue::new(cap);
        if !forward_frame(&tx, &pane, &fulls, &mut queue, first).await {
            return;
        }
        loop {
            let Ok(frame) = reader.next_frame().await else {
                return;
            };
            if !forward_frame(&tx, &pane, &fulls, &mut queue, frame).await {
                return;
            }
        }
    });
    task.abort_handle()
}

async fn forward_frame(
    tx: &mpsc::Sender<String>,
    pane: &str,
    fulls: &FullMap,
    queue: &mut PhoneQueue,
    frame: TerminalFrame,
) -> bool {
    let wire = WireFrame {
        full: frame.full,
        seq: frame.seq,
        bytes: frame.bytes_b64,
        width: frame.width,
        height: frame.height,
    };
    if wire.full {
        if let Ok(mut map) = fulls.lock() {
            map.insert(pane.to_owned(), wire.clone());
        }
    }
    queue.push_observed(wire);
    while let Some(out) = queue.pop() {
        if tx.send(frame_json(pane, &out)).await.is_err() {
            return false;
        }
    }
    true
}

fn frame_json(pane: &str, frame: &WireFrame) -> String {
    json!({
        "v": ENVELOPE_VERSION,
        "pane": pane,
        "type": "frame",
        "full": frame.full,
        "seq": frame.seq,
        "bytes": frame.bytes,
        "width": frame.width,
        "height": frame.height,
    })
    .to_string()
}

async fn send_scrollback(herdr: &HerdrClient, tx: &mpsc::Sender<String>, pane: &str) {
    let value = match herdr
        .rpc(
            "pane.read",
            json!({
                "pane_id": pane,
                "source": "recent",
                "format": "text",
                "strip_ansi": false
            }),
        )
        .await
    {
        Ok(value) => value,
        Err(_) => return,
    };
    let text = scroll_text(&value);
    let _ = tx
        .send(
            json!({
                "v": ENVELOPE_VERSION,
                "pane": pane,
                "type": "scrollback",
                "text": text,
            })
            .to_string(),
        )
        .await;
}

fn scroll_text(value: &Value) -> String {
    value
        .pointer("/read/text")
        .or_else(|| value.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub const MAX_WATCHES: usize = 8;
pub const MAX_PANE_ID: usize = 128;

/// One connection may watch at most [`MAX_WATCHES`] panes. A pane id longer than
/// [`MAX_PANE_ID`] bytes is refused. Re-watching an open pane does not count as new.
pub fn admit_watch(open: usize, already: bool, pane: &str) -> Result<(), ()> {
    if pane.is_empty() || pane.len() > MAX_PANE_ID || pane.starts_with('-') {
        return Err(());
    }
    if !already && open >= MAX_WATCHES {
        return Err(());
    }
    Ok(())
}

/// Writes are allowed only for `…/.config/herdr/sessions/<name>/herdr.sock`.
/// `.` and `..` components are refused, including after symlink resolution.
pub fn canonical_scratch(path: &std::path::Path) -> Option<std::path::PathBuf> {
    if has_dot_components(path) {
        return None;
    }
    let canonical = std::fs::canonicalize(path).ok()?;
    if socket_shape(&canonical) {
        Some(canonical)
    } else {
        None
    }
}

pub fn scratch_socket(path: &std::path::Path) -> bool {
    canonical_scratch(path).is_some()
}

fn has_dot_components(path: &std::path::Path) -> bool {
    use std::path::Component;
    // `Path::components` drops a `.` in the middle of an absolute path, so the
    // raw segments are checked too.
    let raw = path.to_str().is_none_or(|text| {
        text.split(['/', '\\'])
            .any(|part| part == "." || part == "..")
    });
    raw || path
        .components()
        .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
}

fn socket_shape(path: &std::path::Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let n = parts.len();
    n >= 5
        && parts[n - 1] == "herdr.sock"
        && parts[n - 3] == "sessions"
        && parts[n - 4] == "herdr"
        && parts[n - 5] == ".config"
        && !parts[n - 2].is_empty()
        && !has_dot_components(path)
}

pub fn approve_key(key: &str) -> bool {
    const BAR: &[&str] = &[
        "y", "n", "1", "2", "3", "4", "enter", "esc", "tab", "space", "up", "down", "left",
        "right", "ctrl+c", "ctrl+d", "ctrl+z",
    ];
    let key = key.trim().to_ascii_lowercase().replace("ctrl-", "ctrl+");
    BAR.contains(&key.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full(seq: u64) -> WireFrame {
        WireFrame {
            full: true,
            seq,
            bytes: "YQ==".into(),
            width: 40,
            height: 12,
        }
    }

    fn incr(seq: u64) -> WireFrame {
        WireFrame {
            full: false,
            seq,
            bytes: "Yg==".into(),
            width: 40,
            height: 12,
        }
    }

    #[test]
    fn seq_gap_yields_one_full() {
        let mut queue = PhoneQueue::new(8);
        queue.push_observed(full(1));
        let first = queue.pop().unwrap();
        queue.push_observed(incr(3));
        let recovery = queue.pop().unwrap();
        assert!(first.full);
        assert_eq!(first.seq, 1);
        assert!(recovery.full);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn flooded_queue_drains_one_full() {
        let mut queue = PhoneQueue::new(1);
        queue.push_observed(full(1));
        queue.push_observed(incr(2));
        queue.push_observed(incr(3));
        let first = queue.pop().unwrap();
        let drained = queue.pop().unwrap();
        assert!(first.full);
        assert!(drained.full);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn scratch_socket_is_a_named_session_path() {
        let dir = tempfile::tempdir().unwrap();
        let ok = dir.path().join(".config/herdr/sessions/g1/herdr.sock");
        std::fs::create_dir_all(ok.parent().unwrap()).unwrap();
        std::fs::write(&ok, b"").unwrap();
        assert!(scratch_socket(&ok));
        let live = dir.path().join(".config/herdr/herdr.sock");
        std::fs::create_dir_all(live.parent().unwrap()).unwrap();
        std::fs::write(&live, b"").unwrap();
        assert!(!scratch_socket(&live));
    }

    #[test]
    fn scratch_socket_rejects_a_missing_path_and_dotdot() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join(".config/herdr/sessions/g1/herdr.sock");
        assert!(!missing.exists());
        assert!(std::fs::canonicalize(&missing).is_err());
        assert!(!scratch_socket(&missing));

        let walked = dir
            .path()
            .join(".config/herdr/sessions/g1/../../herdr.sock");
        assert!(std::fs::canonicalize(&walked).is_err());
        assert!(!scratch_socket(&walked));
    }

    #[test]
    fn scratch_socket_rejects_parent_dir_and_a_symlink_that_walks_out() {
        let walked = std::path::Path::new("/tmp/work/.config/herdr/sessions/g1/../../herdr.sock");
        assert!(!scratch_socket(walked));
        let dotted = std::path::Path::new("/tmp/work/.config/herdr/sessions/./g1/herdr.sock");
        assert!(!scratch_socket(dotted));

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("herdr.sock"), b"").unwrap();
        let sessions = dir.path().join(".config/herdr/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::os::unix::fs::symlink(&outside, sessions.join("alias")).unwrap();
        let linked = sessions.join("alias").join("herdr.sock");
        assert!(!scratch_socket(&linked));
    }

    #[test]
    fn canonical_scratch_follows_a_symlink_that_stays_inside_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real/.config/herdr/sessions/g1/herdr.sock");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, b"").unwrap();
        let link_dir = dir.path().join("link/.config/herdr/sessions/g1");
        std::fs::create_dir_all(&link_dir).unwrap();
        let link = link_dir.join("herdr.sock");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let resolved = canonical_scratch(&link).unwrap();
        assert_eq!(resolved, std::fs::canonicalize(&real).unwrap());
        assert_ne!(resolved, link);
    }

    #[test]
    fn one_connection_watches_at_most_eight_panes_and_long_ids_are_refused() {
        assert!(admit_watch(7, false, "w1:p1").is_ok());
        assert!(admit_watch(8, true, "w1:p1").is_ok());
        assert!(admit_watch(8, false, "w1:p9").is_err());
        let long = "p".repeat(129);
        assert!(admit_watch(0, false, &long).is_err());
        assert!(admit_watch(0, false, &"p".repeat(128)).is_ok());
    }

    #[test]
    fn approve_bar_rejects_other_keys() {
        assert!(approve_key("y"));
        assert!(approve_key("ctrl+c"));
        assert!(approve_key("Ctrl-d"));
        assert!(!approve_key("rm"));
        assert!(!approve_key("a"));
    }
}

#[cfg(test)]
mod dial {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, UnixListener};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    fn origin_request(
        url: &str,
        origin: &str,
    ) -> tokio_tungstenite::tungstenite::http::Request<()> {
        let mut req = url.into_client_request().unwrap();
        req.headers_mut().insert("Origin", origin.parse().unwrap());
        req
    }

    const MARKER: &str = "PENDANT-BRIDGE-G1-MARKER";

    /// FAKE herdr binary. This test does not spawn the real herdr.
    #[tokio::test]
    async fn websocket_dials_loopback_and_speaks_the_envelope() {
        let dir = tempfile::tempdir().unwrap();
        let sock_path = dir.path().join(".config/herdr/sessions/g1/herdr.sock");
        std::fs::create_dir_all(sock_path.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stream);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: Value = serde_json::from_str(line.trim()).unwrap_or(Value::Null);
                    let id = req.get("id").and_then(Value::as_str).unwrap_or("");
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = if method == "pane.read" {
                        json!({"text": format!("seed {MARKER}")})
                    } else if method == "events.subscribe" {
                        json!({"type": "subscription_started"})
                    } else {
                        json!({"ok": true})
                    };
                    let resp = json!({"id": id, "result": result});
                    let mut stream = reader.into_inner();
                    let _ = stream.write_all(format!("{resp}\n").as_bytes()).await;
                    if method == "events.subscribe" {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                });
            }
        });

        let script = dir.path().join("fake-herdr");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s\\n' '{\"type\":\"terminal.frame\",\"seq\":1,\"encoding\":\"ansi\",\"width\":40,\"height\":12,\"full\":true,\"bytes\":\"YQ==\"}'\nprintf '%s\\n' '{\"type\":\"terminal.frame\",\"seq\":2,\"encoding\":\"ansi\",\"width\":40,\"height\":12,\"full\":false,\"bytes\":\"Yg==\"}'\nsleep 30\n",
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = tcp.local_addr().unwrap();
        let port = addr.port();
        let state = crate::AppState {
            herdr: HerdrClient::with_herdr_bin(&sock_path, &script),
            queue_cap: 8,
            bind: addr,
            serve_origin: None,
            pairing: crate::pairing::Pairing::new(),
        };
        tokio::spawn(async move {
            let _ = axum::serve(tcp, crate::app(state)).await;
        });

        let url = format!("ws://127.0.0.1:{port}/v1/ws");
        let (mut ws, _) = tokio_tungstenite::connect_async(origin_request(
            &url,
            &format!("http://127.0.0.1:{port}"),
        ))
        .await
        .unwrap();
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            r#"{"v":1,"pane":"w1:p1","type":"watch","cols":40,"rows":12}"#.into(),
        ))
        .await
        .unwrap();

        let mut saw_marker = false;
        let mut seqs = Vec::new();
        for _ in 0..6 {
            let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("timed out waiting for a frame")
                .unwrap()
                .unwrap();
            let text = msg.into_text().unwrap();
            let body: Value = serde_json::from_str(&text).unwrap();
            if body["type"] == "scrollback" && body["text"].as_str().unwrap_or("").contains(MARKER)
            {
                saw_marker = true;
            }
            if body["type"] == "frame" {
                seqs.push(body["seq"].as_u64().unwrap());
                if seqs.len() == 2 {
                    break;
                }
            }
        }
        assert!(saw_marker, "scrollback missing the marker");
        assert!(seqs.len() >= 2 && seqs[1] > seqs[0]);

        for op in ["input", "resize", "scroll"] {
            let payload = format!(r#"{{"v":1,"pane":"w1:p1","type":"{op}","sig":"ignored"}}"#);
            ws.send(tokio_tungstenite::tungstenite::Message::Text(
                payload.into(),
            ))
            .await
            .unwrap();
            let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let body: Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
            assert_eq!(body["type"], "refused");
            assert_eq!(body["op"], op);
        }
        drop(ws);

        let (mut again, _) = tokio_tungstenite::connect_async(origin_request(
            &url,
            &format!("http://127.0.0.1:{port}"),
        ))
        .await
        .unwrap();
        again
            .send(tokio_tungstenite::tungstenite::Message::Text(
                r#"{"v":1,"pane":"w1:p1","type":"watch","cols":40,"rows":12}"#.into(),
            ))
            .await
            .unwrap();
        let mut reconnect_full = false;
        for _ in 0..4 {
            let msg = tokio::time::timeout(Duration::from_secs(2), again.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let body: Value = serde_json::from_str(&msg.into_text().unwrap()).unwrap();
            if body["type"] == "frame" {
                assert!(body["full"].as_bool().unwrap());
                reconnect_full = true;
                break;
            }
        }
        assert!(
            reconnect_full,
            "reconnect did not start with one full frame"
        );
    }
}

#[cfg(test)]
#[path = "control_ws_tests.rs"]
mod control_ws_tests;
