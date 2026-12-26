//! The bridge's WebSocket envelope (`/v1/ws`, version 1), as in
//! `crates/pendant-bridge/src/session.rs`. The app sends [`Up`] messages and
//! reads [`Down`] ones. Interactive writes (`input`, `resize`, `scroll`) are
//! sent only after a signed `attach` acknowledgement.

use serde::{Deserialize, Serialize};

/// The envelope version the bridge speaks.
pub const VERSION: u32 = 1;

/// The bridge's ceiling on watched panes per socket.
pub const MAX_WATCHES: usize = 8;

/// A message from the app to the bridge.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Up {
    pub v: u32,
    pub pane: String,
    #[serde(rename = "type")]
    pub kind: UpKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    /// Device id sent on `attach`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// One-time bridge challenge sent on `attach`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenge: Option<String>,
    /// Base64 DER signature sent on `attach`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    /// Standard base64 raw input bytes sent on `input`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<String>,
    /// Scroll direction (`"up"` or `"down"`) sent on `scroll`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    /// Scroll line count sent on `scroll`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<u32>,
}

/// Client-to-bridge WebSocket control message kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpKind {
    Watch,
    Unwatch,
    Resync,
    /// Signed interactive control attach request.
    Attach,
    /// Release interactive control and grant.
    Detach,
    /// Raw base64 terminal input bytes.
    Input,
    /// Interactive terminal resize request.
    Resize,
    /// Interactive terminal scroll request.
    Scroll,
}

impl Up {
    /// Start frames for `pane`. The bridge first sends its scrollback.
    pub fn watch(pane: impl Into<String>, cols: u16, rows: u16) -> Self {
        Self {
            cols: Some(cols),
            rows: Some(rows),
            ..Self::bare(pane, UpKind::Watch)
        }
    }

    pub fn unwatch(pane: impl Into<String>) -> Self {
        Self::bare(pane, UpKind::Unwatch)
    }

    /// Ask again for the last full frame of `pane`.
    pub fn resync(pane: impl Into<String>) -> Self {
        Self::bare(pane, UpKind::Resync)
    }

    /// Signed interactive control attach envelope for `pane`.
    pub fn attach(
        pane: impl Into<String>,
        device_id: impl Into<String>,
        challenge: impl Into<String>,
        sig: impl Into<String>,
    ) -> Self {
        Self {
            device_id: Some(device_id.into()),
            challenge: Some(challenge.into()),
            sig: Some(sig.into()),
            ..Self::bare(pane, UpKind::Attach)
        }
    }

    /// Explicit interactive detach envelope for `pane`.
    pub fn detach(pane: impl Into<String>) -> Self {
        Self::bare(pane, UpKind::Detach)
    }

    /// Raw base64 input envelope (`1..=4096` decoded bytes on the bridge).
    pub fn input(pane: impl Into<String>, bytes_b64: impl Into<String>) -> Self {
        Self {
            bytes: Some(bytes_b64.into()),
            ..Self::bare(pane, UpKind::Input)
        }
    }

    /// Interactive resize envelope (`1..=500` x `1..=200` on the bridge).
    pub fn resize(pane: impl Into<String>, cols: u16, rows: u16) -> Self {
        Self {
            cols: Some(cols),
            rows: Some(rows),
            ..Self::bare(pane, UpKind::Resize)
        }
    }

    /// Interactive scroll envelope (`"up"` | `"down"`, `1..=1000` lines).
    pub fn scroll(pane: impl Into<String>, direction: impl Into<String>, lines: u32) -> Self {
        Self {
            direction: Some(direction.into()),
            lines: Some(lines),
            ..Self::bare(pane, UpKind::Scroll)
        }
    }

    fn bare(pane: impl Into<String>, kind: UpKind) -> Self {
        Self {
            v: VERSION,
            pane: pane.into(),
            kind,
            cols: None,
            rows: None,
            device_id: None,
            challenge: None,
            sig: None,
            bytes: None,
            direction: None,
            lines: None,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("an envelope always serializes")
    }
}

/// A message from the bridge.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Down {
    /// A terminal frame. `seq` rises per pane; `bytes` is base64 ANSI.
    Frame(Frame),
    /// The pane's recent text, sent once on `watch`.
    Scrollback { v: u32, pane: String, text: String },
    /// Interactive control attach succeeded for `pane`.
    Attached {
        /// Envelope version.
        v: u32,
        /// Target pane id.
        pane: String,
    },
    /// The bridge refused `op` for `pane`.
    Refused {
        /// Envelope version.
        v: u32,
        /// Target pane id.
        pane: String,
        /// Operation name that the bridge refused.
        op: String,
        /// Optional structured refusal reason (e.g. `"already_attached"`).
        #[serde(default)]
        reason: Option<String>,
    },
    /// A type this app does not know yet.
    #[serde(other)]
    Unknown,
}

