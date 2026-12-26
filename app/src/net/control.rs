//! App-side WebSocket interactive terminal control state & senders (Pack 6).
//!
//! All write operations (`input`, `resize`, `scroll`) are gated behind
//! [`ControlState::Attached`], which only transitions after foreground
//! biometric unlock and a signed WS `attach` accepted by the bridge.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

use super::live::{self, spawn_detached, trace, Link, Live};
use super::pair::{self, off_thread, WriteError};
use super::ws::{Down, Up};
use super::{Bridge, NetError};
use crate::keystore::{DeviceKey, KeyError};
use crate::terminal::{chunk_input_bytes, ResizeTracker, ScrollDir, MAX_WS_INPUT_BYTES};

/// Interactive terminal control lifecycle for the active WS session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ControlState {
    /// Read-only observe mode (initial state, after `detach`, or on disconnect).
    #[default]
    Locked,
    /// Biometric unlock and WS `attach` are in flight.
    Attaching,
    /// Bridge accepted `attach`; interactive writes are permitted.
    Attached,
    /// Bridge or local gate refused attach/control; UI stays read-only.
    Refused {
        /// Human-readable or structured refusal code (e.g. `"already_attached"`).
        reason: String,
    },
}

/// Pure event projection of control-relevant bridge messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ControlDown<'a> {
    /// Bridge accepted interactive `attach`.
    Attached,
    /// Bridge refused an operation.
    Refused {
        /// Operation name from `Down::Refused`.
        op: &'a str,
        /// Optional structured reason from `Down::Refused`.
        reason: Option<&'a str>,
    },
}

/// Returns `true` when `op` belongs to interactive terminal control.
pub fn is_control_op(op: &str) -> bool {
    matches!(op, "attach" | "detach" | "input" | "resize" | "scroll")
}

/// Whether `Down::Refused` dropped the bridge's `ControlSession` and requires
/// re-sending `Up::watch` so read-only output never freezes (G1b Nit N1).
pub fn should_rewatch_after_refusal(reason: Option<&str>) -> bool {
    matches!(reason, Some("grant_inactive" | "unattached"))
}

/// Applies one control-relevant bridge event. Returns `true` when the caller
/// should re-send `Up::watch` to keep read-only frames flowing (G1b Nit N1).
pub fn apply_down_control(state: &mut ControlState, event: ControlDown<'_>) -> bool {
    match event {
        ControlDown::Attached => {
            *state = ControlState::Attached;
            false
        }
        ControlDown::Refused { op, reason } => {
            if !is_control_op(op) {
                return false;
            }
            *state = ControlState::Refused {
                reason: reason.unwrap_or(op).to_owned(),
            };
            should_rewatch_after_refusal(reason)
        }
    }
}

/// Resets control state when the WebSocket drops (never silently re-attaches).
pub fn on_ws_disconnect(state: &mut ControlState) {
    *state = ControlState::Locked;
}

/// Returns `true` only when interactive writes may be sent on the wire.
pub fn can_send_write(state: &ControlState) -> bool {
    matches!(state, ControlState::Attached)
}

/// Domain-separated WS attach signing payload matching bridge `pairing.rs`.
pub fn format_attach_message(device_id: &str, challenge: &str) -> Vec<u8> {
    format!("pendant-attach:v1\n{device_id}\n{challenge}").into_bytes()
}

/// Splits raw input bytes safely (`<= 4096` B) and base64-encodes each chunk.
pub fn encode_b64_chunks(bytes: &[u8]) -> Vec<String> {
    chunk_input_bytes(bytes, MAX_WS_INPUT_BYTES)
        .into_iter()
        .map(|chunk| STANDARD.encode(chunk))
        .collect()
}

fn control_down_from(down: &Down) -> Option<(&str, ControlDown<'_>)> {
    match down {
        Down::Attached { pane, .. } => Some((pane, ControlDown::Attached)),
        Down::Refused {
            pane, op, reason, ..
        } => Some((
            pane,
            ControlDown::Refused {
                op,
                reason: reason.as_deref(),
            },
        )),
        _ => None,
    }
}

