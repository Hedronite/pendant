//! The live link to the bridge, shared by every screen.
//!
//! - One worker thread holds the WebSocket (`wss://<bridge>/v1/ws`) with
//!   blocking tungstenite over rustls, and hands what arrives to the engine
//!   thread through a channel. nsh 0.5.0's own WebSocket is reachable from
//!   TSX only; this path needs no async runtime.
//! - The engine thread drains that channel on a short interval into
//!   [`Live`]'s signals, and polls `/v1/snapshot` and `/v1/events` with
//!   nsh's `fetch` every [`POLL`].
//!
//! Screens read [`live()`]: `link`, `snapshot`, `inbox`, `error` and
//! `panes`, and call `watch` / `unwatch` for the panes they show.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, Message, WebSocket};

use super::pair::{self, Decision, PairState, Payload, WorktreeRequest, WriteError};
use super::ws::{Down, Frame, SeqTrack, Up};
use super::{Bridge, InboxItem, NetError, Snapshot};

/// How often the snapshot and the inbox are fetched again.
pub const POLL: Duration = Duration::from_secs(3);
/// How often the engine thread takes what the worker received.
const DRAIN: Duration = Duration::from_millis(100);
/// How long one socket read waits before the worker looks at its commands.
const READ_TICK: Duration = Duration::from_millis(200);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// The terminal size asked for when a screen watches a pane.
const COLS: u16 = 80;
const ROWS: u16 = 24;

/// The WebSocket's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// This build has no usable bridge address.
    Unconfigured(String),
    Connecting,
    Open,
    /// Lost or refused; the worker tries again with a growing pause.
    Closed(String),
}

/// What one watched pane has received.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PaneFeed {
    /// Frames seen, the highest `seq`, and any that did not rise.
    pub seq: SeqTrack,
    /// How many of the frames were full ones.
    pub full_frames: u64,
    /// The last frame (base64 ANSI in `bytes`), for the terminal pack.
    pub last: Option<Frame>,
    /// The pane's recent text, sent once when it is watched.
    pub scrollback: Option<String>,
    /// The last operation the bridge refused for this pane.
    pub refused: Option<String>,
    /// Bounded decoded chunk buffer drained by `Route::Terminal`.
    pub queue: crate::terminal::ChunkQueue,
}

/// The shared live state. Copy it freely; it is a handle to signals.
#[derive(Clone, Copy)]
pub struct Live {
    pub link: Signal<Link>,
    /// The last snapshot fetched; `None` until the first one arrives.
    pub snapshot: Signal<Option<Snapshot>>,
    /// The inbox (`/v1/events`): agents that are blocked or done.
    pub inbox: Signal<Vec<InboxItem>>,
    /// The last HTTP failure, cleared by the next success.
    pub error: Signal<Option<String>>,
    /// Watched panes by pane id.
    pub panes: Signal<BTreeMap<String, PaneFeed>>,
    /// This device's pairing with the bridge.
    pub pairing: Signal<PairState>,
    /// Until when the app treats its write grant as open; `None`: closed.
    pub grant_until: Signal<Option<Instant>>,
    /// Interactive terminal control state (Pack 6).
    pub control: Signal<super::control::ControlState>,
}

enum Cmd {
    Watch { pane: String, cols: u16, rows: u16 },
    Unwatch(String),
    Resync(String),
    Send(Up),
}

fn cmd_to_up(cmd: Cmd, watched: &mut BTreeMap<String, (u16, u16)>) -> Up {
    match cmd {
        Cmd::Watch { pane, cols, rows } => {
            watched.insert(pane.clone(), (cols, rows));
            Up::watch(pane, cols, rows)
        }
        Cmd::Unwatch(pane) => {
            watched.remove(&pane);
            Up::unwatch(pane)
        }
        Cmd::Resync(pane) => Up::resync(pane),
        Cmd::Send(up) => up,
    }
}

