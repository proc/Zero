//! Colour theme, presets and palette resolution.

use crate::term::Color;

pub type Rgb = [u8; 3];

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub bg: Rgb,
    pub fg: Rgb,
    pub cursor: Rgb,
    /// Colour of the character under a block cursor (default: background).
    pub cursor_text: Option<Rgb>,
    pub selection: Rgb,
    pub selection_text: Option<Rgb>,
    /// Colour for bold text that has the default foreground.
    pub bold: Option<Rgb>,
    /// Bold text in ANSI colours 0-7 uses the bright variant.
    pub brighten_bold: bool,
    /// 0..1: text is lightened or darkened until it differs from its
    /// background by at least this much perceived brightness.
    pub minimum_contrast: f32,
    pub ansi: [Rgb; 16],
}

const fn hex(v: u32) -> Rgb {
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

fn preset(bg: u32, fg: u32, cursor: u32, selection: u32, ansi: [u32; 16]) -> Theme {
    Theme {
        bg: hex(bg),
        fg: hex(fg),
        cursor: hex(cursor),
        cursor_text: None,
        selection: hex(selection),
        selection_text: None,
        bold: None,
        brighten_bold: false,
        minimum_contrast: 0.0,
        ansi: ansi.map(hex),
    }
}

/// Built-in colour presets, by name. The first is the default.
pub fn presets() -> Vec<(&'static str, Theme)> {
    vec![
        (
            "Zero Dark",
            preset(0x16181d, 0xd4d7dd, 0xe8e8e8, 0x2f4a7a, [
                0x2b2f37, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xc8ccd4,
                0x5c6370, 0xf0868e, 0xb1d98f, 0xf0d090, 0x82c4ff, 0xd894ea, 0x70d0dc, 0xffffff,
            ]),
        ),
        (
            "Tokyo Night",
            preset(0x1a1b26, 0xc0caf5, 0xc0caf5, 0x283457, [
                0x15161e, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xa9b1d6,
                0x414868, 0xf7768e, 0x9ece6a, 0xe0af68, 0x7aa2f7, 0xbb9af7, 0x7dcfff, 0xc0caf5,
            ]),
        ),
        (
            "Dracula",
            preset(0x282a36, 0xf8f8f2, 0xf8f8f2, 0x44475a, [
                0x21222c, 0xff5555, 0x50fa7b, 0xf1fa8c, 0xbd93f9, 0xff79c6, 0x8be9fd, 0xf8f8f2,
                0x6272a4, 0xff6e6e, 0x69ff94, 0xffffa5, 0xd6acff, 0xff92df, 0xa4ffff, 0xffffff,
            ]),
        ),
        (
            "Catppuccin Mocha",
            preset(0x1e1e2e, 0xcdd6f4, 0xf5e0dc, 0x585b70, [
                0x45475a, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xbac2de,
                0x585b70, 0xf38ba8, 0xa6e3a1, 0xf9e2af, 0x89b4fa, 0xf5c2e7, 0x94e2d5, 0xa6adc8,
            ]),
        ),
        (
            "Gruvbox Dark",
            preset(0x282828, 0xebdbb2, 0xebdbb2, 0x504945, [
                0x282828, 0xcc241d, 0x98971a, 0xd79921, 0x458588, 0xb16286, 0x689d6a, 0xa89984,
                0x928374, 0xfb4934, 0xb8bb26, 0xfabd2f, 0x83a598, 0xd3869b, 0x8ec07c, 0xebdbb2,
            ]),
        ),
        (
            "Nord",
            preset(0x2e3440, 0xd8dee9, 0xd8dee9, 0x434c5e, [
                0x3b4252, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x88c0d0, 0xe5e9f0,
                0x4c566a, 0xbf616a, 0xa3be8c, 0xebcb8b, 0x81a1c1, 0xb48ead, 0x8fbcbb, 0xeceff4,
            ]),
        ),
        (
            "One Dark",
            preset(0x282c34, 0xabb2bf, 0x528bff, 0x3e4451, [
                0x282c34, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xabb2bf,
                0x5c6370, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xffffff,
            ]),
        ),
        (
            "Solarized Dark",
            preset(0x002b36, 0x839496, 0x93a1a1, 0x073642, [
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
            ]),
        ),
        (
            "Solarized Light",
            preset(0xfdf6e3, 0x657b83, 0x586e75, 0xeee8d5, [
                0x073642, 0xdc322f, 0x859900, 0xb58900, 0x268bd2, 0xd33682, 0x2aa198, 0xeee8d5,
                0x002b36, 0xcb4b16, 0x586e75, 0x657b83, 0x839496, 0x6c71c4, 0x93a1a1, 0xfdf6e3,
            ]),
        ),
    ]
}

impl Default for Theme {
    fn default() -> Theme {
        presets().remove(0).1
    }
}

fn brightness(c: Rgb) -> f32 {
    (0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32) / 255.0
}

impl Theme {
    // UI chrome is derived from the terminal colours so any theme fits.
    pub fn tab_bar(&self) -> Rgb {
        mix(self.bg, [0, 0, 0], 0.35)
    }
    pub fn tab_inactive_fg(&self) -> Rgb {
        mix(self.fg, self.bg, 0.45)
    }
    pub fn divider(&self) -> Rgb {
        mix(self.bg, self.fg, 0.18)
    }
    pub fn accent(&self) -> Rgb {
        self.ansi[4]
    }

    /// Resolve an xterm 256-colour index.
    pub fn indexed(&self, i: u8) -> Rgb {
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
                [level(i / 36), level((i / 6) % 6), level(i % 6)]
            }
            _ => {
                let v = 8 + 10 * (i - 232);
                [v, v, v]
            }
        }
    }

    /// Resolve a cell colour; `None` means "the default for this slot".
    pub fn resolve(&self, c: Color) -> Option<Rgb> {
        match c {
            Color::Default => None,
            Color::Indexed(i) => Some(self.indexed(i)),
            Color::Rgb(r, g, b) => Some([r, g, b]),
        }
    }

    /// Apply the minimum-contrast setting to a foreground colour.
    pub fn with_contrast(&self, fg: Rgb, bg: Rgb) -> Rgb {
        let min = self.minimum_contrast.clamp(0.0, 1.0);
        let (f, b) = (brightness(fg), brightness(bg));
        if min <= 0.0 || (f - b).abs() >= min {
            return fg;
        }
        // Move away from the background, in whichever direction has room,
        // preferring the side the text is already on.
        let brighter = if f >= b { b + min <= 1.0 } else { b - min < 0.0 };
        if brighter {
            let target = (b + min).min(1.0);
            mix(fg, [255, 255, 255], ((target - f) / (1.0 - f).max(1e-3)).clamp(0.0, 1.0))
        } else {
            let target = (b - min).max(0.0);
            mix(fg, [0, 0, 0], ((f - target) / f.max(1e-3)).clamp(0.0, 1.0))
        }
    }
}

