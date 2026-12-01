//! Translate key presses into the byte sequences a terminal application expects.

use winit::keyboard::{Key, ModifiersState, NamedKey};

/// `key` is the logical key, `base` the same key with modifiers ignored.
pub fn encode_key(
    key: &Key,
    base: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    app_cursor: bool,
) -> Option<Vec<u8>> {
    let (shift, alt, ctrl) = (mods.shift_key(), mods.alt_key(), mods.control_key());
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;

    let arrow = |c: char| -> String {
        if alt && !ctrl && !shift && c == 'C' {
            "\x1bf".into() // word forward
        } else if alt && !ctrl && !shift && c == 'D' {
            "\x1bb".into() // word back
        } else if m == 1 {
            format!("\x1b{}{c}", if app_cursor { 'O' } else { '[' })
        } else {
            format!("\x1b[1;{m}{c}")
        }
    };
    let tilde = |n: u8| -> String {
        if m == 1 {
            format!("\x1b[{n}~")
        } else {
            format!("\x1b[{n};{m}~")
        }
    };
    let ss3 = |c: char| -> String {
        if m == 1 {
            format!("\x1bO{c}")
        } else {
            format!("\x1b[1;{m}{c}")
        }
    };

    if let Key::Named(named) = key {
        let s: Option<String> = match named {
            NamedKey::Enter => Some(if alt { "\x1b\r" } else { "\r" }.into()),
            NamedKey::Backspace => {
                Some(if alt { "\x1b\x7f" } else if ctrl { "\x08" } else { "\x7f" }.into())
            }
            NamedKey::Tab => Some(if shift { "\x1b[Z" } else { "\t" }.into()),
            NamedKey::Escape => Some("\x1b".into()),
            NamedKey::Space => Some(if ctrl { "\0" } else if alt { "\x1b " } else { " " }.into()),
            NamedKey::ArrowUp => Some(arrow('A')),
            NamedKey::ArrowDown => Some(arrow('B')),
            NamedKey::ArrowRight => Some(arrow('C')),
            NamedKey::ArrowLeft => Some(arrow('D')),
            NamedKey::Home => Some(arrow('H')),
            NamedKey::End => Some(arrow('F')),
            NamedKey::Insert => Some(tilde(2)),
            NamedKey::Delete => Some(tilde(3)),
            NamedKey::PageUp => Some(tilde(5)),
            NamedKey::PageDown => Some(tilde(6)),
            NamedKey::F1 => Some(ss3('P')),
            NamedKey::F2 => Some(ss3('Q')),
            NamedKey::F3 => Some(ss3('R')),
            NamedKey::F4 => Some(ss3('S')),
            NamedKey::F5 => Some(tilde(15)),
            NamedKey::F6 => Some(tilde(17)),
            NamedKey::F7 => Some(tilde(18)),
            NamedKey::F8 => Some(tilde(19)),
            NamedKey::F9 => Some(tilde(20)),
            NamedKey::F10 => Some(tilde(21)),
            NamedKey::F11 => Some(tilde(23)),
            NamedKey::F12 => Some(tilde(24)),
            _ => None,
        };
        if s.is_some() {
            return s.map(String::into_bytes);
        }
    }

    if ctrl {
        if let Key::Character(s) = base {
            let c = s.chars().next()?;
            let code = match c.to_ascii_lowercase() {
                c @ 'a'..='z' => Some(c as u8 & 0x1f),
                '@' | '2' | ' ' => Some(0),
                '[' | '3' => Some(0x1b),
                '\\' | '4' => Some(0x1c),
                ']' | '5' => Some(0x1d),
                '^' | '6' => Some(0x1e),
                '_' | '-' | '7' | '/' => Some(0x1f),
                '?' | '8' => Some(0x7f),
                _ => None,
            };
            if let Some(code) = code {
                let mut out = Vec::new();
                if alt {
                    out.push(0x1b);
                }
                out.push(code);
                return Some(out);
            }
        }
    }

    let text = text.filter(|t| !t.is_empty())?;
    let mut out = Vec::new();
    if alt {
        out.push(0x1b);
    }
    out.extend_from_slice(text.as_bytes());
    Some(out)
}

/// Encode a mouse event for the application. `button` uses xterm codes
/// (0 left, 1 middle, 2 right, 64/65 wheel; add 32 for motion).
pub fn encode_mouse(
    button: u8,
    pressed: bool,
    col: usize,
    row: usize,
    mods: ModifiersState,
    sgr: bool,
) -> Vec<u8> {
    let mut b = button;
    if mods.shift_key() {
        b += 4;
    }
    if mods.alt_key() {
        b += 8;
    }
    if mods.control_key() {
        b += 16;
    }
    if sgr {
        format!("\x1b[<{};{};{}{}", b, col + 1, row + 1, if pressed { 'M' } else { 'm' })
            .into_bytes()
    } else {
        let b = if pressed { b } else { (b & !3) | 3 };
        let enc = |v: usize| (v + 33).min(255) as u8;
        vec![0x1b, b'[', b'M', 32 + b, enc(col), enc(row)]
    }
}
