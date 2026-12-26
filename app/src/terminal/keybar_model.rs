//! Pure state formatters, Mobile Key Bar specs, and echo smoke helpers (Pack 6).

use crate::net::control::ControlState;
use crate::terminal::feed::MetricsSummary;
use crate::terminal::input::{encode_text_input, KeyBarAction, ResizeTracker, StickyCtrl};
use crate::theme;

/// Pass/fail result for one offline echo smoke assertion (`API-3`: enum over `bool`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ProbeResult {
    /// Assertion matched expected rendered output.
    Pass,
    /// Assertion did not match expected rendered output.
    Fail,
}

impl ProbeResult {
    /// Wire string used in structured `term-echo:` log output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "true",
            Self::Fail => "false",
        }
    }
}

/// Visual grouping for one button on the Mobile Key Bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyBarKind {
    /// Emits terminal bytes and clears the hidden input buffer.
    Write,
    /// Toggles a sticky modifier state.
    Modifier,
    /// Emits a bounded scroll request.
    Scroll,
}

/// Metadata describing one Mobile Key Bar button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct KeyBarSpec {
    /// Short human-readable button label.
    pub label: &'static str,
    /// Deterministic test identifier.
    pub test_id: &'static str,
    /// Encoded action triggered on press.
    pub action: KeyBarAction,
    /// Button visual grouping.
    pub kind: KeyBarKind,
}

const KEY_BAR_SPECS: &[KeyBarSpec] = &[
    KeyBarSpec {
        label: "Esc",
        test_id: "keybar-esc",
        action: KeyBarAction::Esc,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "Tab",
        test_id: "keybar-tab",
        action: KeyBarAction::Tab,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "Ctrl",
        test_id: "keybar-ctrl",
        action: KeyBarAction::CtrlToggle,
        kind: KeyBarKind::Modifier,
    },
    KeyBarSpec {
        label: "←",
        test_id: "keybar-left",
        action: KeyBarAction::Left,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "↑",
        test_id: "keybar-up",
        action: KeyBarAction::Up,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "↓",
        test_id: "keybar-down",
        action: KeyBarAction::Down,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "→",
        test_id: "keybar-right",
        action: KeyBarAction::Right,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "^C",
        test_id: "keybar-ctrl-c",
        action: KeyBarAction::CtrlC,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "^D",
        test_id: "keybar-ctrl-d",
        action: KeyBarAction::CtrlD,
        kind: KeyBarKind::Write,
    },
    KeyBarSpec {
        label: "PgUp",
        test_id: "keybar-pgup",
        action: KeyBarAction::PageUp,
        kind: KeyBarKind::Scroll,
    },
    KeyBarSpec {
        label: "PgDn",
        test_id: "keybar-pgdn",
        action: KeyBarAction::PageDown,
        kind: KeyBarKind::Scroll,
    },
];

/// Returns the ordered Mobile Key Bar specification slice.
pub fn key_bar_specs() -> &'static [KeyBarSpec] {
    KEY_BAR_SPECS
}

/// Returns `(background, foreground)` theme hex colors for a key-bar button.
pub fn key_bar_colors(kind: KeyBarKind, sticky: StickyCtrl) -> (u32, u32) {
    if kind == KeyBarKind::Modifier && sticky.is_armed() {
        (theme::GOLD, theme::GRAPHITE)
    } else {
        (theme::LINE, theme::TEXT)
    }
}

/// Returns whether exiting the terminal view should send `detach`.
pub fn is_control_active(state: &ControlState) -> bool {
    matches!(state, ControlState::Attaching | ControlState::Attached)
}

/// Saturating conversion from `nsh` resize `u32` dimensions to wire `u16`.
pub fn u32_to_u16_sat(value: u32) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

