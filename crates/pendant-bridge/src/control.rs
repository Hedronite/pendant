//! Pure terminal control validation, bounds enforcement, and WS envelopes (Pack 6 G1).

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use pendant_herdr::ScrollDirection;
use serde_json::json;

use crate::session::{ENVELOPE_VERSION, MAX_PANE_ID};

/// Maximum decoded raw bytes allowed in a single `input` message.
pub(crate) const MAX_INPUT_BYTES: usize = 4096;
/// Maximum terminal columns accepted by `resize`.
pub(crate) const MAX_COLS: u16 = 500;
/// Maximum terminal rows accepted by `resize`.
pub(crate) const MAX_ROWS: u16 = 200;
/// Maximum scrollback lines accepted by `scroll`.
pub(crate) const MAX_SCROLL_LINES: u32 = 1000;

/// Validated interactive terminal command ready for `ControlWriter`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum ControlCmd {
    /// Raw base64-encoded input bytes (`1..=4096` decoded bytes).
    Input { bytes_b64: String },
    /// Resize request (`1..=500` cols, `1..=200` rows).
    Resize { cols: u16, rows: u16 },
    /// Scroll request (`up` or `down`, `1..=1000` lines).
    Scroll {
        direction: ScrollDirection,
        lines: u32,
    },
}

/// Structured rejection reason returned on `"type":"refused"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub(crate) enum ControlReject {
    /// Socket has not completed signed `attach`.
    Unattached,
    /// Grant is missing, released, expired, or device was revoked.
    GrantInactive,
    /// Pane id is empty, too long, or starts with `-`.
    BadPane,
    /// Command payload violated bounds or encoding rules.
    InvalidPayload,
    /// Another controller already holds the pane (`TAKEOVER = false`).
    AlreadyAttached,
    /// Spawning or writing to `herdr terminal session control` failed.
    Unavailable,
}

impl ControlReject {
    /// Wire reason string emitted inside `refused` envelopes.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::Unattached => "unattached",
            Self::GrantInactive => "grant_inactive",
            Self::BadPane => "bad_pane",
            other => other.payload_reason(),
        }
    }

    fn payload_reason(self) -> &'static str {
        match self {
            Self::InvalidPayload => "invalid_payload",
            Self::AlreadyAttached => "already_attached",
            _ => "unavailable",
        }
    }
}

/// Borrowed fields extracted from an incoming `Up` envelope.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ControlFields<'a> {
    pub(crate) op: &'a str,
    pub(crate) bytes: Option<&'a str>,
    pub(crate) cols: Option<u16>,
    pub(crate) rows: Option<u16>,
    pub(crate) direction: Option<&'a str>,
    pub(crate) lines: Option<u32>,
}

/// Validates a target pane id for interactive control operations.
pub(crate) fn validate_pane_id(pane: &str) -> Result<(), ControlReject> {
    if pane.is_empty() || pane.len() > MAX_PANE_ID || pane.starts_with('-') {
        return Err(ControlReject::BadPane);
    }
    Ok(())
}

/// Validates standard base64 input decoding to `1..=MAX_INPUT_BYTES` raw bytes.
pub(crate) fn validate_input_b64(raw: Option<&str>) -> Result<String, ControlReject> {
    let text = raw.ok_or(ControlReject::InvalidPayload)?;
    let decoded = STANDARD
        .decode(text)
        .map_err(|_e| ControlReject::InvalidPayload)?;
    if decoded.is_empty() || decoded.len() > MAX_INPUT_BYTES {
        return Err(ControlReject::InvalidPayload);
    }
    Ok(text.to_owned())
}

/// Validates terminal resize bounds (`1..=MAX_COLS` x `1..=MAX_ROWS`).
pub(crate) fn validate_resize(
    cols: Option<u16>,
    rows: Option<u16>,
) -> Result<(u16, u16), ControlReject> {
    let (Some(cols), Some(rows)) = (cols, rows) else {
        return Err(ControlReject::InvalidPayload);
    };
    if !(1..=MAX_COLS).contains(&cols) || !(1..=MAX_ROWS).contains(&rows) {
        return Err(ControlReject::InvalidPayload);
    }
    Ok((cols, rows))
}

/// Validates scroll direction (`"up"` | `"down"`) and line count (`1..=MAX_SCROLL_LINES`).
pub(crate) fn validate_scroll(
    direction: Option<&str>,
    lines: Option<u32>,
) -> Result<(ScrollDirection, u32), ControlReject> {
    let dir = match direction {
        Some("up") => ScrollDirection::Up,
        Some("down") => ScrollDirection::Down,
        _ => return Err(ControlReject::InvalidPayload),
    };
    let Some(lines) = lines else {
        return Err(ControlReject::InvalidPayload);
    };
    if !(1..=MAX_SCROLL_LINES).contains(&lines) {
        return Err(ControlReject::InvalidPayload);
    }
    Ok((dir, lines))
}

/// Parses and validates an incoming `input`, `resize`, or `scroll` envelope.
pub(crate) fn parse_control_cmd(fields: &ControlFields<'_>) -> Result<ControlCmd, ControlReject> {
    match fields.op {
        "input" => Ok(ControlCmd::Input {
            bytes_b64: validate_input_b64(fields.bytes)?,
        }),
        "resize" => {
            let (cols, rows) = validate_resize(fields.cols, fields.rows)?;
            Ok(ControlCmd::Resize { cols, rows })
        }
        "scroll" => {
            let (direction, lines) = validate_scroll(fields.direction, fields.lines)?;
            Ok(ControlCmd::Scroll { direction, lines })
        }
        _ => Err(ControlReject::InvalidPayload),
    }
}

