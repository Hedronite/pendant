//! Pure terminal input encoding for Mobile Key Bar, sticky `Ctrl`,
//! smart-punctuation normalization, UTF-8-safe chunking, and resize clamping.

/// Maximum raw input bytes allowed per WS `input` frame (matches bridge cap).
pub const MAX_WS_INPUT_BYTES: usize = 4096;
/// Default scroll lines sent for `PgUp` / `PgDn`.
pub const DEFAULT_SCROLL_LINES: u32 = 10;
/// Maximum terminal columns allowed on WS `resize`.
pub const MAX_RESIZE_COLS: u16 = 500;
/// Maximum terminal rows allowed on WS `resize`.
pub const MAX_RESIZE_ROWS: u16 = 200;

/// Scroll direction matching bridge `terminal.scroll` wire strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScrollDir {
    /// Scroll upward into history.
    Up,
    /// Scroll downward toward live output.
    Down,
}

impl ScrollDir {
    /// Wire string accepted by `Up::scroll`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
        }
    }
}

/// Mobile Key Bar actions exposed above the soft keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyBarAction {
    /// Escape (`0x1b`).
    Esc,
    /// Horizontal tab (`0x09`).
    Tab,
    /// Toggle sticky one-shot `Ctrl` modifier.
    CtrlToggle,
    /// Arrow left (`\x1b[D`).
    Left,
    /// Arrow up (`\x1b[A`).
    Up,
    /// Arrow down (`\x1b[B`).
    Down,
    /// Arrow right (`\x1b[C`).
    Right,
    /// Interrupt (`^C`, `0x03`).
    CtrlC,
    /// End-of-transmission (`^D`, `0x04`).
    CtrlD,
    /// Suspend (`^Z`, `0x1a`).
    CtrlZ,
    /// Clear screen (`^L`, `0x0c`).
    CtrlL,
    /// Carriage return (`\r`).
    Enter,
    /// Scroll up one page.
    PageUp,
    /// Scroll down one page.
    PageDown,
}

/// Encoded result of pressing a Mobile Key Bar action.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeyBarOutput {
    /// Raw terminal bytes to send over WS `input`.
    Bytes(Vec<u8>),
    /// Toggle the sticky `Ctrl` state.
    ToggleCtrl,
    /// Send a WS `scroll` request.
    Scroll {
        /// Scroll direction.
        direction: ScrollDir,
        /// Number of lines to scroll.
        lines: u32,
    },
}

const KEY_BYTES: &[(KeyBarAction, &[u8])] = &[
    (KeyBarAction::Esc, b"\x1b"),
    (KeyBarAction::Tab, b"\t"),
    (KeyBarAction::Left, b"\x1b[D"),
    (KeyBarAction::Up, b"\x1b[A"),
    (KeyBarAction::Down, b"\x1b[B"),
    (KeyBarAction::Right, b"\x1b[C"),
    (KeyBarAction::Enter, b"\r"),
    (KeyBarAction::CtrlC, b"\x03"),
    (KeyBarAction::CtrlD, b"\x04"),
    (KeyBarAction::CtrlZ, b"\x1a"),
    (KeyBarAction::CtrlL, b"\x0c"),
];

fn key_bytes(action: KeyBarAction) -> Option<&'static [u8]> {
    KEY_BYTES
        .iter()
        .find(|(kind, _)| *kind == action)
        .map(|(_, bytes)| *bytes)
}

/// Encodes one [`KeyBarAction`] into terminal bytes, modifier toggle, or scroll.
pub fn encode_key_bar(action: KeyBarAction) -> KeyBarOutput {
    if let Some(bytes) = key_bytes(action) {
        return KeyBarOutput::Bytes(bytes.to_vec());
    }
    match action {
        KeyBarAction::CtrlToggle => KeyBarOutput::ToggleCtrl,
        KeyBarAction::PageUp => KeyBarOutput::Scroll {
            direction: ScrollDir::Up,
            lines: DEFAULT_SCROLL_LINES,
        },
        _ => KeyBarOutput::Scroll {
            direction: ScrollDir::Down,
            lines: DEFAULT_SCROLL_LINES,
        },
    }
}

/// One-shot sticky `Ctrl` modifier state (`API-3`: enum over raw `bool`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum StickyCtrl {
    /// Pass bytes through unchanged.
    #[default]
    Off,
    /// Convert the next eligible ASCII byte into `0x00..=0x1f`, then clear.
    Armed,
}

fn is_ctrl_target(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || matches!(byte, b'@' | b'[' | b'\\' | b']' | b'^' | b'_')
}

impl StickyCtrl {
    /// Toggles between [`Self::Off`] and [`Self::Armed`].
    pub fn toggle(&mut self) {
        *self = match *self {
            Self::Off => Self::Armed,
            Self::Armed => Self::Off,
        };
    }

    /// Clears sticky state back to [`Self::Off`].
    pub fn clear(&mut self) {
        *self = Self::Off;
    }