enum Event {
    Link(Link),
    Down(Down),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchAction {
    Watch,
    Resync,
    Unwatch,
    None,
}

#[derive(Debug, Default)]
struct WatchCounts(BTreeMap<String, usize>);

impl WatchCounts {
    fn acquire(&mut self, pane: &str) -> WatchAction {
        let count = self.0.entry(pane.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        if *count == 1 {
            WatchAction::Watch
        } else {
            WatchAction::Resync
        }
    }

    fn release(&mut self, pane: &str) -> WatchAction {
        let Some(count) = self.0.get_mut(pane) else {
            return WatchAction::None;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            self.0.remove(pane);
            WatchAction::Unwatch
        } else {
            WatchAction::None
        }
    }
}

fn cmd_for_watch(action: WatchAction, pane: &str) -> Option<Cmd> {
    match action {
        WatchAction::Watch => Some(Cmd::Watch {
            pane: pane.to_owned(),
            cols: COLS,
            rows: ROWS,
        }),
        WatchAction::Resync => Some(Cmd::Resync(pane.to_owned())),
        WatchAction::Unwatch | WatchAction::None => None,
    }
}

fn pending_drain(panes: &BTreeMap<String, PaneFeed>, pane: &str) -> (bool, Option<u64>, u64) {
    panes.get(pane).map_or((false, None, 0), |feed| {
        let has_work = !feed.queue.is_empty() || feed.queue.needs_resync();
        (has_work, feed.queue.last_seq(), feed.queue.frames())
    })
}

fn take_drained(
    panes: &mut BTreeMap<String, PaneFeed>,
    pane: &str,
) -> Option<(Vec<crate::terminal::TerminalChunk>, bool, Option<u64>, u64)> {
    panes.get_mut(pane).map(|feed| {
        (
            feed.queue.drain(),
            feed.queue.take_resync(),
            feed.queue.last_seq(),
            feed.queue.frames(),
        )
    })
}

thread_local! {
    /// The worker's command channel, owned by the engine thread.
    static COMMANDS: RefCell<Option<Sender<Cmd>>> = const { RefCell::new(None) };
    /// Reference counts for active pane watchers on the engine thread.
    static WATCH_COUNTS: RefCell<WatchCounts> = RefCell::new(WatchCounts::default());
    /// The root's owner, where [`Live::spawn_detached`] runs tasks.
    static ROOT: RefCell<Option<Owner>> = const { RefCell::new(None) };
    /// Detached tasks still running, by id; each removes itself when done.
    static DETACHED: RefCell<Vec<(u64, Spawned<()>)>> = const { RefCell::new(Vec::new()) };
    static NEXT_DETACHED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

impl Live {
    /// Start frames for `pane` (the agent's `pane_id`).
    ///
    /// Reference-counted per pane: `0 -> 1` sends `Watch`, while additional
    /// watchers (`n -> n + 1`) send `Resync` so the new view gets a full frame.
    pub fn watch(&self, pane: &str) {
        let action = WATCH_COUNTS.with(|counts| counts.borrow_mut().acquire(pane));
        if let Some(cmd) = cmd_for_watch(action, pane) {
            trace(&format!("watch action={action:?} pane={pane}"));
            command(cmd);
        }
    }

    /// Release one watch on `pane`.
    ///
    /// Only `1 -> 0` sends `Unwatch` and removes the pane's feed; `n -> n - 1`
    /// keeps watching, and `0 -> 0` is a safe no-op.
    pub fn unwatch(&self, pane: &str) {
        let action = WATCH_COUNTS.with(|counts| counts.borrow_mut().release(pane));
        if action == WatchAction::Unwatch {
            trace(&format!("unwatch pane={pane}"));
            command(Cmd::Unwatch(pane.to_owned()));
            self.panes.update(|panes| {
                panes.remove(pane);
            });
        }
    }

    /// Ask the bridge to resend one full frame for `pane`.
    pub fn resync(&self, pane: &str) {
        trace(&format!("resync pane={pane}"));
        command(Cmd::Resync(pane.to_owned()));
    }

    /// Drains decoded terminal chunks for `pane`, returning `(chunks, needs_resync, last_seq, frames)`.
    ///
    /// Checks untracked first and returns without notifying subscribers when
    /// the queue is empty and no resync is pending.
    pub fn drain_chunks(
        &self,
        pane: &str,
    ) -> (Vec<crate::terminal::TerminalChunk>, bool, Option<u64>, u64) {
        let (has_work, last_seq, frames) = self
            .panes
            .with_untracked(|panes| pending_drain(panes, pane));
        if !has_work {
            return (Vec::new(), false, last_seq, frames);
        }
        let mut out = None;
        self.panes.update(|panes| {
            out = take_drained(panes, pane);
        });
        out.unwrap_or((Vec::new(), false, last_seq, frames))
    }

    /// Runs `future` to its end under the app's root, not the caller's
    /// page: leaving the page does not cancel it. Its task handle is kept
    /// until it finishes (dropping an nsh task handle cancels the task).
    /// For a write the person started: check the page is still there before
    /// touching its signals.
    pub fn spawn_detached(&self, future: impl std::future::Future<Output = ()> + 'static) {
        spawn_detached(future);
    }

    /// Blocked items in the inbox.
    pub fn blocked(&self) -> usize {
        self.inbox
            .with(|items| items.iter().filter(|item| item.is_blocked()).count())
    }

    /// Whether a grant is open now. Not reactive in time: read it when a
    /// write is about to start, or tick a signal to redraw a countdown.
    pub fn grant_open(&self) -> bool {
        self.grant_until
            .get_untracked()
            .is_some_and(|until| Instant::now() < until)
    }

    /// Pairs this device from the payload text (paste or deep link).
    /// Biometric: once.
    pub async fn pair(&self, payload: &str) -> Result<(), WriteError> {
        self.pair_with(&Payload::parse(payload)?).await
    }

    /// Pairs from a payload already parsed (a `pendant://pair` link).
    pub async fn pair_with(&self, payload: &Payload) -> Result<(), WriteError> {
        let bridge = bridge()?;
        self.pairing.set(PairState::Pairing);
        trace("pair: sending");
        match pair::pair(&bridge, payload).await {
            Ok(device_id) => {
                trace(&format!("pair: paired {device_id}"));
                pair::store_device(Some(&device_id));
                self.pairing.set(PairState::Paired { device_id });
                Ok(())
            }
            Err(err) => {
                trace(&format!("pair: refused: {err}"));
                self.pairing.set(PairState::Unpaired {
                    reason: Some(err.to_string()),
                });
                Err(err)
            }
        }
    }

    /// Opens a write grant for the next [`pair::GRANT_WINDOW`]. Biometric: once.
    pub async fn open_grant(&self) -> Result<(), WriteError> {
        trace("grant: requesting");
        let device = self
            .device()
            .inspect_err(|err| trace(&format!("grant: {err}")))?;
        let result = pair::open_grant(&bridge()?, &device).await;
        match &result {
            Ok(()) => {
                trace("grant: open");
                self.grant_until
                    .set(Some(Instant::now() + pair::GRANT_WINDOW));
            }
            Err(err) => trace(&format!("grant: refused: {err}")),
        }
        self.settle(result)
    }

    /// Sends `text` to the agent's pane. Biometric: once.
    pub async fn prompt(&self, agent: &str, text: &str) -> Result<(), WriteError> {
        trace(&format!("write prompt {agent}: requesting"));
        let device = self.device()?;
        let result = pair::prompt(&bridge()?, &device, agent, text).await;
        trace(&format!("write prompt {agent}: {}", outcome(&result)));
        self.settle(result).map(drop)
    }

    /// Approve (`y`) for a blocked agent. Biometric: once.
    pub async fn approve(&self, agent: &str) -> Result<(), WriteError> {
        self.decide(agent, Decision::Approve).await
    }

    /// Deny (`n`) for a blocked agent. Biometric: once.
    pub async fn deny(&self, agent: &str) -> Result<(), WriteError> {
        self.decide(agent, Decision::Deny).await
    }

    async fn decide(&self, agent: &str, decision: Decision) -> Result<(), WriteError> {
        trace(&format!("write {decision:?} {agent}: requesting"));
        let device = self.device()?;
        let result = pair::decide(&bridge()?, &device, agent, decision).await;
        trace(&format!("write {decision:?} {agent}: {}", outcome(&result)));
        self.settle(result).map(drop)
    }

    /// Creates a worktree; returns herdr's reply. Biometric: once.
    pub async fn worktree_create(
        &self,
        request: &WorktreeRequest,
    ) -> Result<serde_json::Value, WriteError> {
        trace("write worktree: requesting");
        let device = self.device()?;
        let result = pair::worktree_create(&bridge()?, &device, request).await;
        trace(&format!("write worktree: {}", outcome(&result)));
        self.settle(result)
    }

    fn device(&self) -> Result<String, WriteError> {
        match self.pairing.get_untracked() {
            PairState::Paired { device_id } => Ok(device_id),
            _ => {
                trace("write: not paired here");
                Err(WriteError::Unpaired)
            }
        }
    }

    /// Applies what a refusal says about the pairing and the grant.
    fn settle<T>(&self, result: Result<T, WriteError>) -> Result<T, WriteError> {
        match &result {
            Err(WriteError::Unpaired) => {
                trace("pairing dropped: the bridge refused this device");
                pair::store_device(None);
                self.grant_until.set(None);
                self.pairing.set(PairState::Unpaired {
                    reason: Some("the bridge no longer accepts this device".into()),
                });
            }
            Err(WriteError::GrantRequired | WriteError::GrantReleased) => {
                self.grant_until.set(None);
            }
            _ => {}
        }
        result
    }
}

fn bridge() -> Result<Bridge, WriteError> {
    crate::bridge().map_err(|err| WriteError::Net(NetError::Transport(err.to_string())))
}

fn outcome<T>(result: &Result<T, WriteError>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(err) => format!("refused: {err}"),
    }
}

/// [`Live::spawn_detached`] without a `Live` at hand (an event handler).
pub fn spawn_detached(future: impl std::future::Future<Output = ()> + 'static) {
    let id = NEXT_DETACHED.with(|next| {
        let id = next.get();
        next.set(id + 1);
        id
    });
    let run = async move {
        future.await;
        DETACHED.with(|tasks| tasks.borrow_mut().retain(|(task, _)| *task != id));
    };
    let spawned = ROOT.with(|root| match root.borrow().as_ref() {
        Some(owner) => owner.run(|| spawn(run)),
        None => spawn(run),
    });
    DETACHED.with(|tasks| tasks.borrow_mut().push((id, spawned)));
}

pub(crate) fn send_ws(up: Up) {
    command(Cmd::Send(up));
}

pub(crate) fn watched_size(pane: &str) -> Option<(u16, u16)> {
    WATCH_COUNTS.with(|c| c.borrow().0.contains_key(pane).then_some((COLS, ROWS)))
}

fn command(cmd: Cmd) {
    COMMANDS.with(|commands| {
        if let Some(tx) = commands.borrow().as_ref() {
            let _ = tx.send(cmd);
        }
    });
}

/// The live state the root provided.
///
/// # Panics
/// Outside the app's root, where [`start`] has not run.
pub fn live() -> Live {
    use_context::<Live>().expect("net::live::start runs in the app's root")
}

/// Starts the link and provides [`Live`] to everything the current owner
/// makes. The root calls it once; the worker and the polling stop with it.
pub fn start() -> Live {
    let live = Live {
        link: signal(Link::Connecting),
        snapshot: signal(None),
        inbox: signal(Vec::new()),
        error: signal(None),
        panes: signal(BTreeMap::new()),
        pairing: signal(match pair::stored_device() {
            Some(device_id) => PairState::Paired { device_id },
            None => PairState::Unpaired { reason: None },
        }),
        grant_until: signal(None),
        control: signal(super::control::ControlState::default()),
    };
    provide_context(live);
    ROOT.with(|root| *root.borrow_mut() = Some(Owner::current()));
    // Which build is running: the commit given at build time, so a run's
    // log names the exact app it tested.
    trace(&format!(
        "build {}",
        option_env!("PENDANT_BUILD_SHA").unwrap_or("dev")
    ));
    let bridge = match crate::bridge() {
        Ok(bridge) => bridge,
        Err(err) => {
            live.link.set(Link::Unconfigured(err.to_string()));
            return live;
        }
    };

    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (event_tx, event_rx) = mpsc::channel();
    let worker_bridge = bridge.clone();
    let spawned = std::thread::Builder::new()
        .name("pendant-ws".into())
        .spawn(move || worker(worker_bridge, cmd_rx, event_tx));
    if let Err(err) = spawned {
        live.link
            .set(Link::Closed(format!("no worker thread: {err}")));
    }
    COMMANDS.with(|commands| *commands.borrow_mut() = Some(cmd_tx));

    let drain = set_interval(DRAIN, move || drain(&event_rx, live));
    let poll = spawn(async move {
        loop {
            refresh(&bridge, live).await;
            timer(POLL).await;
        }
    });
    // Dropping a task cancels it, so the owner keeps both until it goes;
    // dropping the sender then ends the worker.
    cleanup(move || {
        drop(drain);
        drop(poll);
        COMMANDS.with(|commands| commands.borrow_mut().take());
    });
    live
}

async fn refresh(bridge: &Bridge, live: Live) {
    let snapshot = bridge.snapshot().await;
    let inbox = bridge.inbox().await;
    let mut failure = None;
    match snapshot {
        Ok(snapshot) => live.snapshot.set(Some(snapshot)),
        Err(err) => failure = Some(err.to_string()),
    }
    match inbox {
        Ok(inbox) => live.inbox.set(inbox.items),
        Err(err) => failure = failure.or(Some(err.to_string())),
    }
    live.error.set(failure);
}

fn drain(events: &Receiver<Event>, live: Live) {
    let mut downs = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            Event::Link(link) => {
                super::control::handle_link(live, &link);
                live.link.set(link);
            }
            Event::Down(down) => downs.push(down),
        }
    }
    if !downs.is_empty() {
        super::control::handle_downs(live, &downs);
        live.panes.update(|panes| {
            for down in downs {
                apply(panes, down);
            }
        });
    }
}