pub(crate) fn handle_link(live: Live, link: &Link) {
    if matches!(link, Link::Closed(_)) {
        handle_disconnect(live);
    }
}

pub(crate) fn handle_downs(live: Live, downs: &[Down]) {
    for down in downs {
        handle_down_event(live, down);
    }
}

pub(crate) fn handle_disconnect(live: Live) {
    let mut next = live.control.get_untracked();
    on_ws_disconnect(&mut next);
    live.control.set(next);
}

/// Handles `Down::Attached` and `Down::Refused` inside `live::drain`.
pub(crate) fn handle_down_event(live: Live, down: &Down) {
    let Some((pane, event)) = control_down_from(down) else {
        return;
    };
    let mut st = live.control.get_untracked();
    let rewatch = apply_down_control(&mut st, event);
    live.control.set(st);
    if rewatch {
        rewatch_if_open(pane);
    }
    trace(&format!("control event pane={pane} rewatch={rewatch}"));
}

fn rewatch_if_open(pane: &str) {
    if let Some((cols, rows)) = live::watched_size(pane) {
        live::send_ws(Up::watch(pane, cols, rows));
    }
}

fn apply_attach_result(
    live: Live,
    pane: String,
    result: Result<(String, String, String), WriteError>,
) {
    match result {
        Ok((device_id, challenge, sig)) => {
            live::send_ws(Up::attach(pane, device_id, challenge, sig));
        }
        Err(err) => {
            live.control.set(ControlState::Refused {
                reason: err.to_string(),
            });
        }
    }
}

async fn sign_attach_with<F>(
    device_id: &str,
    challenge: &str,
    signer: F,
) -> Result<String, WriteError>
where
    F: FnOnce(Vec<u8>) -> Result<Vec<u8>, KeyError> + Send + 'static,
{
    let msg = format_attach_message(device_id, challenge);
    off_thread(move || signer(msg))
        .await
        .unwrap_or(Err(KeyError::Os(-1)))
        .map(|der| STANDARD.encode(der))
        .map_err(WriteError::Key)
}

fn sign_with_device_key(msg: &[u8]) -> Result<Vec<u8>, KeyError> {
    DeviceKey::load()?
        .ok_or(KeyError::NotFound)
        .and_then(|key| key.sign(msg, "Unlock interactive terminal input"))
}

fn configured_bridge() -> Result<Bridge, WriteError> {
    crate::bridge().map_err(|err| WriteError::Net(NetError::Transport(err.to_string())))
}

async fn open_and_challenge(live: Live) -> Result<String, WriteError> {
    live.open_grant().await?;
    configured_bridge()?
        .challenge()
        .await
        .map_err(WriteError::Net)
}

async fn prepare_attach(live: Live) -> Result<(String, String, String), WriteError> {
    let device_id = pair::stored_device().ok_or(WriteError::Unpaired)?;
    let challenge = open_and_challenge(live).await?;
    let sig = sign_attach_with(&device_id, &challenge, |msg| sign_with_device_key(&msg)).await?;
    Ok((device_id, challenge, sig))
}

/// Starts foreground biometric unlock and sends signed WS `attach` for `pane_id`.
pub fn attach_control(live: Live, pane_id: &str) {
    live.control.set(ControlState::Attaching);
    let pane = pane_id.to_owned();
    spawn_detached(async move {
        let result = prepare_attach(live).await;
        apply_attach_result(live, pane, result);
    });
}

/// Releases interactive control, resets to [`ControlState::Locked`], and
/// re-sends `Up::watch` if `pane_id` is still watched (G1b Nit N1).
pub fn detach_control(live: Live, pane_id: &str) {
    live.control.set(ControlState::Locked);
    live.grant_until.set(None);
    live::send_ws(Up::detach(pane_id));
    rewatch_if_open(pane_id);
}

/// Sends raw bytes chunked to `<= 4096` B base64 when control is [`ControlState::Attached`].
pub fn send_input(live: Live, pane_id: &str, bytes: &[u8]) {
    if !can_send_write(&live.control.get_untracked()) {
        return;
    }
    for b64 in encode_b64_chunks(bytes) {
        live::send_ws(Up::input(pane_id, b64));
    }
}