    /// Whether sticky `Ctrl` is currently armed.
    pub fn is_armed(self) -> bool {
        matches!(self, Self::Armed)
    }

    /// Applies sticky `Ctrl` to the first byte of `text` if armed, then clears.
    pub fn apply(&mut self, text: &str) -> Vec<u8> {
        let raw = text.as_bytes();
        if !self.is_armed() {
            return raw.to_vec();
        }
        self.clear();
        let Some((&first, rest)) = raw.split_first() else {
            return Vec::new();
        };
        if !is_ctrl_target(first) {
            return raw.to_vec();
        }
        let mut out = Vec::with_capacity(raw.len());
        out.push(first & 0x1f);
        out.extend_from_slice(rest);
        out
    }
}

const SMART_PUNCT: &[(char, &str)] = &[
    ('\u{201C}', "\""),
    ('\u{201D}', "\""),
    ('\u{2018}', "'"),
    ('\u{2019}', "'"),
    ('\u{2014}', "--"),
    ('\u{2013}', "-"),
];

/// Normalizes mobile smart quotes and dashes into ASCII shell equivalents,
/// leaving UTF-8 CJK/kana/emoji and normal ASCII untouched.
pub fn normalize_smart_punctuation(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if let Some((_, repl)) = SMART_PUNCT.iter().find(|(from, _)| *from == ch) {
            out.push_str(repl);
        } else {
            out.push(ch);
        }
    }
    out
}

fn next_utf8_split(rest: &str, max_bytes: usize) -> usize {
    if rest.len() <= max_bytes {
        return rest.len();
    }
    let mut end = max_bytes;
    while end > 0 && !rest.is_char_boundary(end) {
        end -= 1;
    }
    if end == 0 {
        rest.chars().next().map_or(max_bytes, char::len_utf8)
    } else {
        end
    }
}

/// Splits `bytes` into non-empty chunks of at most `max_bytes`, preserving
/// UTF-8 codepoint boundaries whenever `bytes` is valid UTF-8.
pub fn chunk_input_bytes(bytes: &[u8], max_bytes: usize) -> Vec<Vec<u8>> {
    if bytes.is_empty() || max_bytes == 0 {
        return Vec::new();
    }
    let Ok(mut rest) = std::str::from_utf8(bytes) else {
        return bytes.chunks(max_bytes).map(<[u8]>::to_vec).collect();
    };
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        let split = next_utf8_split(rest, max_bytes);
        let (head, tail) = rest.split_at(split);
        chunks.push(head.as_bytes().to_vec());
        rest = tail;
    }
    chunks
}

/// Normalizes smart punctuation, applies sticky `Ctrl`, and chunks for WS `input`.
pub fn encode_text_input(sticky: &mut StickyCtrl, text: &str) -> Vec<Vec<u8>> {
    let normalized = normalize_smart_punctuation(text);
    let bytes = sticky.apply(&normalized);
    chunk_input_bytes(&bytes, MAX_WS_INPUT_BYTES)
}

/// Clamps and deduplicates terminal resize events before WS transmission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResizeTracker {
    last: Option<(u16, u16)>,
}

impl ResizeTracker {
    /// Creates an empty tracker with no cached size.
    pub fn new() -> Self {
        Self { last: None }
    }

    /// Clamps `(cols, rows)` to `1..=500` x `1..=200` (`None` if either is `0`).
    pub fn clamp(cols: u16, rows: u16) -> Option<(u16, u16)> {
        if cols == 0 || rows == 0 {
            return None;
        }
        Some((cols.min(MAX_RESIZE_COLS), rows.min(MAX_RESIZE_ROWS)))
    }

    /// Returns `Some((cols, rows))` only when clamped size changed from last sent.
    pub fn next(&mut self, cols: u16, rows: u16) -> Option<(u16, u16)> {
        let clamped = Self::clamp(cols, rows)?;
        if self.last == Some(clamped) {
            return None;
        }
        self.last = Some(clamped);
        Some(clamped)
    }

    /// Clears the cached size (call on reconnect or re-attach).
    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_bar_encodes_all_actions_and_scroll_dirs() {
        let cases: &[(KeyBarAction, &[u8])] = &[
            (KeyBarAction::Esc, b"\x1b"),
            (KeyBarAction::Tab, b"\t"),
            (KeyBarAction::Left, b"\x1b[D"),
            (KeyBarAction::Up, b"\x1b[A"),
            (KeyBarAction::Down, b"\x1b[B"),
            (KeyBarAction::Right, b"\x1b[C"),
            (KeyBarAction::Enter, b"\r"),
            (KeyBarAction::CtrlC, b"\x03"),
            (KeyBarAction::CtrlD, b"\x04"),
            (KeyBarAction::CtrlZ, b"\x1a"),
            (KeyBarAction::CtrlL, b"\x0c"),
        ];
        for (action, expected) in cases {
            assert_eq!(
                encode_key_bar(*action),
                KeyBarOutput::Bytes((*expected).to_vec())
            );
        }
        assert_eq!(
            encode_key_bar(KeyBarAction::CtrlToggle),
            KeyBarOutput::ToggleCtrl
        );
        assert_eq!(
            encode_key_bar(KeyBarAction::PageUp),
            KeyBarOutput::Scroll {
                direction: ScrollDir::Up,
                lines: 10
            }
        );
        assert_eq!(
            encode_key_bar(KeyBarAction::PageDown),
            KeyBarOutput::Scroll {
                direction: ScrollDir::Down,
                lines: 10
            }
        );
        assert_eq!(ScrollDir::Up.as_str(), "up");
        assert_eq!(ScrollDir::Down.as_str(), "down");
    }

