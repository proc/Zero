//! Where a Cmd+clicked file opens ("semantic history" in iTerm2): its
//! default application, an editor at the clicked line, or a command of the
//! user's own, run in the background or in a new tab.

use std::path::Path;

/// What opens a clicked file. Folders always open in Finder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editor {
    /// The file's default application (no line number).
    Default,
    VsCode,
    Cursor,
    Zed,
    Sublime,
    TextMate,
    BBEdit,
    Xcode,
    /// The profile's `open_files_command`, run in the background.
    Command,
    /// The profile's `open_files_command`, run in a new tab: for terminal
    /// editors such as vim.
    Tab,
}

pub const ALL: &[Editor] = &[
    Editor::Default,
    Editor::VsCode,
    Editor::Cursor,
    Editor::Zed,
    Editor::Sublime,
    Editor::TextMate,
    Editor::BBEdit,
    Editor::Xcode,
    Editor::Command,
    Editor::Tab,
];

/// What `open_files_command` is when the profile leaves it empty: the
/// editor in $VISUAL or $EDITOR, else vi.
pub const DEFAULT_COMMAND: &str = "${VISUAL:-${EDITOR:-vi}} +{line} {file}";

impl Editor {
    pub fn key(self) -> &'static str {
        match self {
            Editor::Default => "default",
            Editor::VsCode => "vscode",
            Editor::Cursor => "cursor",
            Editor::Zed => "zed",
            Editor::Sublime => "sublime",
            Editor::TextMate => "textmate",
            Editor::BBEdit => "bbedit",
            Editor::Xcode => "xcode",
            Editor::Command => "command",
            Editor::Tab => "tab",
        }
    }

    pub fn parse(value: &str) -> Option<Editor> {
        ALL.iter().copied().find(|e| e.key() == value.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Editor::Default => "Default application",
            Editor::VsCode => "Visual Studio Code",
            Editor::Cursor => "Cursor",
            Editor::Zed => "Zed",
            Editor::Sublime => "Sublime Text",
            Editor::TextMate => "TextMate",
            Editor::BBEdit => "BBEdit",
            Editor::Xcode => "Xcode",
            Editor::Command => "Run a command",
            Editor::Tab => "Run a command in a new tab",
        }
    }
}

/// A clicked file and where in it. Line and column are 1-based; 0 means
/// none was given.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spot<'a> {
    pub path: &'a Path,
    pub line: u32,
    pub column: u32,
}

/// How to open a spot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// Hand the path to the platform's default opener (`open`).
    Default,
    /// `open <url>`: the editor's own URL scheme.
    Url(String),
    /// Run this program with these arguments, no shell involved.
    Exec(Vec<String>),
    /// Run this script with the user's login shell (`$SHELL -l -c`), in the
    /// background or, if `tab`, in a new tab.
    Shell { script: String, tab: bool },
}

/// How `editor` opens `spot`. `command` is the profile's command template.
pub fn launch(editor: Editor, command: &str, spot: &Spot) -> Launch {
    let path = spot.path.to_string_lossy();
    let line = spot.line.max(1);
    let column = spot.column.max(1);
    // `path:line:column`, as the editors' URLs and command lines take it.
    let at = match (spot.line, spot.column) {
        (0, _) => String::new(),
        (l, 0) => format!(":{l}"),
        (l, c) => format!(":{l}:{c}"),
    };
    let file_url = format!("file://{}", encode(&path, false));
    match editor {
        Editor::Default => Launch::Default,
        Editor::VsCode => Launch::Url(format!("vscode://file{}{at}", encode(&path, false))),
        Editor::Cursor => Launch::Url(format!("cursor://file{}{at}", encode(&path, false))),
        Editor::Zed => Launch::Url(format!("zed://file{}{at}", encode(&path, false))),
        Editor::TextMate => Launch::Url(format!(
            "txmt://open?url={}&line={line}&column={column}",
            encode(&file_url, true)
        )),
        Editor::BBEdit => Launch::Url(format!(
            "x-bbedit://open?url={}&line={line}&column={column}",
            encode(&file_url, true)
        )),
        Editor::Sublime => {
            const BUNDLED: &str = "/Applications/Sublime Text.app/Contents/SharedSupport/bin/subl";
            let program = if Path::new(BUNDLED).exists() { BUNDLED } else { "subl" };
            Launch::Exec(vec![program.into(), format!("{path}{at}")])
        }
        Editor::Xcode => {
            let mut argv = vec!["/usr/bin/xed".to_string()];
            if spot.line > 0 {
                argv.extend(["-l".to_string(), line.to_string()]);
            }
            argv.push(path.into_owned());
            Launch::Exec(argv)
        }
        Editor::Command | Editor::Tab => {
            let template = if command.trim().is_empty() { DEFAULT_COMMAND } else { command.trim() };
            let dir = spot.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let script = template
                .replace("{file}", &quote(&path))
                .replace("{dir}", &quote(&dir))
                .replace("{line}", &line.to_string())
                .replace("{column}", &column.to_string());
            Launch::Shell { script, tab: editor == Editor::Tab }
        }
    }
}