fn record_frame(feed: &mut PaneFeed, frame: Frame) {
    feed.seq.observe(frame.seq);
    if frame.full {
        feed.full_frames += 1;
    }
    trace(&format!(
        "frame pane={} seq={} full={} frames={}",
        frame.pane, frame.seq, frame.full, feed.seq.frames
    ));
    if let Err(err) = feed.queue.push_frame(&frame) {
        trace(&format!("decode error pane={}: {err}", frame.pane));
    }
    feed.last = Some(frame);
}

/// Folds one message into the panes' state.
pub fn apply(panes: &mut BTreeMap<String, PaneFeed>, down: Down) {
    match down {
        Down::Frame(frame) => {
            let feed = panes.entry(frame.pane.clone()).or_default();
            record_frame(feed, frame);
        }
        Down::Scrollback { pane, text, .. } => {
            let feed = panes.entry(pane).or_default();
            feed.queue.push_scrollback(&text);
            feed.scrollback = Some(text);
        }
        Down::Refused { pane, op, .. } => {
            panes.entry(pane).or_default().refused = Some(op);
        }
        Down::Attached { .. } | Down::Unknown => {}
    }
}

/// One line to the platform log (logcat on Android) and, on iOS, to the
/// app's stderr (`simctl launch --console`) and the unified log.
pub(crate) fn trace(line: &str) {
    log::info!(target: "pendant", "{line}");
    #[cfg(target_os = "ios")]
    {
        eprintln!("pendant: {line}");
        // The unified log too (`log stream` on the simulator): stderr is
        // not kept when a UI test launches the app. Lines never carry a
        // pairing payload, a key or a signature.
        if let Ok(text) = std::ffi::CString::new(format!("pendant: {line}")) {
            // SAFETY: a constant "%s" format with one NUL-terminated string.
            unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), text.as_ptr()) };
        }
    }
}

