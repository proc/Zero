//! Rebindable keyboard shortcuts.
//!
//! A shortcut is written like `cmd+shift+d`; an action may list several,
//! separated by spaces. Modifiers: `cmd`, `ctrl`, `alt` (or `opt`), `shift`.
//! Keys: a character, or `enter tab space esc backspace delete left right up
//! down home end pageup pagedown plus f1`..`f12`.

use std::collections::HashMap;

use winit::keyboard::{Key, ModifiersState, NamedKey};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Action {
    NewWindow,
    SaveArrangement,
    RestoreArrangement,
    CloseWindow,
    NextWindow,
    PrevWindow,
    NewTab,
    Profiles,
    Passwords,
    ClosePane,
    UndoClose,
    MaximizePane,
    SwapLeft,
    SwapRight,
    SwapUp,
    SwapDown,
    MovePaneToTab,
    SplitRight,
    SplitDown,
    NextPane,
    PrevPane,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    NextTab,
    PrevTab,
    Copy,
    CopyMode,
    Paste,
    PasteHistory,
    Snippets,
    CommandHistory,
    Autocomplete,
    OpenQuickly,
    Annotate,
    Toolbelt,
    Coprocess,
    AskAi,
    AiChat,
    Timestamps,
    InstantReplay,
    BroadcastTab,
    BroadcastAll,
    SelectAll,
    ClearBuffer,
    PrevMark,
    NextMark,
    SelectOutput,
    Find,
    FindNext,
    FindPrevious,
    FontBigger,
    FontSmaller,
    FontReset,
    Fullscreen,
    StatusBar,
    Settings,
    Quit,
    ScrollLineUp,
    ScrollLineDown,
    ScrollPageUp,
    ScrollPageDown,
    ScrollTop,
    ScrollBottom,
}

pub struct ActionInfo {
    pub action: Action,
    /// Config key suffix: `key.<id> = ...`.
    pub id: &'static str,
    pub label: &'static str,
    pub default: &'static str,
}

const fn info(action: Action, id: &'static str, label: &'static str, default: &'static str) -> ActionInfo {
    ActionInfo { action, id, label, default }
}