    #[test]
    fn sticky_ctrl_transforms_valid_targets_and_auto_clears() {
        let mut ctrl = StickyCtrl::default();
        assert!(!ctrl.is_armed());
        assert_eq!(ctrl.apply("c"), b"c");

        ctrl.toggle();
        assert!(ctrl.is_armed());
        assert_eq!(ctrl.apply("c"), b"\x03");
        assert!(!ctrl.is_armed());

        ctrl.toggle();
        assert_eq!(ctrl.apply("Ztail"), b"\x1atail");
        assert!(!ctrl.is_armed());

        for (ch, want) in [
            ("@", 0x00),
            ("[", 0x1b),
            ("\\", 0x1c),
            ("]", 0x1d),
            ("^", 0x1e),
            ("_", 0x1f),
        ] {
            ctrl.toggle();
            assert_eq!(ctrl.apply(ch), vec![want]);
            assert!(!ctrl.is_armed());
        }

        ctrl.toggle();
        assert_eq!(ctrl.apply("あ"), "あ".as_bytes());
        assert!(!ctrl.is_armed());

        ctrl.toggle();
        assert!(ctrl.apply("").is_empty());
        assert!(!ctrl.is_armed());

        ctrl.toggle();
        ctrl.toggle();
        assert!(!ctrl.is_armed());
    }

    #[test]
    fn ime_smart_punctuation_and_utf8_chunking() {
        assert_eq!(
            normalize_smart_punctuation(
                "echo \u{201C}hello\u{201D} \u{2014} \u{2018}world\u{2019}\u{2013}ok"
            ),
            "echo \"hello\" -- 'world'-ok"
        );
        assert_eq!(
            normalize_smart_punctuation("こんにちは世界"),
            "こんにちは世界"
        );
        assert_eq!(normalize_smart_punctuation("你好世界"), "你好世界");
        assert_eq!(normalize_smart_punctuation("🚀"), "🚀");

        assert!(chunk_input_bytes(b"", 4).is_empty());
        assert!(chunk_input_bytes(b"abc", 0).is_empty());

        let paste = "あ".repeat(1500); // 4500 UTF-8 bytes
        let chunks = chunk_input_bytes(paste.as_bytes(), MAX_WS_INPUT_BYTES);
        assert_eq!(chunks.len(), 2);
        assert!(chunks
            .iter()
            .all(|c| c.len() <= MAX_WS_INPUT_BYTES && !c.is_empty()));
        assert!(chunks.iter().all(|c| std::str::from_utf8(c).is_ok()));
        assert_eq!(chunks.concat(), paste.as_bytes());

        // Single char larger than max_bytes still makes progress without panicking.
        let single_big = chunk_input_bytes("あ".as_bytes(), 2);
        assert_eq!(single_big.len(), 1);
        assert_eq!(single_big.first().map(Vec::len), Some(3));

        // Raw non-UTF8 bytes chunk cleanly.
        let raw = chunk_input_bytes(&[0xff, 0xfe, 0xfd, 0xfc, 0xfb], 2);
        assert_eq!(raw.len(), 3);

        let mut ctrl = StickyCtrl::Off;
        let encoded = encode_text_input(&mut ctrl, "ls \u{201C}a\u{201D}");
        assert_eq!(encoded, vec![b"ls \"a\"".to_vec()]);
    }

    #[test]
    fn resize_tracker_clamps_dedups_and_resets() {
        assert_eq!(ResizeTracker::clamp(0, 24), None);
        assert_eq!(ResizeTracker::clamp(80, 0), None);
        assert_eq!(ResizeTracker::clamp(999, 999), Some((500, 200)));
        assert_eq!(ResizeTracker::clamp(80, 24), Some((80, 24)));

        let mut tracker = ResizeTracker::new();
        assert_eq!(tracker.next(0, 24), None);
        assert_eq!(tracker.next(80, 24), Some((80, 24)));
        assert_eq!(tracker.next(80, 24), None);
        assert_eq!(tracker.next(600, 300), Some((500, 200)));
        assert_eq!(tracker.next(500, 200), None);
        tracker.reset();
        assert_eq!(tracker.next(500, 200), Some((500, 200)));
    }
}