/// Sends clamped WS `resize` when control is [`ControlState::Attached`].
pub fn send_resize(live: Live, pane_id: &str, cols: u16, rows: u16) {
    if !can_send_write(&live.control.get_untracked()) {
        return;
    }
    if let Some((c, r)) = ResizeTracker::clamp(cols, rows) {
        live::send_ws(Up::resize(pane_id, c, r));
    }
}

/// Sends bounded WS `scroll` when control is [`ControlState::Attached`].
pub fn send_scroll(live: Live, pane_id: &str, direction: ScrollDir, lines: u32) {
    if !can_send_write(&live.control.get_untracked()) || lines == 0 {
        return;
    }
    live::send_ws(Up::scroll(pane_id, direction.as_str(), lines.min(1000)));
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

    use std::collections::BTreeMap;

    use nsh_core::element::reactive::Runtime;
    use nsh_core::prelude::signal;

    use super::*;
    use crate::net::pair::PairState;

    fn make_live() -> Live {
        Live {
            link: signal(Link::Open),
            snapshot: signal(None),
            inbox: signal(Vec::new()),
            error: signal(None),
            panes: signal(BTreeMap::new()),
            pairing: signal(PairState::Unpaired { reason: None }),
            grant_until: signal(None),
            control: signal(ControlState::default()),
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        fn noop(_: *const ()) {}
        fn clone(p: *const ()) -> RawWaker {
            RawWaker::new(p, &VTABLE)
        }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, noop, noop, noop);
        // SAFETY: vtable ignores the pointer and never dereferences it.
        let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(future);
        loop {
            if let Poll::Ready(val) = fut.as_mut().poll(&mut cx) {
                return val;
            }
            std::thread::yield_now();
        }
    }

    #[test]
    fn control_state_attach_and_refuse_transitions() {
        let mut st = ControlState::default();
        assert_eq!(st, ControlState::Locked);
        assert!(!can_send_write(&st));
        assert!(!apply_down_control(&mut st, ControlDown::Attached));
        assert_eq!(st, ControlState::Attached);
        assert!(can_send_write(&st));
        assert!(!apply_down_control(
            &mut st,
            ControlDown::Refused {
                op: "watch",
                reason: Some("grant_inactive"),
            }
        ));
        assert_eq!(st, ControlState::Attached);
        assert!(!apply_down_control(
            &mut st,
            ControlDown::Refused {
                op: "input",
                reason: Some("already_attached"),
            }
        ));
        assert_eq!(
            st,
            ControlState::Refused {
                reason: "already_attached".into()
            }
        );
        assert!(!can_send_write(&st));
    }

    #[test]
    fn control_rewatch_fallback_and_disconnect() {
        let mut st = ControlState::Attached;
        assert!(apply_down_control(
            &mut st,
            ControlDown::Refused {
                op: "input",
                reason: Some("grant_inactive"),
            }
        ));
        assert!(should_rewatch_after_refusal(Some("unattached")));
        assert!(!should_rewatch_after_refusal(Some("invalid_payload")));
        assert!(!should_rewatch_after_refusal(None));
        assert!(!apply_down_control(
            &mut st,
            ControlDown::Refused {
                op: "attach",
                reason: None,
            }
        ));
        assert_eq!(
            st,
            ControlState::Refused {
                reason: "attach".into()
            }
        );
        on_ws_disconnect(&mut st);
        assert_eq!(st, ControlState::Locked);
    }

    #[test]
    fn attach_message_and_b64_chunking_match_bridge_contract() {
        assert_eq!(
            format_attach_message("dev-1", "ch-9"),
            b"pendant-attach:v1\ndev-1\nch-9"
        );
        assert!(is_control_op("attach"));
        assert!(is_control_op("detach"));
        assert!(is_control_op("input"));
        assert!(is_control_op("resize"));
        assert!(is_control_op("scroll"));
        assert!(!is_control_op("watch"));

        let chunks = encode_b64_chunks(&"a".repeat(5000).into_bytes());
        assert_eq!(chunks.len(), 2);
        let decoded_len = chunks
            .iter()
            .flat_map(|c| STANDARD.decode(c).unwrap_or_default())
            .count();
        assert_eq!(decoded_len, 5000);
    }

    #[test]
    fn live_senders_gate_and_clamp() {
        let rt = Runtime::default();
        let _g = rt.enter();
        let _ = live::tests::test_hook(Some(("w1:p1", 0)));
        let live = make_live();
        send_input(live, "w1:p1", b"nope");
        send_resize(live, "w1:p1", 80, 24);
        send_scroll(live, "w1:p1", ScrollDir::Up, 5);
        assert!(live::tests::test_hook(None).is_empty());

        live.control.set(ControlState::Attached);
        send_input(live, "w1:p1", b"hi");
        send_resize(live, "w1:p1", 999, 120);
        send_resize(live, "w1:p1", 0, 24);
        send_scroll(live, "w1:p1", ScrollDir::Up, 5000);
        send_scroll(live, "w1:p1", ScrollDir::Down, 0);
        let sent = live::tests::test_hook(None);
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().any(|j| j.contains("\"type\":\"input\"")));
        assert!(sent.iter().any(|j| j.contains("\"cols\":500")));
        assert!(sent.iter().any(|j| j.contains("\"lines\":1000")));
    }

    #[test]
    fn live_handlers_rewatch_and_disconnect() {
        let rt = Runtime::default();
        let _g = rt.enter();
        let _ = live::tests::test_hook(Some(("w1:p1", 0)));
        let live = make_live();
        let _ = live::tests::test_hook(Some(("w1:p1", 1)));
        handle_link(live, &Link::Open);
        handle_downs(
            live,
            &[
                Down::Unknown,
                Down::Attached {
                    v: 1,
                    pane: "w1:p1".into(),
                },
            ],
        );
        assert_eq!(live.control.get_untracked(), ControlState::Attached);

        let refused = Down::Refused {
            v: 1,
            pane: "w1:p1".into(),
            op: "input".into(),
            reason: Some("grant_inactive".into()),
        };
        handle_down_event(live, &refused);
        assert_eq!(
            live.control.get_untracked(),
            ControlState::Refused {
                reason: "grant_inactive".into()
            }
        );
        detach_control(live, "w1:p1");
        assert_eq!(live.control.get_untracked(), ControlState::Locked);
        live.control.set(ControlState::Attached);
        handle_link(live, &Link::Closed("lost".into()));
        assert_eq!(live.control.get_untracked(), ControlState::Locked);
        let mut sent = live::tests::test_hook(Some(("w1:p1", 0)));
        detach_control(live, "w1:p1");
        sent.extend(live::tests::test_hook(None));
        assert!(sent.iter().any(|j| j.contains("\"type\":\"watch\"")));
        assert!(sent.iter().any(|j| j.contains("\"type\":\"detach\"")));
    }

    #[test]
    fn attach_signing_and_result_helpers_work_offline() {
        let rt = Runtime::default();
        let _g = rt.enter();
        let _ = live::tests::test_hook(Some(("w1:p1", 0)));
        let live = make_live();

        let sig = block_on(sign_attach_with("d1", "c1", |msg| {
            assert_eq!(msg, b"pendant-attach:v1\nd1\nc1");
            Ok(vec![1, 2, 3])
        }));
        assert_eq!(sig, Ok(STANDARD.encode([1, 2, 3])));
        let err = block_on(sign_attach_with("d1", "c1", |_| Err(KeyError::NotFound)));
        assert_eq!(err, Err(WriteError::Key(KeyError::NotFound)));

        apply_attach_result(
            live,
            "w1:p1".into(),
            Ok(("d1".into(), "c1".into(), "s1".into())),
        );
        let ups = live::tests::test_hook(None);
        assert_eq!(ups.len(), 1);
        assert!(ups
            .first()
            .is_some_and(|j| j.contains("\"type\":\"attach\"")));

        apply_attach_result(live, "w1:p1".into(), Err(WriteError::Unpaired));
        assert!(matches!(
            live.control.get_untracked(),
            ControlState::Refused { .. }
        ));
    }
}
