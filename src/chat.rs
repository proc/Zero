//! AI chat (Cmd+Shift+Y): a conversation about the session that was in
//! front when it opened. The model can use tools to look at that session and
//! act on it; each kind of tool runs only as its permission allows (Settings
//! → AI → Chat permissions, and what this chat was allowed since), and the
//! user is asked when it says to ask.
//!
//! This file has the window's contents, the tools and the parts of running
//! them that need no terminal; the app drives the conversation.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::ai::{Capability, Permission, Tool, CAPABILITIES};

/// Most a tool hands back to the model.
pub const MAX_RESULT: usize = 64 << 10;

/// The tools, each under one capability.
pub fn tools() -> Vec<(Tool, Capability)> {
    let tool = |name, description, schema| Tool { name, description, schema };
    vec![
        (
            tool(
                "terminal_state",
                "Get the state of the user's terminal session: its current directory, shell, the program running in it, \
                 the last command and its exit status, and its size. Call this first when the question depends on where \
                 the user is or what just happened.",
                json!({"type": "object", "properties": {}}),
            ),
            Capability::CheckState,
        ),
        (
            tool(
                "view_contents",
                "Read the text of the user's terminal session: its screen and recent scrollback, oldest line first. Call \
                 this to see output the user refers to, such as an error.",
                json!({"type": "object", "properties": {"lines": {"type": "integer", "description": "How many lines, from the bottom (1 to 2000, default 100)."}}}),
            ),
            Capability::ViewContents,
        ),
        (
            tool(
                "run_command",
                "Run a shell command apart from the user's session (with /bin/sh, in the session's directory) and get its \
                 output and exit status. Use it to inspect things (files, git, versions); it cannot be interactive and \
                 stops after two minutes. The user may refuse.",
                json!({"type": "object", "properties": {"command": {"type": "string", "description": "The command line."}}, "required": ["command"]}),
            ),
            Capability::RunCommands,
        ),
        (
            tool(
                "type_in_terminal",
                "Type text into the user's own terminal session, as if from the keyboard, optionally pressing Return. Use \
                 it only when the user wants something done in their session itself; the user may refuse.",
                json!({"type": "object", "properties": {
                    "text": {"type": "string", "description": "What to type."},
                    "press_return": {"type": "boolean", "description": "Press Return after it (runs a command line)."}
                }, "required": ["text"]}),
            ),
            Capability::ControlTerminal,
        ),
        (
            tool(
                "view_manpage",
                "Read a manual page installed on the user's machine. Call this to check a command's options before \
                 suggesting them.",
                json!({"type": "object", "properties": {
                    "page": {"type": "string", "description": "The page, such as tar or git-rebase."},
                    "section": {"type": "string", "description": "The section, such as 1 or 5 (optional)."}
                }, "required": ["page"]}),
            ),
            Capability::ViewManpages,
        ),
        (
            tool(
                "write_clipboard",
                "Put text on the user's clipboard, for them to paste.",
                json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}),
            ),
            Capability::WriteClipboard,
        ),
        (
            tool(
                "write_file",
                "Create or replace a file (or add to its end), relative to the session's directory. The folder must \
                 exist. The user may refuse.",
                json!({"type": "object", "properties": {
                    "path": {"type": "string"},
                    "contents": {"type": "string"},
                    "append": {"type": "boolean", "description": "Add to the end instead of replacing."}
                }, "required": ["path", "contents"]}),
            ),
            Capability::WriteFiles,
        ),
        (
            tool(
                "open_url",
                "Open an http or https web page in the user's browser.",
                json!({"type": "object", "properties": {"url": {"type": "string"}}, "required": ["url"]}),
            ),
            Capability::OpenBrowser,
        ),
    ]
}

/// A tool call, checked: what it is and its inputs.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    State,
    View { lines: usize },
    Run { command: String },
    Type { text: String, enter: bool },
    Man { page: String, section: Option<String> },
    Clipboard { text: String },
    Write { path: String, contents: String, append: bool },
    Open { url: String },
}