pub const ACTIONS: &[ActionInfo] = &[
    info(Action::NewWindow, "new_window", "New Window", "cmd+n"),
    info(Action::CloseWindow, "close_window", "Close Window", "cmd+shift+w"),
    info(Action::NextWindow, "next_window", "Next Window", "cmd+`"),
    info(Action::PrevWindow, "prev_window", "Previous Window", "cmd+shift+`"),
    info(Action::SaveArrangement, "save_arrangement", "Save Window Arrangement", "cmd+shift+s"),
    info(Action::RestoreArrangement, "restore_arrangement", "Restore Window Arrangement", "cmd+shift+r"),
    info(Action::NewTab, "new_tab", "New Tab", "cmd+t"),
    info(Action::Profiles, "profiles", "Open Profiles", "cmd+o"),
    info(Action::Passwords, "passwords", "Open Password Manager", "cmd+alt+f"),
    info(Action::ClosePane, "close_pane", "Close Pane", "cmd+w"),
    info(Action::UndoClose, "undo_close", "Undo Close", "cmd+z"),
    info(Action::MaximizePane, "maximize_pane", "Maximize Pane", "cmd+shift+enter"),
    info(Action::SwapLeft, "swap_left", "Swap with Pane Left", "ctrl+cmd+left"),
    info(Action::SwapRight, "swap_right", "Swap with Pane Right", "ctrl+cmd+right"),
    info(Action::SwapUp, "swap_up", "Swap with Pane Above", "ctrl+cmd+up"),
    info(Action::SwapDown, "swap_down", "Swap with Pane Below", "ctrl+cmd+down"),
    info(Action::MovePaneToTab, "move_pane_to_tab", "Move Pane to a New Tab", "cmd+alt+t"),
    info(Action::SplitRight, "split_right", "Split Vertically", "cmd+d"),
    info(Action::SplitDown, "split_down", "Split Horizontally", "cmd+shift+d"),
    info(Action::NextPane, "next_pane", "Next Pane", "cmd+]"),
    info(Action::PrevPane, "prev_pane", "Previous Pane", "cmd+["),
    info(Action::FocusLeft, "focus_left", "Select Pane Left", "cmd+alt+left"),
    info(Action::FocusRight, "focus_right", "Select Pane Right", "cmd+alt+right"),
    info(Action::FocusUp, "focus_up", "Select Pane Above", "cmd+alt+up"),
    info(Action::FocusDown, "focus_down", "Select Pane Below", "cmd+alt+down"),
    info(Action::NextTab, "next_tab", "Next Tab", "cmd+shift+] cmd+right"),
    info(Action::PrevTab, "prev_tab", "Previous Tab", "cmd+shift+[ cmd+left"),
    info(Action::Copy, "copy", "Copy", "cmd+c"),
    info(Action::CopyMode, "copy_mode", "Copy Mode", "cmd+shift+c"),
    info(Action::Paste, "paste", "Paste", "cmd+v"),
    info(Action::PasteHistory, "paste_history", "Open Paste History", "cmd+shift+h"),
    info(Action::Snippets, "snippets", "Open Snippets", "cmd+alt+s"),
    info(Action::CommandHistory, "command_history", "Open Command History", "cmd+shift+;"),
    info(Action::Autocomplete, "autocomplete", "Autocomplete", "cmd+;"),
    info(Action::OpenQuickly, "open_quickly", "Open Quickly", "cmd+shift+o"),
    info(Action::Annotate, "annotate", "Annotate Selection", "cmd+alt+a"),
    info(Action::Toolbelt, "toolbelt", "Show or Hide Toolbelt", "cmd+alt+shift+b"),
    info(Action::Coprocess, "coprocess", "Run or Stop Coprocess", "cmd+alt+r"),
    info(Action::AskAi, "ask_ai", "Ask AI for a Command", "cmd+y"),
    info(Action::AiChat, "ai_chat", "Open AI Chat", "cmd+shift+y"),
    info(Action::Timestamps, "timestamps", "Show or Hide Timestamps", "cmd+shift+e"),
    info(Action::InstantReplay, "instant_replay", "Instant Replay", "cmd+alt+b"),
    info(Action::BroadcastTab, "broadcast_tab", "Broadcast Input to All Panes in Tab", "cmd+alt+i"),
    info(Action::BroadcastAll, "broadcast_all", "Broadcast Input to All Panes in All Tabs", "cmd+shift+i"),
    info(Action::SelectAll, "select_all", "Select All", "cmd+a"),
    info(Action::ClearBuffer, "clear_buffer", "Clear Buffer", "cmd+k"),
    info(Action::PrevMark, "prev_mark", "Jump to Previous Prompt", "cmd+shift+up"),
    info(Action::NextMark, "next_mark", "Jump to Next Prompt", "cmd+shift+down"),
    info(Action::SelectOutput, "select_output", "Select Output of Last Command", "cmd+shift+a"),
    info(Action::Find, "find", "Find", "cmd+f"),
    info(Action::FindNext, "find_next", "Find Next", "cmd+g"),
    info(Action::FindPrevious, "find_previous", "Find Previous", "cmd+shift+g"),
    info(Action::FontBigger, "font_bigger", "Make Text Bigger", "cmd+= cmd+shift+= cmd+plus"),
    info(Action::FontSmaller, "font_smaller", "Make Text Smaller", "cmd+-"),
    info(Action::FontReset, "font_reset", "Make Text Normal Size", "cmd+0"),
    info(Action::Fullscreen, "fullscreen", "Toggle Full Screen", "cmd+enter"),
    info(Action::StatusBar, "status_bar", "Show or Hide Status Bar", "cmd+shift+b"),
    info(Action::Settings, "settings", "Settings", "cmd+,"),
    info(Action::Quit, "quit", "Quit", "cmd+q"),
    info(Action::ScrollLineUp, "scroll_line_up", "Scroll One Line Up", "cmd+up"),
    info(Action::ScrollLineDown, "scroll_line_down", "Scroll One Line Down", "cmd+down"),
    info(Action::ScrollPageUp, "scroll_page_up", "Scroll One Page Up", "shift+pageup cmd+pageup"),
    info(Action::ScrollPageDown, "scroll_page_down", "Scroll One Page Down", "shift+pagedown cmd+pagedown"),
    info(Action::ScrollTop, "scroll_top", "Scroll to Top", "cmd+home"),
    info(Action::ScrollBottom, "scroll_bottom", "Scroll to Bottom", "cmd+end"),
];

pub fn default_bindings() -> Vec<String> {
    ACTIONS.iter().map(|a| a.default.to_string()).collect()
}