/// Encodes terminal text input only while control is [`ControlState::Attached`].
pub fn encode_if_attached(
    state: &ControlState,
    sticky: &mut StickyCtrl,
    text: &str,
) -> Vec<Vec<u8>> {
    if !matches!(state, ControlState::Attached) {
        return Vec::new();
    }
    encode_text_input(sticky, text)
}

/// Clamps and deduplicates resize only while control is [`ControlState::Attached`].
pub fn next_resize_if_attached(
    state: &ControlState,
    tracker: &mut ResizeTracker,
    cols: u32,
    rows: u32,
) -> Option<(u16, u16)> {
    if !matches!(state, ControlState::Attached) {
        return None;
    }
    tracker.next(u32_to_u16_sat(cols), u32_to_u16_sat(rows))
}

/// Short header label reflecting the current interactive control state.
pub fn control_status_label(state: &ControlState) -> String {
    match state {
        ControlState::Locked => "Read-only".to_owned(),
        ControlState::Attaching => "Unlocking…".to_owned(),
        ControlState::Attached => "Interactive".to_owned(),
        ControlState::Refused { reason } => format!("Read-only · {reason}"),
    }
}

/// Human-readable refusal banner copy when interactive control is refused.
pub fn format_control_banner(state: &ControlState) -> Option<String> {
    let ControlState::Refused { reason } = state else {
        return None;
    };
    let msg = match reason.as_str() {
        "already_attached" => {
            "Pane already controlled by another client (takeover off). Staying read-only."
                .to_owned()
        }
        "grant_inactive" => "Input grant expired. Tap Unlock Input to re-authorize.".to_owned(),
        "unattached" => "Control session detached. Tap Unlock Input to reconnect.".to_owned(),
        other => format!("Interactive control refused ({other}). Staying read-only."),
    };
    Some(msg)
}

/// Deterministic `n = 20` echo payloads covering ASCII, smart punctuation, and IME.
pub fn echo_vectors() -> Vec<&'static str> {
    vec![
        "echo 01",
        "echo 02",
        "echo 03",
        "echo 04",
        "echo 05",
        "echo 06",
        "echo 07",
        "echo 08",
        "echo 09",
        "echo 10",
        "echo 11",
        "echo 12",
        "echo 13",
        "echo 14",
        "echo 15",
        "echo 16",
        "echo 17",
        "echo \u{201C}smart\u{201D} \u{2014} \u{2018}q\u{2019}\u{2013}ok",
        "こんにちは世界",
        "你好 🚀",
    ]
}

/// Checks rendered terminal output against smart-quote and IME expectations.
pub fn evaluate_echo_output(summary: &MetricsSummary, rendered: &str) -> String {
    let smart_ok = if rendered.contains("\"smart\" -- 'q'-ok") {
        ProbeResult::Pass
    } else {
        ProbeResult::Fail
    };
    let ime_ok = if rendered.contains("こんにちは世界") && rendered.contains("你好 🚀") {
        ProbeResult::Pass
    } else {
        ProbeResult::Fail
    };
    format_echo_line(summary, smart_ok, ime_ok)
}