impl Action {
    pub fn capability(&self) -> Capability {
        match self {
            Action::State => Capability::CheckState,
            Action::View { .. } => Capability::ViewContents,
            Action::Run { .. } => Capability::RunCommands,
            Action::Type { .. } => Capability::ControlTerminal,
            Action::Man { .. } => Capability::ViewManpages,
            Action::Clipboard { .. } => Capability::WriteClipboard,
            Action::Write { .. } => Capability::WriteFiles,
            Action::Open { .. } => Capability::OpenBrowser,
        }
    }

    /// What it does, in a few words, and the detail to show (a command, a
    /// path...).
    pub fn describe(&self) -> (String, String) {
        match self {
            Action::State => ("Check the terminal's state".into(), String::new()),
            Action::View { lines } => (format!("Read the last {lines} lines of the session"), String::new()),
            Action::Run { command } => ("Run a command".into(), command.clone()),
            Action::Type { text, enter: true } => ("Type into your session and press Return".into(), text.clone()),
            Action::Type { text, enter: false } => ("Type into your session".into(), text.clone()),
            Action::Man { page, section } => ("Read a manual page".into(), match section {
                Some(s) => format!("man {s} {page}"),
                None => format!("man {page}"),
            }),
            Action::Clipboard { text } => ("Copy to the clipboard".into(), preview(text, 400)),
            Action::Write { path, contents, append } => (
                format!("{} a file ({} bytes)", if *append { "Add to" } else { "Write" }, contents.len()),
                format!("{path}\n\n{}", preview(contents, 1200)),
            ),
            Action::Open { url } => ("Open in the browser".into(), url.clone()),
        }
    }

    /// The command line it would run in a shell, for the safety check.
    pub fn command_line(&self) -> Option<&str> {
        match self {
            Action::Run { command } => Some(command),
            Action::Type { text, enter: true } => Some(text),
            _ => None,
        }
    }
}

fn preview(text: &str, most: usize) -> String {
    if text.len() <= most {
        return text.to_string();
    }
    let mut end = most;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\u{2026}", &text[..end])
}

/// Check a call's name and input, as the model may send anything.
pub fn parse_call(name: &str, input: &Value) -> Result<Action, String> {
    let Value::Object(map) = input else {
        return Err(format!("The input was not a JSON object: {}", preview(&input.to_string(), 200)));
    };
    let text = |key: &str| -> Result<String, String> {
        match map.get(key) {
            Some(Value::String(s)) => Ok(s.clone()),
            Some(_) => Err(format!("`{key}` must be a string")),
            None => Err(format!("`{key}` is required")),
        }
    };
    let flag = |key: &str| -> Result<bool, String> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("`{key}` must be true or false")),
        }
    };
    let action = match name {
        "terminal_state" => Action::State,
        "view_contents" => {
            let lines = match map.get("lines") {
                None | Some(Value::Null) => 100,
                Some(v) => v.as_u64().ok_or("`lines` must be a whole number")? as usize,
            };
            Action::View { lines: lines.clamp(1, 2000) }
        }
        "run_command" => Action::Run { command: text("command")? },
        "type_in_terminal" => Action::Type { text: text("text")?, enter: flag("press_return")? },
        "view_manpage" => {
            let page = text("page")?;
            let section = match map.get("section") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            };
            // Names only: nothing that a shell or man could read as more.
            let plain = |s: &str| !s.is_empty() && s.len() <= 80 && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || "._+-:".contains(c));
            if !plain(&page) || section.as_deref().is_some_and(|s| !plain(s)) {
                return Err("That is not a manual page name.".into());
            }
            Action::Man { page, section }
        }
        "write_clipboard" => Action::Clipboard { text: text("text")? },
        "write_file" => {
            let contents = text("contents")?;
            if contents.len() > 1 << 20 {
                return Err("Files over 1 MB are not written.".into());
            }
            Action::Write { path: text("path")?, contents, append: flag("append")? }
        }
        "open_url" => {
            let url = text("url")?;
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://")) || url.chars().any(char::is_whitespace) {
                return Err("Only http and https addresses are opened.".into());
            }
            Action::Open { url }
        }
        other => return Err(format!("There is no tool called {other}.")),
    };
    // Text typed into the session: no control characters but tab, so
    // nothing beyond the text itself (and the Return asked for) is sent.
    if let Action::Type { text, .. } = &action {
        if text.chars().any(|c| c.is_control() && c != '\t') {
            return Err("The text has control characters; type plain text, and use press_return for Return.".into());
        }
    }
    Ok(action)
}