const NAMED: &[&str] = &[
    "enter", "tab", "space", "esc", "backspace", "delete", "left", "right", "up", "down", "home",
    "end", "pageup", "pagedown", "plus", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9",
    "f10", "f11", "f12",
];

fn canonical(ctrl: bool, alt: bool, shift: bool, cmd: bool, key: &str) -> String {
    let mut out = String::new();
    for (on, name) in [(ctrl, "ctrl+"), (alt, "alt+"), (shift, "shift+"), (cmd, "cmd+")] {
        if on {
            out.push_str(name);
        }
    }
    out.push_str(key);
    out
}

/// Canonical form of one written shortcut, or `None` if it is malformed.
pub fn normalize(combo: &str) -> Option<String> {
    let combo = combo.trim().to_lowercase();
    // The key is everything after the last `+` separator (so `cmd++` works).
    let (mods, key) = match combo.char_indices().rev().skip(1).find(|(_, c)| *c == '+') {
        Some((i, _)) => (&combo[..i], &combo[i + 1..]),
        None => ("", combo.as_str()),
    };
    let (mut ctrl, mut alt, mut shift, mut cmd) = (false, false, false, false);
    for m in mods.split('+').filter(|m| !m.is_empty()) {
        match m {
            "ctrl" | "control" => ctrl = true,
            "alt" | "opt" | "option" => alt = true,
            "shift" => shift = true,
            "cmd" | "command" | "super" | "win" => cmd = true,
            _ => return None,
        }
    }
    let key = match key {
        "+" => "plus",
        "return" => "enter",
        "escape" => "esc",
        k => k,
    };
    let valid = key.chars().count() == 1 || NAMED.contains(&key);
    valid.then(|| canonical(ctrl, alt, shift, cmd, key))
}

/// A shortcut as macOS's system-wide hotkey API wants it: Carbon modifier
/// flags and a virtual key code (which names a key by its position on a US
/// keyboard). `None` if the shortcut is malformed or has no such key.
pub fn hotkey_code(combo: &str) -> Option<(u32, u32)> {
    const KEYS: &[(&str, u32)] = &[
        ("a", 0), ("s", 1), ("d", 2), ("f", 3), ("h", 4), ("g", 5), ("z", 6), ("x", 7), ("c", 8), ("v", 9),
        ("b", 11), ("q", 12), ("w", 13), ("e", 14), ("r", 15), ("y", 16), ("t", 17), ("1", 18), ("2", 19),
        ("3", 20), ("4", 21), ("6", 22), ("5", 23), ("=", 24), ("9", 25), ("7", 26), ("-", 27), ("8", 28),
        ("0", 29), ("]", 30), ("o", 31), ("u", 32), ("[", 33), ("i", 34), ("p", 35), ("enter", 36), ("l", 37),
        ("j", 38), ("'", 39), ("k", 40), (";", 41), ("\\", 42), (",", 43), ("/", 44), ("n", 45), ("m", 46),
        (".", 47), ("tab", 48), ("space", 49), ("`", 50), ("backspace", 51), ("esc", 53), ("f1", 122),
        ("f2", 120), ("f3", 99), ("f4", 118), ("f5", 96), ("f6", 97), ("f7", 98), ("f8", 100), ("f9", 101),
        ("f10", 109), ("f11", 103), ("f12", 111), ("home", 115), ("pageup", 116), ("delete", 117),
        ("end", 119), ("pagedown", 121), ("left", 123), ("right", 124), ("down", 125), ("up", 126),
    ];
    let canonical = normalize(combo)?;
    let (mods, key) = match canonical.rfind('+').filter(|i| *i + 1 < canonical.len()) {
        Some(i) => (&canonical[..i], &canonical[i + 1..]),
        None => ("", canonical.as_str()),
    };
    let code = KEYS.iter().find(|(name, _)| *name == key)?.1;
    let flag = |name: &str, bit: u32| if mods.split('+').any(|m| m == name) { bit } else { 0 };
    let flags = flag("cmd", 0x100) | flag("shift", 0x200) | flag("alt", 0x800) | flag("ctrl", 0x1000);
    // A plain key would be taken away from every other application.
    (flags & !0x200 != 0 || key.starts_with('f') && key.len() > 1).then_some((flags, code))
}