// The worker thread.

enum End {
    /// The engine side went away.
    Stop,
    /// The socket ended or failed; try again.
    Lost(String),
}

fn worker(bridge: Bridge, cmds: Receiver<Cmd>, events: Sender<Event>) {
    let tls = tls_config();
    let mut watched: BTreeMap<String, (u16, u16)> = BTreeMap::new();
    let mut backoff = Duration::from_secs(1);
    loop {
        if events.send(Event::Link(Link::Connecting)).is_err() || !absorb(&cmds, &mut watched) {
            return;
        }
        let lost = match connect(&bridge, tls.clone()) {
            Ok(mut socket) => {
                backoff = Duration::from_secs(1);
                trace(&format!("open {}", bridge.ws_url()));
                if events.send(Event::Link(Link::Open)).is_err() {
                    return;
                }
                match session(&mut socket, &cmds, &events, &mut watched) {
                    End::Stop => {
                        let _ = socket.close(None);
                        let _ = socket.flush();
                        return;
                    }
                    End::Lost(why) => why,
                }
            }
            Err(why) => why,
        };
        trace(&format!("closed: {lost}"));
        if events.send(Event::Link(Link::Closed(lost))).is_err() {
            return;
        }
        let until = Instant::now() + backoff;
        while Instant::now() < until {
            std::thread::sleep(READ_TICK);
            if !absorb(&cmds, &mut watched) {
                return;
            }
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// Takes queued commands while the socket is down. `false` once the engine
/// side has gone.
fn absorb(cmds: &Receiver<Cmd>, watched: &mut BTreeMap<String, (u16, u16)>) -> bool {
    loop {
        match cmds.try_recv() {
            Ok(cmd) => {
                let _ = cmd_to_up(cmd, watched);
            }
            Err(TryRecvError::Empty) => return true,
            Err(TryRecvError::Disconnected) => return false,
        }
    }
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

fn session(
    socket: &mut Socket,
    cmds: &Receiver<Cmd>,
    events: &Sender<Event>,
    watched: &mut BTreeMap<String, (u16, u16)>,
) -> End {
    // Watches made before this socket opened (or before a reconnect).
    let panes: BTreeSet<_> = watched.keys().cloned().collect();
    for pane in panes {
        let (cols, rows) = watched[&pane];
        if let Err(why) = send(socket, &Up::watch(pane, cols, rows)) {
            return End::Lost(why);
        }
    }
    loop {
        loop {
            let up = match cmds.try_recv() {
                Ok(cmd) => cmd_to_up(cmd, watched),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return End::Stop,
            };
            if let Err(why) = send(socket, &up) {
                return End::Lost(why);
            }
        }
        match socket.read() {
            Ok(Message::Text(text)) => {
                if let Some(down) = Down::parse(text.as_str()) {
                    if events.send(Event::Down(down)).is_err() {
                        return End::Stop;
                    }
                }
            }
            Ok(Message::Close(_)) => return End::Lost("the bridge closed the socket".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(err)) if is_tick(&err) => {
                // Read timeout: a chance to send pongs and take commands.
                match socket.flush() {
                    Ok(()) => {}
                    Err(tungstenite::Error::Io(err)) if is_tick(&err) => {}
                    Err(err) => return End::Lost(err.to_string()),
                }
            }
            Err(err) => return End::Lost(err.to_string()),
        }
    }
}

fn is_tick(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn send(socket: &mut Socket, up: &Up) -> Result<(), String> {
    socket
        .send(Message::text(up.to_json()))
        .map_err(|err| err.to_string())
}

fn connect(bridge: &Bridge, tls: Arc<rustls::ClientConfig>) -> Result<Socket, String> {
    let (host, port) = bridge.host_port();
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("cannot resolve the bridge: {err}"))?;
    let mut last = String::from("no address for the bridge");
    let mut tcp = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                tcp = Some(stream);
                break;
            }
            Err(err) => last = format!("cannot connect: {err}"),
        }
    }
    let tcp = tcp.ok_or(last)?;
    let setup = |tcp: &TcpStream| -> std::io::Result<TcpStream> {
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.try_clone()
    };
    let handle = setup(&tcp).map_err(|err| format!("socket setup: {err}"))?;

    let mut request = bridge
        .ws_url()
        .into_client_request()
        .map_err(|err| format!("bad request: {err}"))?;
    // The bridge accepts an upgrade only from its own Serve origin.
    let origin = HeaderValue::from_str(bridge.origin()).map_err(|err| err.to_string())?;
    request.headers_mut().insert("Origin", origin);

    let (socket, _response) =
        tungstenite::client_tls_with_config(request, tcp, None, Some(Connector::Rustls(tls)))
            .map_err(|err| format!("handshake: {err}"))?;
    // From here a read waits at most one tick, so commands are not stuck
    // behind a quiet socket.
    handle
        .set_read_timeout(Some(READ_TICK))
        .map_err(|err| format!("socket setup: {err}"))?;
    Ok(socket)
}

/// rustls with ring and the webpki roots: no platform TLS, no async runtime.
fn tls_config() -> Arc<rustls::ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("ring supports the default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    Arc::new(config)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    thread_local! { static TRX: RefCell<Option<Receiver<Cmd>>> = const { RefCell::new(None) }; }
    pub(crate) fn test_hook(reset: Option<(&str, usize)>) -> Vec<String> {
        let mut w = BTreeMap::new();
        let out = TRX.with_borrow(|r| {
            r.iter()
                .flat_map(Receiver::try_iter)
                .map(|c| cmd_to_up(c, &mut w).to_json())
                .collect()
        });
        if let Some((p, n)) = reset {
            let (tx, rx) = mpsc::channel();
            COMMANDS.set(Some(tx));
            TRX.set(Some(rx));
            WATCH_COUNTS.with_borrow_mut(|c| {
                let _ = if n == 0 {
                    c.0.remove(p)
                } else {
                    c.0.insert(p.into(), n)
                };
            });
        }
        out
    }

    fn frame(pane: &str, seq: u64, full: bool) -> Down {
        Down::Frame(Frame {
            v: 1,
            pane: pane.into(),
            full,
            seq,
            bytes: String::new(),
            width: 80,
            height: 24,
        })
    }

    #[test]
    fn frames_fold_into_their_pane() {
        let mut panes = BTreeMap::new();
        for down in [
            Down::Scrollback {
                v: 1,
                pane: "w1:p2".into(),
                text: "MARKER-B".into(),
            },
            frame("w1:p2", 1, true),
            frame("w1:p2", 2, false),
            frame("w1:p3", 5, true),
            frame("w1:p2", 2, false),
            Down::Refused {
                v: 1,
                pane: "w1:p2".into(),
                op: "input".into(),
                reason: None,
            },
            Down::Unknown,
        ] {
            apply(&mut panes, down);
        }
        let p2 = &panes["w1:p2"];
        assert_eq!(p2.seq.frames, 3);
        assert_eq!(p2.seq.last(), Some(2));
        assert_eq!(p2.seq.out_of_order, 1);
        assert_eq!(p2.full_frames, 1);
        assert_eq!(p2.scrollback.as_deref(), Some("MARKER-B"));
        assert_eq!(p2.refused.as_deref(), Some("input"));
        assert_eq!(panes["w1:p3"].seq.last(), Some(5));
        assert_eq!(panes.len(), 2);
    }

    #[test]
    fn queued_commands_survive_until_the_socket_opens() {
        let (tx, rx) = mpsc::channel();
        let mut watched = BTreeMap::new();
        tx.send(Cmd::Watch {
            pane: "w1:p1".into(),
            cols: 80,
            rows: 24,
        })
        .unwrap();
        tx.send(Cmd::Watch {
            pane: "w1:p2".into(),
            cols: 100,
            rows: 30,
        })
        .unwrap();
        tx.send(Cmd::Unwatch("w1:p1".into())).unwrap();
        assert!(absorb(&rx, &mut watched));
        assert_eq!(
            watched.into_iter().collect::<Vec<_>>(),
            [("w1:p2".to_owned(), (100, 30))]
        );
        drop(tx);
        assert!(!absorb(&rx, &mut BTreeMap::new()));
    }

    /// Drives the worker against a running bridge:
    /// `PENDANT_BRIDGE_URL=https://… PENDANT_WATCH_PANE=w1:p1 cargo test
    /// --manifest-path app/Cargo.toml -- --ignored --nocapture live_socket`.
    #[test]
    #[ignore = "needs a running bridge (PENDANT_BRIDGE_URL at run time)"]
    fn live_socket_sees_rising_frames() {
        let url = std::env::var("PENDANT_BRIDGE_URL").expect("PENDANT_BRIDGE_URL");
        let pane = std::env::var("PENDANT_WATCH_PANE").unwrap_or_else(|_| "w1:p1".into());
        let want: u64 = std::env::var("PENDANT_WANT_FRAMES")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(3);
        let bridge = Bridge::parse(&url).expect("an https origin");
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (event_tx, event_rx) = mpsc::channel();
        let worker = std::thread::spawn(move || worker(bridge, cmd_rx, event_tx));
        cmd_tx
            .send(Cmd::Watch {
                pane: pane.clone(),
                cols: COLS,
                rows: ROWS,
            })
            .unwrap();

        let mut panes = BTreeMap::new();
        let mut links = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match event_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(Event::Link(link)) => links.push(link),
                Ok(Event::Down(down)) => apply(&mut panes, down),
                Err(_) => {}
            }
            if panes.get(&pane).is_some_and(|feed| feed.seq.frames >= want) {
                break;
            }
        }
        drop(cmd_tx);
        worker.join().unwrap();

        let feed = panes.get(&pane).cloned().unwrap_or_default();
        println!(
            "links={links:?} pane={pane} frames={} last_seq={:?} out_of_order={} full={} scrollback_chars={}",
            feed.seq.frames,
            feed.seq.last(),
            feed.seq.out_of_order,
            feed.full_frames,
            feed.scrollback.as_deref().map_or(0, str::len),
        );
        assert!(
            links.contains(&Link::Open),
            "the socket never opened: {links:?}"
        );
        assert!(feed.seq.frames >= want, "too few frames");
        assert_eq!(feed.seq.out_of_order, 0, "seq did not rise");
    }

    #[test]
    fn the_tls_config_builds_with_roots() {
        let config = tls_config();
        assert!(!config.alpn_protocols.iter().any(|p| p == b"h2"));
    }

    #[test]
    fn watch_refcount_lifecycle() {
        let mut counts = WatchCounts::default();
        assert_eq!(counts.release("p1"), WatchAction::None);
        assert_eq!(counts.acquire("p1"), WatchAction::Watch);
        assert_eq!(counts.acquire("p1"), WatchAction::Resync);
        assert_eq!(counts.acquire("p1"), WatchAction::Resync);
        assert_eq!(counts.release("p1"), WatchAction::None);
        assert_eq!(counts.release("p1"), WatchAction::None);
        assert_eq!(counts.release("p1"), WatchAction::Unwatch);
        assert_eq!(counts.release("p1"), WatchAction::None);
        assert_eq!(counts.acquire("p1"), WatchAction::Watch);
        assert!(matches!(
            cmd_for_watch(WatchAction::Watch, "p1"),
            Some(Cmd::Watch { pane, .. }) if pane == "p1"
        ));
        assert!(matches!(
            cmd_for_watch(WatchAction::Resync, "p1"),
            Some(Cmd::Resync(pane)) if pane == "p1"
        ));
        assert!(cmd_for_watch(WatchAction::Unwatch, "p1").is_none());
        assert!(cmd_for_watch(WatchAction::None, "p1").is_none());
    }

    #[test]
    fn pending_drain_reports_scrollback_empty_and_resync() {
        let mut panes = BTreeMap::new();
        assert_eq!(pending_drain(&panes, "p1"), (false, None, 0));
        panes.insert("p1".to_owned(), PaneFeed::default());
        assert_eq!(pending_drain(&panes, "p1"), (false, None, 0));
        if let Some(feed) = panes.get_mut("p1") {
            feed.queue.push_scrollback("initial text");
        }
        assert_eq!(pending_drain(&panes, "p1"), (true, None, 0));
        let drained = take_drained(&mut panes, "p1");
        assert_eq!(
            drained.as_ref().map(|d| (d.0.len(), d.1, d.2, d.3)),
            Some((1, false, None, 0))
        );
        assert!(take_drained(&mut panes, "missing").is_none());
        assert_eq!(pending_drain(&panes, "p1"), (false, None, 0));
        let gap = crate::net::ws::Frame {
            v: 1,
            pane: "p1".to_owned(),
            seq: 1,
            full: false,
            width: 80,
            height: 24,
            bytes: "YQ==".to_owned(),
        };
        let gap2 = crate::net::ws::Frame {
            seq: 5,
            ..gap.clone()
        };
        if let Some(feed) = panes.get_mut("p1") {
            assert_eq!(feed.queue.push_frame(&gap), Ok(()));
            assert_eq!(feed.queue.push_frame(&gap2), Ok(()));
            let _ = feed.queue.drain();
        }
        assert_eq!(pending_drain(&panes, "p1"), (true, Some(5), 2));
    }
}