/// Run a command apart from the session: its exit status and output.
pub fn run_command(command: &str, dir: Option<PathBuf>) -> (String, bool) {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command).env("PATH", crate::coprocess::path()).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        cmd.current_dir(dir);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return (format!("Could not run it: {e}"), true),
    };
    let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut out).take(MAX_RESULT as u64 * 2).read_to_end(&mut buf);
        buf
    });
    let errors = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut err).take(MAX_RESULT as u64).read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let (out, err) = (reader.join().unwrap_or_default(), errors.join().unwrap_or_default());
    let mut text = String::from_utf8_lossy(&out).into_owned();
    if !err.is_empty() {
        text.push_str("\n[stderr]\n");
        text.push_str(&String::from_utf8_lossy(&err));
    }
    let text = preview(text.trim_end(), MAX_RESULT);
    match status {
        Some(status) => (format!("Exit status {}\n{text}", status.code().map_or("(signal)".to_string(), |c| c.to_string())), false),
        None => (format!("Stopped after two minutes.\n{text}"), true),
    }
}

/// A manual page as plain text.
pub fn manpage(page: &str, section: Option<&str>) -> (String, bool) {
    let mut cmd = Command::new("man");
    if let Some(section) = section {
        cmd.arg(section);
    }
    let out = cmd.arg(page).env("MANPAGER", "cat").env("PAGER", "cat").env("MANWIDTH", "100").env("PATH", crate::coprocess::path()).stdin(Stdio::null()).output();
    match out {
        Ok(out) if out.status.success() => (preview(&strip_overstrike(&String::from_utf8_lossy(&out.stdout)), MAX_RESULT), false),
        Ok(out) => (format!("No manual page: {}", String::from_utf8_lossy(&out.stderr).trim()), true),
        Err(e) => (format!("Could not run man: {e}"), true),
    }
}

/// Bold and underline in man's output are a character, a backspace and a
/// character again.
pub fn strip_overstrike(text: &str) -> String {
    let mut out: Vec<char> = Vec::with_capacity(text.len());
    for c in text.chars() {
        if c == '\u{8}' {
            out.pop();
        } else {
            out.push(c);
        }
    }
    out.into_iter().collect()
}

/// Write a file for the chat: relative paths are in `dir`.
pub fn write_file(path: &str, contents: &str, append: bool, dir: Option<&Path>) -> (String, bool) {
    let home = std::env::var("HOME").unwrap_or_default();
    let path = match path.strip_prefix("~/") {
        Some(rest) if !home.is_empty() => PathBuf::from(&home).join(rest),
        _ if path.starts_with('/') => PathBuf::from(path),
        _ => match dir {
            Some(dir) => dir.join(path),
            None => return ("The session's directory is not known; give a full path.".into(), true),
        },
    };
    if path.is_dir() {
        return (format!("{} is a folder.", path.display()), true);
    }
    if !path.parent().is_some_and(Path::is_dir) {
        return (format!("The folder for {} does not exist.", path.display()), true);
    }
    let written = if append {
        use std::io::Write;
        std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(contents.as_bytes()))
    } else {
        std::fs::write(&path, contents)
    };
    match written {
        Ok(()) => (format!("Wrote {} bytes to {}.", contents.len(), path.display()), false),
        Err(e) => (format!("Could not write {}: {e}", path.display()), true),
    }
}

// ---- the window ---------------------------------------------------------------

/// How a tool call stands.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// The safety check is asking about it.
    Checking,
    /// Waiting for the user; with the safety check's warning, if any.
    Asking(Option<String>),
    Running,
    Done,
    Failed,
    Denied,
}

#[derive(Clone, Debug)]
pub enum Entry {
    User(String),
    Assistant(String),
    Tool { id: String, title: String, detail: String, status: Status, output: String },
    Note(String),
    Error(String),
}