/// Serializes an `"attached"` WS acknowledgement envelope.
pub(crate) fn attached_json(pane: &str) -> String {
    json!({
        "v": ENVELOPE_VERSION,
        "pane": pane,
        "type": "attached",
    })
    .to_string()
}

/// Serializes a `"refused"` WS envelope with an optional structured reason.
pub(crate) fn refused_json(pane: &str, op: &str, reason: Option<&str>) -> String {
    match reason {
        Some(reason) => json!({
            "v": ENVELOPE_VERSION,
            "pane": pane,
            "type": "refused",
            "op": op,
            "reason": reason,
        })
        .to_string(),
        None => json!({
            "v": ENVELOPE_VERSION,
            "pane": pane,
            "type": "refused",
            "op": op,
        })
        .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_pane_and_reject_reasons() {
        assert!(validate_pane_id("w1:p1").is_ok());
        assert_eq!(validate_pane_id(""), Err(ControlReject::BadPane));
        assert_eq!(validate_pane_id("-flag"), Err(ControlReject::BadPane));
        assert_eq!(
            validate_pane_id(&"a".repeat(MAX_PANE_ID + 1)),
            Err(ControlReject::BadPane)
        );
        assert!(validate_pane_id(&"a".repeat(MAX_PANE_ID)).is_ok());

        assert_eq!(ControlReject::Unattached.reason(), "unattached");
        assert_eq!(ControlReject::GrantInactive.reason(), "grant_inactive");
        assert_eq!(ControlReject::BadPane.reason(), "bad_pane");
        assert_eq!(ControlReject::InvalidPayload.reason(), "invalid_payload");
        assert_eq!(ControlReject::AlreadyAttached.reason(), "already_attached");
        assert_eq!(ControlReject::Unavailable.reason(), "unavailable");
    }

    #[test]
    fn validate_input_enforces_base64_and_byte_bounds() {
        let one = STANDARD.encode(b"x");
        assert_eq!(validate_input_b64(Some(&one)), Ok(one));
        let max = STANDARD.encode(vec![b'a'; MAX_INPUT_BYTES]);
        assert!(validate_input_b64(Some(&max)).is_ok());
        let over = STANDARD.encode(vec![b'a'; MAX_INPUT_BYTES + 1]);
        assert_eq!(
            validate_input_b64(Some(&over)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_input_b64(Some("")),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_input_b64(Some("not-valid-base64!!!")),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(validate_input_b64(None), Err(ControlReject::InvalidPayload));
    }

    #[test]
    fn validate_resize_and_scroll_bounds() {
        assert_eq!(validate_resize(Some(1), Some(1)), Ok((1, 1)));
        assert_eq!(validate_resize(Some(500), Some(200)), Ok((500, 200)));
        assert_eq!(
            validate_resize(Some(0), Some(24)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_resize(Some(501), Some(24)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_resize(Some(80), Some(0)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_resize(Some(80), Some(201)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_resize(None, Some(24)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_resize(Some(80), None),
            Err(ControlReject::InvalidPayload)
        );
    }

    #[test]
    fn validate_scroll_bounds() {
        assert_eq!(
            validate_scroll(Some("up"), Some(1)),
            Ok((ScrollDirection::Up, 1))
        );
        assert_eq!(
            validate_scroll(Some("down"), Some(1000)),
            Ok((ScrollDirection::Down, 1000))
        );
        assert_eq!(
            validate_scroll(Some("left"), Some(5)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_scroll(Some("up"), Some(0)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_scroll(Some("up"), Some(1001)),
            Err(ControlReject::InvalidPayload)
        );
        assert_eq!(
            validate_scroll(Some("up"), None),
            Err(ControlReject::InvalidPayload)
        );
    }

    #[test]
    fn parse_control_cmd_and_envelopes() {
        let input = parse_control_cmd(&ControlFields {
            op: "input",
            bytes: Some("YQ=="),
            cols: None,
            rows: None,
            direction: None,
            lines: None,
        });
        assert_eq!(
            input,
            Ok(ControlCmd::Input {
                bytes_b64: "YQ==".into()
            })
        );
        let resize = parse_control_cmd(&ControlFields {
            op: "resize",
            bytes: None,
            cols: Some(80),
            rows: Some(24),
            direction: None,
            lines: None,
        });
        assert_eq!(resize, Ok(ControlCmd::Resize { cols: 80, rows: 24 }));
        let scroll = parse_control_cmd(&ControlFields {
            op: "scroll",
            bytes: None,
            cols: None,
            rows: None,
            direction: Some("up"),
            lines: Some(3),
        });
        assert_eq!(
            scroll,
            Ok(ControlCmd::Scroll {
                direction: ScrollDirection::Up,
                lines: 3,
            })
        );
    }

    #[test]
    fn parse_unknown_op_and_envelopes() {
        let unknown = parse_control_cmd(&ControlFields {
            op: "bogus",
            bytes: None,
            cols: None,
            rows: None,
            direction: None,
            lines: None,
        });
        assert_eq!(unknown, Err(ControlReject::InvalidPayload));

        assert!(attached_json("w1:p1").contains(r#""type":"attached""#));
        assert!(
            refused_json("w1:p1", "input", Some("unattached")).contains(r#""reason":"unattached""#)
        );
        assert!(!refused_json("w1:p1", "attach", None).contains("reason"));
    }
}