/// Canonical shortcut for a key press. `base` is the key ignoring modifiers.
pub fn from_event(base: &Key, mods: ModifiersState) -> Option<String> {
    let key: String = match base {
        Key::Character(s) if s.as_str() == "+" => "plus".into(),
        Key::Character(s) if s.chars().count() == 1 => s.to_lowercase(),
        Key::Named(named) => match named {
            NamedKey::Enter => "enter",
            NamedKey::Tab => "tab",
            NamedKey::Space => "space",
            NamedKey::Escape => "esc",
            NamedKey::Backspace => "backspace",
            NamedKey::Delete => "delete",
            NamedKey::ArrowLeft => "left",
            NamedKey::ArrowRight => "right",
            NamedKey::ArrowUp => "up",
            NamedKey::ArrowDown => "down",
            NamedKey::Home => "home",
            NamedKey::End => "end",
            NamedKey::PageUp => "pageup",
            NamedKey::PageDown => "pagedown",
            NamedKey::F1 => "f1",
            NamedKey::F2 => "f2",
            NamedKey::F3 => "f3",
            NamedKey::F4 => "f4",
            NamedKey::F5 => "f5",
            NamedKey::F6 => "f6",
            NamedKey::F7 => "f7",
            NamedKey::F8 => "f8",
            NamedKey::F9 => "f9",
            NamedKey::F10 => "f10",
            NamedKey::F11 => "f11",
            NamedKey::F12 => "f12",
            _ => return None,
        }
        .into(),
        _ => return None,
    };
    Some(canonical(mods.control_key(), mods.alt_key(), mods.shift_key(), mods.super_key(), &key))
}

/// Lookup table from canonical shortcut to action. `bindings` is parallel
/// to [`ACTIONS`]; malformed shortcuts are skipped.
pub fn build_map(bindings: &[String]) -> HashMap<String, Action> {
    let mut map = HashMap::new();
    for (info, binding) in ACTIONS.iter().zip(bindings) {
        for combo in binding.split_whitespace().filter_map(normalize) {
            map.entry(combo).or_insert(info.action);
        }
    }
    map
}

/// The shortcuts in `binding` that cannot be parsed.
pub fn invalid_combos(binding: &str) -> Vec<&str> {
    binding.split_whitespace().filter(|c| normalize(c).is_none()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_shortcuts() {
        assert_eq!(normalize("Cmd+Shift+D").as_deref(), Some("shift+cmd+d"));
        assert_eq!(normalize("opt+command+Left").as_deref(), Some("alt+cmd+left"));
        assert_eq!(normalize("cmd++").as_deref(), Some("cmd+plus"));
        assert_eq!(normalize("cmd+,").as_deref(), Some("cmd+,"));
        assert_eq!(normalize("f5").as_deref(), Some("f5"));
        assert_eq!(normalize("hyper+x"), None);
        assert_eq!(normalize("cmd+banana"), None);
    }

    #[test]
    fn translates_system_hotkeys() {
        assert_eq!(hotkey_code("alt+space"), Some((0x800, 49)));
        assert_eq!(hotkey_code("Ctrl+`"), Some((0x1000, 50)));
        assert_eq!(hotkey_code("cmd+shift+T"), Some((0x300, 17)));
        assert_eq!(hotkey_code("f12"), Some((0, 111)));
        // No modifier (or only Shift) on an ordinary key: refused.
        assert_eq!(hotkey_code("space"), None);
        assert_eq!(hotkey_code("shift+a"), None);
        assert_eq!(hotkey_code(""), None);
        assert_eq!(hotkey_code("cmd+banana"), None);
    }

    #[test]
    fn default_bindings_are_valid_and_unique() {
        let defaults = default_bindings();
        for (info, binding) in ACTIONS.iter().zip(&defaults) {
            assert!(invalid_combos(binding).is_empty(), "{}", info.id);
        }
        let total: usize = defaults.iter().map(|b| b.split_whitespace().count()).sum();
        assert_eq!(build_map(&defaults).len(), total);
    }

    #[test]
    fn events_match_bindings() {
        let map = build_map(&default_bindings());
        let combo = from_event(
            &Key::Character("d".into()),
            ModifiersState::SUPER | ModifiersState::SHIFT,
        );
        assert_eq!(map.get(&combo.unwrap()), Some(&Action::SplitDown));
        let combo = from_event(&Key::Named(NamedKey::PageUp), ModifiersState::SHIFT);
        assert_eq!(map.get(&combo.unwrap()), Some(&Action::ScrollPageUp));
    }
}