/// Bridge-to-client terminal frame payload received over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Frame {
    pub v: u32,
    pub pane: String,
    pub full: bool,
    pub seq: u64,
    pub bytes: String,
    pub width: u32,
    pub height: u32,
}

impl Down {
    /// Parses one text message. `None` for a message that is not JSON or
    /// carries another envelope version.
    pub fn parse(text: &str) -> Option<Self> {
        let down: Self = serde_json::from_str(text).ok()?;
        match &down {
            Self::Frame(Frame { v, .. })
            | Self::Scrollback { v, .. }
            | Self::Attached { v, .. }
            | Self::Refused { v, .. }
                if *v != VERSION =>
            {
                None
            }
            _ => Some(down),
        }
    }
}

/// Tracks `seq` per pane, to show that frames keep coming and to spot a gap.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SeqTrack {
    last: Option<u64>,
    /// Frames seen.
    pub frames: u64,
    /// Frames whose `seq` was not above the one before.
    pub out_of_order: u64,
}

impl SeqTrack {
    pub fn observe(&mut self, seq: u64) {
        if self.last.is_some_and(|last| seq <= last) {
            self.out_of_order += 1;
        }
        self.last = Some(self.last.map_or(seq, |last| last.max(seq)));
        self.frames += 1;
    }

    pub fn last(&self) -> Option<u64> {
        self.last
    }
}

#[cfg(test)]
mod ws_control_tests {
    use super::*;

    #[test]
    fn control_up_envelopes_serialize_expected_fields() {
        let att = Up::attach("w1:p1", "dev1", "ch1", "sig1").to_json();
        assert!(att.contains(r#""type":"attach""#));
        assert!(att.contains(r#""device_id":"dev1""#));
        assert!(att.contains(r#""challenge":"ch1""#));
        assert!(att.contains(r#""sig":"sig1""#));
        assert!(!att.contains(r#""bytes""#));

        let det = Up::detach("w1:p1").to_json();
        assert!(det.contains(r#""type":"detach""#));
        assert!(!det.contains(r#""sig""#));

        let inp = Up::input("w1:p1", "YQ==").to_json();
        assert!(inp.contains(r#""type":"input""#));
        assert!(inp.contains(r#""bytes":"YQ==""#));

        let res = Up::resize("w1:p1", 100, 30).to_json();
        assert!(res.contains(r#""type":"resize""#));
        assert!(res.contains(r#""cols":100"#));
        assert!(res.contains(r#""rows":30"#));

        let scr = Up::scroll("w1:p1", "up", 10).to_json();
        assert!(scr.contains(r#""type":"scroll""#));
        assert!(scr.contains(r#""direction":"up""#));
        assert!(scr.contains(r#""lines":10"#));
    }

    #[test]
    fn control_down_envelopes_parse_and_validate_version() {
        let ok_att = Down::parse(r#"{"v":1,"pane":"w1:p1","type":"attached"}"#);
        assert_eq!(
            ok_att,
            Some(Down::Attached {
                v: 1,
                pane: "w1:p1".into()
            })
        );
        assert_eq!(
            Down::parse(r#"{"v":2,"pane":"w1:p1","type":"attached"}"#),
            None
        );

        let ref_reason = Down::parse(
            r#"{"v":1,"pane":"w1:p1","type":"refused","op":"input","reason":"already_attached"}"#,
        );
        assert_eq!(
            ref_reason,
            Some(Down::Refused {
                v: 1,
                pane: "w1:p1".into(),
                op: "input".into(),
                reason: Some("already_attached".into()),
            })
        );

        let ref_plain = Down::parse(r#"{"v":1,"pane":"w1:p1","type":"refused","op":"attach"}"#);
        assert_eq!(
            ref_plain,
            Some(Down::Refused {
                v: 1,
                pane: "w1:p1".into(),
                op: "attach".into(),
                reason: None,
            })
        );
    }
}