/// Formats the structured `term-echo:` log and footer line for G4a proof.
pub fn format_echo_line(
    summary: &MetricsSummary,
    smart_quotes: ProbeResult,
    ime: ProbeResult,
) -> String {
    format!(
        "term-echo: n={} p50_us={} p95_us={} smart_quotes_ok={} ime_ok={}",
        summary.n,
        summary.p50_us,
        summary.p95_us,
        smart_quotes.as_str(),
        ime.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_bar_specs_and_colors() {
        let labels: Vec<&str> = key_bar_specs().iter().map(|s| s.label).collect();
        assert_eq!(
            labels,
            ["Esc", "Tab", "Ctrl", "←", "↑", "↓", "→", "^C", "^D", "PgUp", "PgDn"]
        );
        assert_eq!(
            key_bar_colors(KeyBarKind::Write, StickyCtrl::Off),
            (theme::LINE, theme::TEXT)
        );
        let mut ctrl = StickyCtrl::Off;
        ctrl.toggle();
        assert_eq!(
            key_bar_colors(KeyBarKind::Modifier, ctrl),
            (theme::GOLD, theme::GRAPHITE)
        );
        assert_eq!(
            key_bar_colors(KeyBarKind::Write, ctrl),
            (theme::LINE, theme::TEXT)
        );
    }

    #[test]
    fn status_labels_banners_and_active_checks() {
        assert!(!is_control_active(&ControlState::Locked));
        assert!(is_control_active(&ControlState::Attaching));
        assert!(is_control_active(&ControlState::Attached));
        assert_eq!(control_status_label(&ControlState::Locked), "Read-only");
        assert_eq!(control_status_label(&ControlState::Attaching), "Unlocking…");
        assert_eq!(control_status_label(&ControlState::Attached), "Interactive");
        assert_eq!(format_control_banner(&ControlState::Locked), None);
        assert_eq!(format_control_banner(&ControlState::Attached), None);
        let check = |r: &str| format_control_banner(&ControlState::Refused { reason: r.into() });
        assert_eq!(
            control_status_label(&ControlState::Refused {
                reason: "already_attached".into()
            }),
            "Read-only · already_attached"
        );
        assert!(check("already_attached").is_some_and(|m| m.contains("takeover off")));
        assert!(check("grant_inactive").is_some_and(|m| m.contains("expired")));
        assert!(check("unattached").is_some_and(|m| m.contains("detached")));
        assert!(check("rate_limit").is_some_and(|m| m.contains("rate_limit")));
    }

    #[test]
    fn control_gated_input_resize_and_echo_helpers() {
        let mut sticky = StickyCtrl::Off;
        assert!(encode_if_attached(&ControlState::Locked, &mut sticky, "ls").is_empty());
        assert_eq!(
            encode_if_attached(&ControlState::Attached, &mut sticky, "ls"),
            vec![b"ls".to_vec()]
        );
        let mut tr = ResizeTracker::new();
        assert_eq!(
            next_resize_if_attached(&ControlState::Locked, &mut tr, 80, 24),
            None
        );
        assert_eq!(
            next_resize_if_attached(&ControlState::Attached, &mut tr, 80, 24),
            Some((80, 24))
        );
        assert_eq!(
            next_resize_if_attached(&ControlState::Attached, &mut tr, 80, 24),
            None
        );
        assert_eq!(u32_to_u16_sat(u32::MAX), u16::MAX);
        assert_eq!(echo_vectors().len(), 20);
        let s = MetricsSummary {
            n: 20,
            total_bytes: 120,
            p50_us: 12,
            p95_us: 48,
            throughput_mb_s: 1.0,
        };
        assert_eq!(
            format_echo_line(&s, ProbeResult::Pass, ProbeResult::Fail),
            "term-echo: n=20 p50_us=12 p95_us=48 smart_quotes_ok=true ime_ok=false"
        );
    }

    #[test]
    fn evaluate_echo_output_checks_smart_quotes_and_ime() {
        let s = MetricsSummary {
            n: 20,
            total_bytes: 120,
            p50_us: 12,
            p95_us: 48,
            throughput_mb_s: 1.0,
        };
        let ok_text = "echo \"smart\" -- 'q'-ok\nこんにちは世界\n你好 🚀";
        assert_eq!(
            evaluate_echo_output(&s, ok_text),
            "term-echo: n=20 p50_us=12 p95_us=48 smart_quotes_ok=true ime_ok=true"
        );
        assert_eq!(
            evaluate_echo_output(&s, "こんにちは世界"),
            "term-echo: n=20 p50_us=12 p95_us=48 smart_quotes_ok=false ime_ok=false"
        );
        assert_eq!(
            evaluate_echo_output(&s, "你好 🚀"),
            "term-echo: n=20 p50_us=12 p95_us=48 smart_quotes_ok=false ime_ok=false"
        );
    }
}