/// `text` quoted for a POSIX shell: it stays one word and nothing in it is
/// expanded or run.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Percent-encode for a URL. Unreserved characters stay; `/` stays unless
/// `all` (for a URL nested in a query parameter).
fn encode(text: &str, all: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        let keep = b.is_ascii_alphanumeric() || b"-._~".contains(&b) || (!all && b == b'/');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_each_editors_launch() {
        let path = Path::new("/Users/me/my code/a'b.rs");
        let spot = Spot { path, line: 12, column: 5 };
        let launch = |editor| super::launch(editor, "", &spot);
        assert_eq!(launch(Editor::Default), Launch::Default);
        assert_eq!(launch(Editor::VsCode), Launch::Url("vscode://file/Users/me/my%20code/a%27b.rs:12:5".into()));
        assert_eq!(launch(Editor::Cursor), Launch::Url("cursor://file/Users/me/my%20code/a%27b.rs:12:5".into()));
        assert_eq!(launch(Editor::Zed), Launch::Url("zed://file/Users/me/my%20code/a%27b.rs:12:5".into()));
        assert_eq!(
            launch(Editor::TextMate),
            Launch::Url("txmt://open?url=file%3A%2F%2F%2FUsers%2Fme%2Fmy%2520code%2Fa%2527b.rs&line=12&column=5".into())
        );
        assert_eq!(
            launch(Editor::Xcode),
            Launch::Exec(vec!["/usr/bin/xed".into(), "-l".into(), "12".into(), "/Users/me/my code/a'b.rs".into()])
        );
        assert!(matches!(launch(Editor::Sublime), Launch::Exec(argv) if argv[1] == "/Users/me/my code/a'b.rs:12:5"));
        // The default command, with the path quoted so it stays one word.
        assert_eq!(
            launch(Editor::Tab),
            Launch::Shell { script: r"${VISUAL:-${EDITOR:-vi}} +12 '/Users/me/my code/a'\''b.rs'".into(), tab: true }
        );
        let custom = super::launch(Editor::Command, "mvim -c 'call cursor({line},{column})' {file} # {dir}", &spot);
        assert_eq!(
            custom,
            Launch::Shell {
                script: r"mvim -c 'call cursor(12,5)' '/Users/me/my code/a'\''b.rs' # '/Users/me/my code'".into(),
                tab: false
            }
        );
        // Without a line number: none in the URL, line 1 for commands.
        let plain = Spot { path: Path::new("/tmp/x"), line: 0, column: 0 };
        assert_eq!(super::launch(Editor::VsCode, "", &plain), Launch::Url("vscode://file/tmp/x".into()));
        assert_eq!(super::launch(Editor::Xcode, "", &plain), Launch::Exec(vec!["/usr/bin/xed".into(), "/tmp/x".into()]));
        assert!(matches!(super::launch(Editor::Tab, "vim +{line} {file}", &plain), Launch::Shell { script, .. } if script == "vim +1 '/tmp/x'"));
        let line_only = Spot { path: Path::new("/tmp/x"), line: 7, column: 0 };
        assert_eq!(super::launch(Editor::Zed, "", &line_only), Launch::Url("zed://file/tmp/x:7".into()));
        for e in ALL {
            assert_eq!(Editor::parse(e.key()), Some(*e));
        }
        assert_eq!(Editor::parse("emacs"), None);
    }

    #[test]
    fn quoting_survives_the_shell() {
        let nasty = "it's $(touch /nonexistent/x) `id` \"q\" \\ ;|&";
        let out = std::process::Command::new("/bin/sh").arg("-c").arg(format!("printf %s {}", quote(nasty))).output().unwrap();
        assert_eq!(String::from_utf8(out.stdout).unwrap(), nasty);
    }
}