/// What the window asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Out {
    Send(String),
    /// Allow or deny a tool call; `always` allows its kind for the rest of
    /// this chat.
    Decide { id: String, allow: bool, always: bool },
    Stop,
    NewChat,
}

pub struct ChatUi {
    pub about: String,
    pub provider: String,
    pub entries: Vec<Entry>,
    pub input: String,
    /// What it is waiting for, while it waits.
    pub busy: Option<String>,
    pub outbox: Vec<Out>,
    /// What this chat may do without asking.
    pub permissions: [Permission; 8],
    scroll_down: bool,
}

impl ChatUi {
    pub fn new(about: String, provider: String, permissions: [Permission; 8]) -> ChatUi {
        ChatUi { about, provider, entries: Vec::new(), input: String::new(), busy: None, outbox: Vec::new(), permissions, scroll_down: true }
    }

    pub fn push(&mut self, entry: Entry) {
        self.entries.push(entry);
        self.scroll_down = true;
    }

    /// The tool entry with this id.
    pub fn tool(&mut self, id: &str) -> Option<(&mut Status, &mut String)> {
        self.scroll_down = true;
        self.entries.iter_mut().rev().find_map(|e| match e {
            Entry::Tool { id: i, status, output, .. } if i == id => Some((status, output)),
            _ => None,
        })
    }
}

impl crate::settings::Form for ChatUi {
    fn show(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("about").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.strong(format!("About: {}", self.about));
                ui.weak(format!("\u{b7} {}", self.provider));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("New Chat").clicked() {
                        self.outbox.push(Out::NewChat);
                    }
                    let allowed = CAPABILITIES.iter().filter(|c| self.permissions[c.index()] == Permission::Allow).count();
                    ui.weak(format!("{allowed} of 8 kinds of tool allowed without asking")).on_hover_text(
                        CAPABILITIES.iter().map(|c| format!("{}: {}", c.label(), self.permissions[c.index()].label())).collect::<Vec<_>>().join("\n"),
                    );
                });
            });
            ui.add_space(4.0);
        });
        egui::TopBottomPanel::bottom("compose").show(ctx, |ui| {
            ui.add_space(6.0);
            let busy = self.busy.is_some();
            ui.horizontal(|ui| {
                let field = egui::TextEdit::multiline(&mut self.input)
                    .hint_text(if busy { "Waiting\u{2026}" } else { "Ask about your session (Return sends, Shift+Return for a new line)" })
                    .desired_rows(2)
                    .desired_width(ui.available_width() - 80.0)
                    .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT, egui::Key::Enter));
                let response = ui.add_enabled(!busy, field);
                let enter = response.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter) && !i.modifiers.shift);
                if busy {
                    if ui.button("Stop").clicked() {
                        self.outbox.push(Out::Stop);
                    }
                } else if (ui.button("Send").clicked() || enter) && !self.input.trim().is_empty() {
                    self.outbox.push(Out::Send(self.input.trim().to_string()));
                    self.input.clear();
                    response.request_focus();
                }
                if !busy && !response.has_focus() && self.entries.is_empty() {
                    response.request_focus();
                }
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let scroll_down = std::mem::take(&mut self.scroll_down);
            egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
                if self.entries.is_empty() {
                    ui.weak("Ask anything about your terminal session. The AI can use tools to look at it and act on it, \
                             each as Settings \u{2192} AI \u{2192} Chat permissions allows; you are asked otherwise.");
                }
                let mut decisions = Vec::new();
                for entry in &self.entries {
                    ui.add_space(6.0);
                    match entry {
                        Entry::User(text) => {
                            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                                egui::Frame::new().fill(egui::Color32::from_rgb(40, 60, 95)).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                                    ui.set_max_width(ui.available_width() * 0.8);
                                    ui.add(egui::Label::new(text).wrap().selectable(true));
                                });
                            });
                        }
                        Entry::Assistant(text) => {
                            let color = ui.visuals().strong_text_color();
                            ui.add(egui::Label::new(egui::RichText::new(text).color(color)).wrap().selectable(true));
                        }
                        Entry::Note(text) => {
                            ui.weak(text);
                        }
                        Entry::Error(text) => {
                            ui.colored_label(egui::Color32::from_rgb(240, 110, 110), text);
                        }
                        Entry::Tool { id, title, detail, status, output } => {
                            egui::Frame::new().stroke(egui::Stroke::new(1.0_f32, egui::Color32::from_gray(70))).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let state = match status {
                                    Status::Checking => "checking safety\u{2026}",
                                    Status::Asking(_) => "needs your OK",
                                    Status::Running => "running\u{2026}",
                                    Status::Done => "done",
                                    Status::Failed => "failed",
                                    Status::Denied => "not allowed",
                                };
                                ui.horizontal(|ui| {
                                    ui.strong(title);
                                    ui.weak(state);
                                });
                                if !detail.is_empty() {
                                    ui.add(egui::Label::new(egui::RichText::new(detail).monospace()).wrap().selectable(true));
                                }
                                if let Status::Asking(warning) = status {
                                    if let Some(warning) = warning {
                                        ui.colored_label(egui::Color32::from_rgb(240, 110, 110), format!("Safety check: {warning}"));
                                    }
                                    ui.horizontal(|ui| {
                                        if ui.button("Allow Once").clicked() {
                                            decisions.push(Out::Decide { id: id.clone(), allow: true, always: false });
                                        }
                                        if warning.is_none() && ui.button("Always Allow in This Chat").clicked() {
                                            decisions.push(Out::Decide { id: id.clone(), allow: true, always: true });
                                        }
                                        if ui.button("Deny").clicked() {
                                            decisions.push(Out::Decide { id: id.clone(), allow: false, always: false });
                                        }
                                    });
                                }
                                if !output.is_empty() {
                                    egui::CollapsingHeader::new("Output").id_salt(("output", id)).show(ui, |ui| {
                                        ui.add(egui::Label::new(egui::RichText::new(preview(output, 8000)).monospace().small()).wrap().selectable(true));
                                    });
                                }
                            });
                        }
                    }
                }
                if let Some(busy) = &self.busy {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak(busy);
                    });
                }
                self.outbox.extend(decisions);
                if scroll_down {
                    ui.scroll_to_cursor(Some(egui::Align::Max));
                }
            });
        });
        if self.busy.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }
}