pub fn rgba(c: Rgb, a: f32) -> [f32; 4] {
    [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, a]
}

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
}

/// Parse `#rrggbb` or `rrggbb`.
pub fn parse_hex(s: &str) -> Option<Rgb> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 || !s.is_ascii() {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&s[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

pub fn to_hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_contrast_separates_similar_colours() {
        let mut theme = Theme::default();
        let (fg, bg) = ([0x40, 0x40, 0x40], [0x30, 0x30, 0x30]);
        assert_eq!(theme.with_contrast(fg, bg), fg);
        theme.minimum_contrast = 0.4;
        let adjusted = theme.with_contrast(fg, bg);
        assert!(brightness(adjusted) - brightness(bg) >= 0.39);
        // Already-contrasting colours are untouched.
        assert_eq!(theme.with_contrast([255, 255, 255], bg), [255, 255, 255]);
        // Dark text on a light background gets darker, not lighter.
        let dark = theme.with_contrast([0xb0, 0xb0, 0xb0], [0xf0, 0xf0, 0xf0]);
        assert!(brightness(dark) < brightness([0xb0, 0xb0, 0xb0]));
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(parse_hex("#1b2031"), Some([0x1b, 0x20, 0x31]));
        assert_eq!(to_hex([0x1b, 0x20, 0x31]), "#1b2031");
        assert_eq!(parse_hex("xyz"), None);
    }
}
