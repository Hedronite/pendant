//! Pendant's `TerminalPalette` built from the brand colors in [`crate::theme`].

use nsh_base::{TerminalAnsi, TerminalPalette};
use nsh_core::prelude::*;

use crate::theme;

/// Legible ANSI 16 colors harmonized with Graphite (`#111513`), Teal
/// (`#0F5C56`), and Gold (`#C9A227`).
pub const ANSI_16: [u32; 16] = [
    theme::GRAPHITE, // 0 black
    0xD96B5E,        // 1 red
    0x5FB88C,        // 2 green
    theme::GOLD,     // 3 yellow
    0x6BA4D9,        // 4 blue
    0xB68CD9,        // 5 magenta
    0x4DB8AE,        // 6 cyan
    theme::TEXT,     // 7 white
    0x4F5E57,        // 8 bright black
    0xEC8A7E,        // 9 bright red
    0x7FD4A8,        // 10 bright green
    0xE6C35A,        // 11 bright yellow
    0x8FC0EC,        // 12 bright blue
    0xCFAEEB,        // 13 bright magenta
    0x70D4CA,        // 14 bright cyan
    0xFFFFFF,        // 15 bright white
];

/// Converts a `0xRRGGBB` literal into an [`Hsla`] color for `nsh`.
pub fn rgb_hsla(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Returns Pendant's brand [`TerminalPalette`] for `nsh_base::Terminal`.
pub fn pendant_palette() -> TerminalPalette {
    let mut palette = TerminalPalette::default();
    palette.background = Some(rgb_hsla(theme::GRAPHITE));
    palette.foreground = Some(rgb_hsla(theme::TEXT));
    palette.ansi = Some(TerminalAnsi::from(ANSI_16.map(rgb_hsla)));
    palette
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_uses_pendant_brand_colors_and_sixteen_ansi_entries() {
        let palette = pendant_palette();
        assert_eq!(palette.background, Some(Hsla::from(rgb(theme::GRAPHITE))));
        assert_eq!(palette.foreground, Some(Hsla::from(rgb(theme::TEXT))));
        assert_ne!(palette.background, palette.foreground);
        assert!(palette.ansi.is_some());
        let ansi = palette.ansi.as_ref().map(|a| a.0.as_slice());
        assert_eq!(ansi.map(<[_]>::len), Some(16));
        assert_eq!(
            ansi.and_then(|a| a.first().copied()),
            Some(Hsla::from(rgb(theme::GRAPHITE)))
        );
        assert_eq!(
            ansi.and_then(|a| a.get(3).copied()),
            Some(Hsla::from(rgb(theme::GOLD)))
        );
        assert_eq!(
            ansi.and_then(|a| a.get(7).copied()),
            Some(Hsla::from(rgb(theme::TEXT)))
        );
        assert_eq!(
            ansi.and_then(|a| a.get(15).copied()),
            Some(Hsla::from(rgb(0xFFFFFF)))
        );
    }
}