/// Render the chat window with a made-up conversation to a PNG, to check
/// it headlessly: `zero --snapshot-chat out.png`.
pub fn snapshot(out: &str) -> anyhow::Result<()> {
    let mut permissions = [Permission::Ask; 8];
    permissions[Capability::CheckState.index()] = Permission::Allow;
    let mut ui = ChatUi::new("zsh \u{2014} ~/src/zero".into(), "Claude \u{b7} claude-opus-5-5".into(), permissions);
    ui.push(Entry::User("Why did my last build fail?".into()));
    ui.push(Entry::Assistant("Let me look at the terminal.".into()));
    ui.push(Entry::Tool { id: "1".into(), title: "Check the terminal's state".into(), detail: String::new(), status: Status::Done, output: "Directory: ~/src/zero\nLast command: cargo build (exit status 101)".into() });
    ui.push(Entry::Tool { id: "2".into(), title: "Read the last 100 lines of the session".into(), detail: String::new(), status: Status::Done, output: "error[E0599]: no method named `trim_end` found for reference `&Row`".into() });
    ui.push(Entry::Assistant("`Row` has no `trim_end`: it holds cells, not text. Collect the cells' characters into a String first, then trim it. Want me to check the other call sites?".into()));
    ui.push(Entry::User("Yes, and clean the build folder".into()));
    ui.push(Entry::Tool { id: "3".into(), title: "Run a command".into(), detail: "rm -rf target".into(), status: Status::Asking(Some("it deletes the build folder, which takes a while to rebuild".into())), output: String::new() });
    ui.busy = None;
    crate::settings::render_form(out, &mut ui, egui::vec2(620.0, 640.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_tool_calls() {
        assert_eq!(parse_call("terminal_state", &json!({})), Ok(Action::State));
        assert_eq!(parse_call("view_contents", &json!({"lines": 50000})), Ok(Action::View { lines: 2000 }));
        assert_eq!(parse_call("view_contents", &json!({})), Ok(Action::View { lines: 100 }));
        assert!(parse_call("view_contents", &json!({"lines": "lots"})).is_err());
        assert_eq!(parse_call("run_command", &json!({"command": "ls"})), Ok(Action::Run { command: "ls".into() }));
        assert!(parse_call("run_command", &json!({})).unwrap_err().contains("required"));
        assert!(parse_call("run_command", &json!("{oops")).unwrap_err().contains("not a JSON object"));
        assert_eq!(parse_call("type_in_terminal", &json!({"text": "make", "press_return": true})), Ok(Action::Type { text: "make".into(), enter: true }));
        assert!(parse_call("type_in_terminal", &json!({"text": "ls\nrm -rf x"})).is_err(), "no line breaks sneak in");
        assert!(parse_call("type_in_terminal", &json!({"text": "\u{1b}[200~"})).is_err());
        assert_eq!(parse_call("view_manpage", &json!({"page": "tar", "section": 1})), Ok(Action::Man { page: "tar".into(), section: Some("1".into()) }));
        for bad in ["-P cat /etc/passwd", "a b", "x;rm", ""] {
            assert!(parse_call("view_manpage", &json!({"page": bad})).is_err(), "{bad}");
        }
        assert!(parse_call("open_url", &json!({"url": "file:///etc/passwd"})).is_err());
        assert!(parse_call("open_url", &json!({"url": "javascript:alert(1)"})).is_err());
        assert_eq!(parse_call("open_url", &json!({"url": "https://example.com/a"})), Ok(Action::Open { url: "https://example.com/a".into() }));
        assert!(parse_call("write_file", &json!({"path": "a", "contents": "x".repeat(2 << 20)})).is_err());
        assert!(parse_call("format_disk", &json!({})).unwrap_err().contains("no tool"));
        // Every tool is offered, under its own capability.
        let offered = tools();
        assert_eq!(offered.len(), 8);
        for (tool, capability) in &offered {
            assert_eq!(tool.schema["type"], "object", "{}", tool.name);
            let sample = match tool.name {
                "run_command" => json!({"command": "x"}),
                "type_in_terminal" | "write_clipboard" => json!({"text": "x"}),
                "view_manpage" => json!({"page": "ls"}),
                "write_file" => json!({"path": "x", "contents": ""}),
                "open_url" => json!({"url": "https://x"}),
                _ => json!({}),
            };
            assert_eq!(parse_call(tool.name, &sample).unwrap().capability(), *capability);
        }
        assert_eq!(Action::Type { text: "make".into(), enter: true }.command_line(), Some("make"));
        assert_eq!(Action::Type { text: "make".into(), enter: false }.command_line(), None);
    }

    #[test]
    fn runs_the_safe_parts() {
        let dir = std::env::temp_dir().join(format!("zero-chat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // (Another test narrows the process's umask for a moment; a folder
        // made just then would not be one we can use.)
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (out, failed) = run_command("pwd; echo oops >&2; exit 3", Some(dir.clone()));
        assert!(!failed && out.starts_with("Exit status 3\n") && out.contains("[stderr]\noops"), "{out}");
        assert!(out.contains(&std::fs::canonicalize(&dir).unwrap().display().to_string()), "{out}");
        assert_eq!(write_file("note.txt", "hi\n", false, Some(&dir)).1, false);
        assert_eq!(write_file("note.txt", "there\n", true, Some(&dir)).1, false);
        assert_eq!(std::fs::read_to_string(dir.join("note.txt")).unwrap(), "hi\nthere\n");
        assert!(write_file("missing/x.txt", "", false, Some(&dir)).1);
        assert!(write_file(".", "", false, Some(&dir)).1);
        assert!(write_file("rel.txt", "", false, None).1, "no directory, no relative paths");
        assert_eq!(strip_overstrike("N\u{8}NA\u{8}AM\u{8}ME\u{8}E _\u{8}x"), "NAME x");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
