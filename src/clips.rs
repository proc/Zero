//! Paste history and snippets: text to paste again.
//!
//! **Paste history** (Cmd+Shift+H) is the last things copied or pasted in
//! Zero, newest first. It is kept in memory only and is gone when Zero
//! quits: the clipboard is where passwords pass through.
//!
//! **Snippets** (Cmd+Opt+S) are pieces of text saved under a title. They
//! live in `snippets`, beside the config file, as plain text:
//!
//! ```text
//! [snippet Restart the app]
//! | ssh prod
//! | sudo systemctl restart app
//! ```
//!
//! Every line of a snippet's text follows a `| `; a last line that is just
//! `|` makes the text end with a Return, so pasting it runs it.
//!
//! One panel shows both (Tab switches): type to filter, Return pastes.

use std::path::PathBuf;

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// Entries the paste history keeps, and the longest text it takes.
pub const MAX_HISTORY: usize = 20;
pub const MAX_TEXT: usize = 256 << 10;
const MAX_SNIPPETS: usize = 500;
pub const MAX_TITLE: usize = 60;

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Snippet {
    pub title: String,
    pub text: String,
}

/// A title as it is stored: one line, no brackets, of bounded length.
pub fn clean_title(title: &str) -> String {
    let title: String = title.chars().filter(|c| !c.is_control() && *c != '[' && *c != ']').collect();
    title.trim().chars().take(MAX_TITLE).collect::<String>().trim().to_string()
}

pub fn serialize(list: &[Snippet]) -> String {
    let mut out = String::from("# Snippets saved by Zero (Cmd+Opt+S, or Settings > Snippets).\n");
    for snippet in list {
        out.push_str(&format!("\n[snippet {}]\n", snippet.title));
        for line in snippet.text.split('\n') {
            out.push_str(if line.is_empty() { "|\n" } else { "| " });
            if !line.is_empty() {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Parse the file. Anything malformed is skipped rather than fatal.
pub fn parse(text: &str) -> Vec<Snippet> {
    let mut list: Vec<Snippet> = Vec::new();
    let mut lines: Option<Vec<&str>> = None;
    let finish = |list: &mut Vec<Snippet>, lines: &mut Option<Vec<&str>>| {
        if let (Some(lines), Some(snippet)) = (lines.take(), list.last_mut()) {
            snippet.text = lines.join("\n");
            snippet.text.truncate(floor_boundary(&snippet.text, MAX_TEXT));
        }
    };
    for line in text.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(title) = line.trim().strip_prefix("[snippet ").and_then(|l| l.strip_suffix(']')) {
            finish(&mut list, &mut lines);
            let title = clean_title(title);
            if !title.is_empty() && list.len() < MAX_SNIPPETS {
                list.push(Snippet { title, text: String::new() });
                lines = Some(Vec::new());
            }
        } else if let (Some(lines), Some(body)) = (&mut lines, line.strip_prefix('|')) {
            lines.push(body.strip_prefix(' ').unwrap_or(body));
        }
    }
    finish(&mut list, &mut lines);
    list.retain(|s| !s.text.is_empty());
    list
}

/// The largest index not past `max` that does not split a character.
fn floor_boundary(text: &str, max: usize) -> usize {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// The saved snippets, and the file they live in.
#[derive(Default)]
pub struct Book {
    pub list: Vec<Snippet>,
    path: Option<PathBuf>,
}

impl Book {
    /// Load from `snippets` beside the config file at `config`.
    pub fn load(config: Option<PathBuf>) -> Book {
        let path = config.map(|p| p.with_file_name("snippets"));
        let text = path.as_ref().and_then(|p| {
            let small = std::fs::metadata(p).ok()?.len() <= 16 << 20;
            small.then(|| std::fs::read_to_string(p).ok())?
        });
        Book { list: text.map(|t| parse(&t)).unwrap_or_default(), path }
    }

    /// Add a snippet, in place of one with the same title.
    pub fn put(&mut self, snippet: Snippet) -> std::io::Result<()> {
        let snippet = Snippet { title: clean_title(&snippet.title), text: snippet.text };
        if snippet.title.is_empty() || snippet.text.is_empty() || snippet.text.len() > MAX_TEXT {
            return Ok(());
        }
        match self.list.iter().position(|s| s.title == snippet.title) {
            Some(at) => self.list[at] = snippet,
            None if self.list.len() < MAX_SNIPPETS => self.list.push(snippet),
            None => {}
        }
        self.save()
    }

    pub fn remove(&mut self, title: &str) -> std::io::Result<()> {
        self.list.retain(|s| s.title != title);
        self.save()
    }

    /// Replace them all (the settings window's editor).
    pub fn replace(&mut self, list: Vec<Snippet>) -> std::io::Result<()> {
        self.list = list;
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        use std::io::Write;
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Snippets may hold commands with hostnames and the like: private.
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)?.write_all(serialize(&self.list).as_bytes())?;
        // (Also when the file was there already, with other permissions.)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }
}

/// The last things copied or pasted, newest first. Never written to disk.
#[derive(Default)]
pub struct History {
    pub list: Vec<String>,
}

impl History {
    pub fn remember(&mut self, text: &str) {
        if text.trim().is_empty() || text.len() > MAX_TEXT {
            return;
        }
        self.list.retain(|old| old != text);
        self.list.insert(0, text.to_string());
        self.list.truncate(MAX_HISTORY);
    }

    pub fn forget(&mut self, text: &str) {
        self.list.retain(|old| old != text);
    }
}

// ---- the panel -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    History,
    Snippets,
    /// The command history (see `commands.rs`), shown by the same panel.
    Commands,
    /// Autocomplete's suggestions (see `complete.rs`); Tab does not lead
    /// here or away.
    Complete,
    /// Open Quickly: every pane in every window, then profiles and
    /// arrangements. Tab does not lead here or away either.
    Quick,
    /// Writing a note on the selected text: only the field shows.
    Annotate,
    /// The command for a coprocess: only the field shows.
    Coprocess,
    /// Ask AI: what to do next, then the command suggested.
    Ai,
}

/// What the panel asks for.
#[derive(Clone, PartialEq, Debug)]
pub enum Request {
    /// Paste this into the session.
    Paste(String),
    Save(Snippet),
    DeleteSnippet(String),
    Forget(String),
    ForgetCommand(String),
    /// Type this into the session (the rest of a completed word).
    Type(String),
    /// Open Quickly: go to this place (see `Panel::places`).
    Go(String),
    /// Put this note on the text being annotated (empty: remove it).
    Annotate(String),
    /// Start this coprocess on the session.
    Coprocess(String),
    /// Ask AI for a command that does this.
    AskAi(String),
}

/// The panel, while it is open.
pub struct Panel {
    pub mode: Mode,
    pub history: Vec<String>,
    pub snippets: Vec<Snippet>,
    /// Commands run, newest first, each with a note (how it ended, when).
    pub commands: Vec<(String, String)>,
    /// Autocomplete: each suggestion, a note, and what is left to type.
    pub completions: Vec<(String, String, String)>,
    /// Open Quickly: each place's name, a note (where it is, what runs
    /// there) and its key, which `Request::Go` carries.
    pub places: Vec<(String, String, String)>,
    /// What has been typed to narrow the list.
    pub filter: String,
    pub selected: usize,
    /// Text being given a title, to save it as a snippet; and the title.
    pub naming: Option<String>,
    pub title: String,
    /// The text selected in the terminal when the panel opened: what a new
    /// snippet is made from.
    pub selection: Option<String>,
    /// Cmd+Backspace was pressed once on this snippet.
    pub deleting: bool,
    pub note: &'static str,
    /// Ask AI: waiting for an answer; the command suggested and why; and
    /// what was asked for it, so that changing the question asks again.
    pub busy: bool,
    pub answer: Option<(String, String)>,
    pub asked: String,
}

/// One line for a list: line breaks shown, not followed.
pub fn preview(text: &str) -> String {
    let mut out = String::new();
    for c in text.trim_end_matches('\n').chars().take(200) {
        match c {
            '\n' => out.push_str(" \u{23ce} "),
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// "3 lines", or how long a single line is.
fn measure(text: &str) -> String {
    let lines = text.trim_end_matches('\n').split('\n').count();
    let runs = if text.ends_with('\n') { ", runs" } else { "" };
    if lines > 1 {
        format!("{lines} lines{runs}")
    } else {
        format!("{} chars{runs}", text.trim_end_matches('\n').chars().count())
    }
}

impl Panel {
    pub fn new(mode: Mode, history: &History, book: &Book, selection: Option<String>) -> Panel {
        Panel {
            mode,
            history: history.list.clone(),
            snippets: book.list.clone(),
            commands: Vec::new(),
            completions: Vec::new(),
            places: Vec::new(),
            filter: String::new(),
            selected: 0,
            naming: None,
            title: String::new(),
            selection: selection.filter(|s| !s.trim().is_empty() && s.len() <= MAX_TEXT),
            deleting: false,
            note: "",
            busy: false,
            answer: None,
            asked: String::new(),
        }
    }

    /// The rows showing: main text, a dimmer note, and what Return pastes.
    pub fn rows(&self) -> Vec<(String, String, &str)> {
        let needle = self.filter.to_lowercase();
        let keep = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);
        match self.mode {
            Mode::History => self
                .history
                .iter()
                .filter(|text| keep(text))
                .map(|text| (preview(text), measure(text), text.as_str()))
                .collect(),
            Mode::Snippets => self
                .snippets
                .iter()
                .filter(|s| keep(&s.title) || keep(&s.text))
                .map(|s| (s.title.clone(), preview(&s.text), s.text.as_str()))
                .collect(),
            Mode::Commands => self
                .commands
                .iter()
                .filter(|(command, _)| keep(command))
                .map(|(command, note)| (preview(command), note.clone(), command.as_str()))
                .collect(),
            Mode::Complete => self
                .completions
                .iter()
                .filter(|(text, _, _)| keep(text))
                .map(|(text, note, insert)| (text.clone(), note.clone(), insert.as_str()))
                .collect(),
            Mode::Annotate | Mode::Coprocess | Mode::Ai => Vec::new(),
            Mode::Quick => {
                // Every word typed must be in the name or the note; places
                // whose name has the whole filter come first.
                let words: Vec<&str> = needle.split_whitespace().collect();
                let mut rows: Vec<(bool, (String, String, &str))> = self
                    .places
                    .iter()
                    .filter_map(|(name, note, key)| {
                        let (n, d) = (name.to_lowercase(), note.to_lowercase());
                        let all = words.iter().all(|w| n.contains(w) || d.contains(w));
                        all.then(|| (!n.contains(needle.trim()), (name.clone(), note.clone(), key.as_str())))
                    })
                    .collect();
                rows.sort_by_key(|(later, _)| *later);
                rows.into_iter().map(|(_, row)| row).collect()
            }
        }
    }

    fn chosen(&self) -> Option<(String, String)> {
        let rows = self.rows();
        let (title, _, text) = rows.get(self.selected.min(rows.len().saturating_sub(1)))?;
        Some((title.clone(), text.to_string()))
    }

    fn touched(&mut self) {
        self.deleting = false;
        self.note = "";
    }

    pub fn push(&mut self, text: &str) {
        self.touched();
        let clean = text.chars().filter(|c| !c.is_control());
        if matches!(self.mode, Mode::Annotate | Mode::Coprocess | Mode::Ai) {
            self.title.extend(clean);
            self.title = self.title.chars().take(crate::term::MAX_NOTE_TEXT).collect();
        } else if self.naming.is_some() {
            self.title.extend(clean.filter(|c| *c != '[' && *c != ']'));
            self.title = self.title.chars().take(MAX_TITLE).collect();
        } else {
            self.filter.extend(clean);
            self.filter = self.filter.chars().take(80).collect();
            self.selected = 0;
        }
    }

    pub fn backspace(&mut self) {
        self.touched();
        if self.naming.is_some() {
            self.title.pop();
        } else {
            self.filter.pop();
            self.selected = 0;
        }
    }

    pub fn step(&mut self, delta: isize) {
        self.touched();
        let count = self.rows().len() as isize;
        if count > 0 && self.naming.is_none() {
            self.selected = (self.selected.min(count as usize - 1) as isize + delta).rem_euclid(count) as usize;
        }
    }

    /// Tab: the other list.
    pub fn switch(&mut self) {
        if self.naming.is_some() || matches!(self.mode, Mode::Complete | Mode::Quick | Mode::Annotate | Mode::Coprocess | Mode::Ai) {
            return;
        }
        self.touched();
        self.mode = match self.mode {
            Mode::Complete => Mode::Complete,
            Mode::Quick => Mode::Quick,
            Mode::Annotate => Mode::Annotate,
            Mode::Coprocess => Mode::Coprocess,
            Mode::Ai => Mode::Ai,
            Mode::History => Mode::Snippets,
            Mode::Snippets => Mode::Commands,
            Mode::Commands => Mode::History,
        };
        self.filter.clear();
        self.selected = 0;
    }

    /// Cmd+S: save as a snippet, after asking for a title. In the history
    /// that is the entry chosen; among the snippets, the text selected in
    /// the terminal.
    pub fn save(&mut self) {
        self.touched();
        let text = match self.mode {
            Mode::History | Mode::Commands => self.chosen().map(|(_, text)| text),
            Mode::Snippets => self.selection.clone(),
            Mode::Complete | Mode::Quick | Mode::Annotate | Mode::Coprocess | Mode::Ai => None,
        };
        match text {
            Some(text) => {
                self.naming = Some(text);
                self.title.clear();
            }
            None if self.mode == Mode::Snippets => self.note = "Select text in the terminal first, or add one in Settings \u{2192} Snippets.",
            None => {}
        }
    }

    /// Whether the title being typed is one already in use.
    pub fn replaces(&self) -> bool {
        let title = clean_title(&self.title);
        self.naming.is_some() && !matches!(self.mode, Mode::Annotate | Mode::Coprocess | Mode::Ai) && self.snippets.iter().any(|s| s.title == title)
    }

    /// Esc. Returns whether the panel should close.
    pub fn cancel(&mut self) -> bool {
        self.touched();
        if matches!(self.mode, Mode::Annotate | Mode::Coprocess | Mode::Ai) {
            return true;
        }
        if self.naming.take().is_some() {
            return false;
        }
        if !self.filter.is_empty() {
            self.filter.clear();
            self.selected = 0;
            return false;
        }
        true
    }

    /// Return.
    pub fn accept(&mut self) -> Option<Request> {
        self.touched();
        if self.mode == Mode::Annotate {
            return Some(Request::Annotate(crate::term::clean_note(&self.title)));
        }
        if self.mode == Mode::Ai {
            let asked = self.title.trim();
            if self.busy || asked.is_empty() {
                return None;
            }
            // The answer to what is in the field is typed (not run); a
            // changed question is asked again.
            return Some(match &self.answer {
                Some((command, _)) if self.asked == asked => Request::Type(command.clone()),
                _ => Request::AskAi(asked.to_string()),
            });
        }
        if self.mode == Mode::Coprocess {
            let command = self.title.trim();
            return (!command.is_empty()).then(|| Request::Coprocess(command.to_string()));
        }
        if let Some(text) = &self.naming {
            let title = clean_title(&self.title);
            if title.is_empty() {
                return None;
            }
            let snippet = Snippet { title, text: text.clone() };
            self.naming = None;
            return Some(Request::Save(snippet));
        }
        let mode = self.mode;
        self.chosen().map(|(_, text)| match mode {
            Mode::Complete => Request::Type(text),
            Mode::Quick => Request::Go(text),
            _ => Request::Paste(text),
        })
    }

    /// Cmd+Backspace: forget a history entry; delete a snippet, the second
    /// time it is pressed.
    pub fn delete(&mut self) -> Option<Request> {
        if self.naming.is_some() {
            self.title.clear();
            return None;
        }
        let (title, text) = self.chosen()?;
        match self.mode {
            Mode::History => Some(Request::Forget(text)),
            Mode::Commands => Some(Request::ForgetCommand(text)),
            Mode::Complete | Mode::Quick | Mode::Annotate | Mode::Coprocess | Mode::Ai => None,
            Mode::Snippets if self.deleting => {
                self.deleting = false;
                Some(Request::DeleteSnippet(title))
            }
            Mode::Snippets => {
                self.deleting = true;
                None
            }
        }
    }

    /// Take the lists as they are now (after a save or delete), keeping
    /// the place.
    pub fn refresh(&mut self, history: &History, book: &Book, commands: Vec<(String, String)>) {
        self.history = history.list.clone();
        self.snippets = book.list.clone();
        self.commands = commands;
        self.selected = self.selected.min(self.rows().len().saturating_sub(1));
    }

    fn footer(&self) -> &'static str {
        if !self.note.is_empty() {
            return self.note;
        }
        match (self.naming.is_some(), self.mode, self.deleting) {
            (_, Mode::Annotate, _) => "\u{21a9} Save Note (empty removes it)    esc Cancel",
            (_, Mode::Ai, _) if self.busy => "esc Cancel",
            (_, Mode::Ai, _) if self.answer.is_some() && self.asked == self.title.trim() => {
                "\u{21a9} Type It at the Prompt (Not Run)    edit to Ask Again    esc Cancel"
            }
            (_, Mode::Ai, _) => "\u{21a9} Ask    esc Cancel",
            (_, Mode::Coprocess, _) => "\u{21a9} Start    esc Cancel    \u{2325}\u{2318}R again stops it",
            (true, _, _) => "\u{21a9} Save Snippet    esc Back",
            (_, Mode::Snippets, true) => "\u{2318}\u{232b} again deletes this snippet for good",
            (_, Mode::History, _) => "\u{21a9} Paste    \u{2318}S Save as Snippet    \u{2318}\u{232b} Forget    \u{21e5} Snippets",
            (_, Mode::Complete, _) => "\u{21a9} Type the Rest    \u{2191}\u{2193} Choose    esc Cancel",
            (_, Mode::Quick, _) => "\u{21a9} Go    \u{2191}\u{2193} Choose    esc Cancel",
            (_, Mode::Commands, _) => "\u{21a9} Paste at the Prompt    \u{2318}S Save as Snippet    \u{2318}\u{232b} Forget    \u{21e5} Paste History",
            (_, Mode::Snippets, _) => "\u{21a9} Paste    \u{2318}S New from Selection    \u{2318}\u{232b} Delete    \u{21e5} Commands",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub panel: Rect,
    count: usize,
    header: f32,
    field: f32,
    row_h: f32,
    scale: f32,
    /// Ask AI's answer: lines of the command and of why, each `line_h` tall.
    answer: Option<(usize, usize)>,
    line_h: f32,
    /// Between the field and the footer.
    body: f32,
}

/// `text` broken into lines no wider than `width`, at spaces where it can
/// be, else wherever it must.
pub fn wrap(text: &str, width: f32, measure: &mut dyn FnMut(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let joined = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if measure(&joined) <= width {
            line = joined;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        // A word too long for a line of its own is cut where it must be.
        for c in word.chars() {
            let mut longer = line.clone();
            longer.push(c);
            if !line.is_empty() && measure(&longer) > width {
                lines.push(std::mem::take(&mut line));
                longer = c.to_string();
            }
            line = longer;
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

impl Geometry {
    /// `measure` gives a text's width in the interface font, in pixels.
    pub fn new(width: f32, height: f32, panel: &Panel, scale: f32, measure: &mut dyn FnMut(&str) -> f32) -> Geometry {
        let row_h = (30.0 * scale).round();
        let line_h = (21.0 * scale).round();
        let header = (34.0 * scale).round();
        let footer = (30.0 * scale).round();
        let field = (40.0 * scale).round();
        let w = (620.0 * scale).round().min(width - 24.0 * scale).max(1.0);
        let most = (height * 0.8 - header - field - footer).max(row_h);
        let room = (most / row_h).floor().max(1.0) as usize;
        let (mut count, mut answer, mut body) = (0, None, 0.0);
        match (&panel.answer, panel.mode) {
            (Some((command, why)), Mode::Ai) => {
                // All of it, wrapped, as far as the window allows.
                let text_w = w - 2.0 * (14.0 * scale).round();
                let command_lines = wrap(&format!("$ {command}"), text_w, measure).len();
                let why_lines = if why.trim().is_empty() { 0 } else { wrap(why, text_w, measure).len() };
                let max_lines = ((most - row_h) / line_h).floor().max(2.0) as usize;
                let command_lines = command_lines.min(max_lines - 1).max(1);
                let why_lines = why_lines.min(max_lines - command_lines);
                answer = Some((command_lines, why_lines));
                let gap = if why_lines > 0 { (8.0 * scale).round() } else { 0.0 };
                body = row_h - line_h + (command_lines + why_lines) as f32 * line_h + gap;
            }
            _ => {
                let rows = if panel.naming.is_some() { 1 } else { panel.rows().len().max(1) };
                count = rows.min(room);
                body = count as f32 * row_h;
            }
        }
        let h = header + field + body + footer;
        let rect = Rect { x: ((width - w) / 2.0).round(), y: (height * 0.14).round(), w, h };
        Geometry { panel: rect, count, header, field, row_h, scale, answer, line_h, body }
    }

    /// Where Ask AI's command is: the part a click takes.
    fn command_rect(&self) -> Option<Rect> {
        let (command_lines, _) = self.answer?;
        let top = self.panel.y + self.header + self.field;
        Some(Rect { x: self.panel.x, y: top, w: self.panel.w, h: (self.row_h - self.line_h) / 2.0 + command_lines as f32 * self.line_h })
    }

    fn first(&self, selected: usize) -> usize {
        (selected + 1).saturating_sub(self.count)
    }

    fn row(&self, slot: usize) -> Rect {
        Rect {
            x: self.panel.x,
            y: self.panel.y + self.header + self.field + slot as f32 * self.row_h,
            w: self.panel.w,
            h: self.row_h,
        }
    }

    /// The row under a point.
    pub fn hit(&self, x: f32, y: f32, panel: &Panel) -> Option<usize> {
        if panel.mode == Mode::Ai {
            // The suggested command.
            return self.command_rect().is_some_and(|r| r.contains(x, y)).then_some(0);
        }
        if panel.naming.is_some() {
            return None;
        }
        let slot = (0..self.count).find(|slot| self.row(*slot).contains(x, y))?;
        Some(slot + self.first(panel.selected)).filter(|i| *i < panel.rows().len())
    }
}

pub fn draw(gpu: &mut Gpu, out: &mut Vec<Inst>, geo: &Geometry, panel: &Panel, caret: bool) {
    let t = gpu.config.theme.clone();
    let s = geo.scale;
    let line = s.round().max(1.0);
    let bg = t.tab_bar();
    let dim = theme::rgba(t.tab_inactive_fg(), 1.0);
    let fg = theme::rgba(t.fg, 1.0);
    let pad = (14.0 * s).round();
    let rect = geo.panel;
    let naming = panel.naming.is_some();

    gpu.rect(out, rect.grow(line), theme::rgba(t.divider(), 1.0));
    gpu.rect(out, rect, theme::rgba(bg, 1.0));
    let title = match (naming, panel.mode) {
        (_, Mode::Annotate) => "Annotate",
        (_, Mode::Coprocess) => "Run Coprocess",
        (_, Mode::Ai) => "Ask AI",
        (true, _) => "New Snippet",
        (_, Mode::History) => "Paste History",
        (_, Mode::Commands) => "Command History",
        (_, Mode::Complete) => "Autocomplete",
        (_, Mode::Quick) => "Open Quickly",
        (_, Mode::Snippets) => "Snippets",
    };
    gpu.ui_text(out, title, rect.x + pad, rect.y + geo.header / 2.0, rect.w - 2.0 * pad, dim);
    gpu.rect(out, Rect { y: rect.y + geo.header - line, h: line, ..rect }, theme::rgba(t.divider(), 1.0));

    // The field: the filter, or the title being given.
    let field = Rect { x: rect.x + pad, y: rect.y + geo.header + (6.0 * s).round(), w: rect.w - 2.0 * pad, h: geo.field - (12.0 * s).round() };
    gpu.rect(out, field.grow(line), theme::rgba(t.accent(), 1.0));
    gpu.rect(out, field, theme::rgba(t.bg, 1.0));
    let inset = (8.0 * s).round();
    let center = field.y + field.h / 2.0;
    let (typed, hint) = match (naming, panel.mode) {
        (_, Mode::Annotate) => (&panel.title, "Note"),
        (_, Mode::Coprocess) => (&panel.title, "Command"),
        (_, Mode::Ai) => (&panel.title, "Describe what you want to do next"),
        (true, _) => (&panel.title, "Title"),
        _ => (&panel.filter, "Type to filter"),
    };
    let note = if panel.replaces() { "replaces" } else { "" };
    let note_w = gpu.ui_text_width(note);
    gpu.ui_text(out, note, field.x + field.w - inset - note_w, center, note_w + 1.0, dim);
    let room = (field.w - 3.0 * inset - note_w).max(0.0);
    let drawn = if typed.is_empty() {
        gpu.ui_text(out, hint, field.x + inset, center, room, dim);
        0.0
    } else {
        gpu.ui_text(out, typed, field.x + inset, center, room, fg)
    };
    if caret {
        let h = (16.0 * s).round();
        gpu.rect(out, Rect { x: field.x + inset + drawn + line, y: (center - h / 2.0).round(), w: line, h }, fg);
    }

    let rows = panel.rows();
    if let (Mode::Ai, Some((command, why))) = (panel.mode, &panel.answer) {
        // The command suggested, as it would be typed, and why.
        let fresh = panel.asked == panel.title.trim();
        let (command_lines, why_lines) = geo.answer.unwrap_or((1, 0));
        let text_w = rect.w - 2.0 * pad;
        let measure = &mut |text: &str| gpu.ui_text_width(text);
        let mut command = wrap(&format!("$ {command}"), text_w, measure);
        let mut why = if why.trim().is_empty() { Vec::new() } else { wrap(why, text_w, measure) };
        // More than fits: the last line shown ends in an ellipsis.
        let clip = |lines: &mut Vec<String>, keep: usize| {
            if lines.len() > keep && keep > 0 {
                let rest = lines.split_off(keep).join(" ");
                lines[keep - 1] = format!("{} {rest}", lines[keep - 1]);
            }
            lines.truncate(keep);
        };
        clip(&mut command, command_lines);
        clip(&mut why, why_lines);
        let mut y = rect.y + geo.header + geo.field + (geo.row_h - geo.line_h) / 2.0 + geo.line_h / 2.0;
        for line in &command {
            gpu.ui_text(out, line, rect.x + pad, y, text_w, if fresh { fg } else { dim });
            y += geo.line_h;
        }
        y += (8.0 * s).round();
        for line in &why {
            gpu.ui_text(out, line, rect.x + pad, y, text_w, dim);
            y += geo.line_h;
        }
    } else if let Some(text) = &panel.naming {
        // What is being saved.
        let r = geo.row(0);
        gpu.ui_text(out, &preview(text), r.x + pad, r.y + r.h / 2.0, r.w - 2.0 * pad, dim);
    } else if rows.is_empty() {
        let r = geo.row(0);
        let empty = match (panel.mode, panel.filter.is_empty()) {
            (_, false) => "Nothing matches.",
            (Mode::History, _) => "Nothing copied or pasted in Zero yet.",
            (Mode::Commands, _) => "No commands yet. They are reported by shell integration.",
            (Mode::Complete, _) => "Nothing to suggest.",
            (Mode::Quick, _) => "Nothing open.",
            (Mode::Annotate | Mode::Coprocess | Mode::Ai, _) => "",
            (Mode::Snippets, _) => "No snippets yet: \u{2318}S saves the selected text as one.",
        };
        gpu.ui_text(out, empty, r.x + pad, r.y + r.h / 2.0, r.w - 2.0 * pad, dim);
    } else {
        let selected = panel.selected.min(rows.len() - 1);
        let first = geo.first(selected);
        for slot in 0..geo.count {
            let index = first + slot;
            let Some((main, note, _)) = rows.get(index) else { break };
            let r = geo.row(slot);
            let center = r.y + r.h / 2.0;
            if index == selected {
                let tint = if panel.deleting { t.ansi[1] } else { t.accent() };
                gpu.rect(out, r, theme::rgba(mix(bg, tint, 0.45), 1.0));
            }
            // The note keeps to the right third; the text has the rest.
            let note_w = gpu.ui_text_width(note).min(r.w * if panel.mode == Mode::History { 0.3 } else { 0.55 });
            let note_x = r.x + r.w - pad - note_w;
            gpu.ui_text(out, note, note_x, center, note_w + 1.0, dim);
            gpu.ui_text(out, main, r.x + pad, center, (note_x - 2.0 * pad - r.x).max(0.0), fg);
        }
    }

    let footer_y = rect.y + geo.header + geo.field + geo.body;
    gpu.rect(out, Rect { y: footer_y, h: line, ..rect }, theme::rgba(t.divider(), 1.0));
    let center = footer_y + (rect.y + rect.h - footer_y) / 2.0;
    gpu.ui_text(out, panel.footer(), rect.x + pad, center, rect.w - 2.0 * pad, dim);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(title: &str, text: &str) -> Snippet {
        Snippet { title: title.into(), text: text.into() }
    }

    #[test]
    fn snippets_round_trip() {
        let list = vec![
            snippet("Restart the app", "ssh prod\nsudo systemctl restart app\n"),
            snippet("One liner", "git log --oneline | head"),
            snippet("Odd", "[snippet fake]\n\n| piped\n  indented"),
        ];
        let text = serialize(&list);
        assert!(text.contains("[snippet Restart the app]\n| ssh prod\n| sudo systemctl restart app\n|\n"), "{text}");
        assert_eq!(parse(&text), list);

        // Written by hand, with damage: what can be read is.
        let text = "junk\n| stray\n[snippet  A] ]\n[snippet A]\n|one\n| two\r\nnot a line\n|\n[snippet Empty]\n[snippet B]\n|  kept spaces\n";
        assert_eq!(parse(text), vec![snippet("A", "one\ntwo\n"), snippet("B", " kept spaces")]);
        assert_eq!(clean_title("  [a]\nb  "), "ab");
    }

    #[test]
    fn history_keeps_the_newest_once() {
        let mut history = History::default();
        for n in 0..25 {
            history.remember(&format!("text {n}"));
        }
        assert_eq!(history.list.len(), MAX_HISTORY);
        assert_eq!(history.list[0], "text 24");
        history.remember("text 10");
        assert_eq!((history.list[0].as_str(), history.list.len()), ("text 10", MAX_HISTORY));
        assert_eq!(history.list.iter().filter(|t| *t == "text 10").count(), 1);
        // Blanks and enormous texts are not worth keeping.
        history.remember("  \n");
        history.remember(&"x".repeat(MAX_TEXT + 1));
        assert_eq!(history.list[0], "text 10");
        history.forget("text 10");
        assert_eq!(history.list[0], "text 24");
    }

    #[test]
    fn panel_filters_pastes_and_saves() {
        let mut history = History::default();
        history.remember("ls -la\n");
        history.remember("first line\nsecond line");
        history.remember("kubectl get pods");
        let book = Book { list: vec![snippet("Pods", "kubectl get pods\n"), snippet("Logs", "tail -f app.log")], path: None };
        let mut panel = Panel::new(Mode::History, &history, &book, Some("selected text".into()));
        let rows = panel.rows();
        assert_eq!(rows[0].0, "kubectl get pods");
        assert_eq!((rows[1].0.as_str(), rows[1].1.as_str()), ("first line \u{23ce} second line", "2 lines"));
        assert_eq!(rows[2].1, "6 chars, runs");

        panel.push("LINE");
        assert_eq!(panel.rows().len(), 1);
        assert_eq!(panel.accept(), Some(Request::Paste("first line\nsecond line".into())));
        // Esc clears the filter before it closes the panel.
        assert!(!panel.cancel());
        assert!(panel.cancel());
        panel.step(-1);
        assert_eq!(panel.accept(), Some(Request::Paste("ls -la\n".into())));
        assert_eq!(panel.delete(), Some(Request::Forget("ls -la\n".into())));

        // A history entry becomes a snippet once it has a title.
        panel.save();
        assert!(panel.naming.is_some());
        assert_eq!(panel.accept(), None);
        panel.push("Lo[gs]\n");
        assert!(panel.replaces());
        panel.backspace();
        panel.push("s 2");
        assert_eq!(panel.accept(), Some(Request::Save(snippet("Logs 2", "ls -la\n"))));
        assert!(panel.naming.is_none());

        // Commands: pasted without running, forgotten, saved as snippets.
        panel.switch();
        panel.switch();
        assert_eq!(panel.mode, Mode::Commands);
        assert_eq!(panel.accept(), None);
        panel.commands = vec![("make test".into(), "\u{2713}  14:02".into()), ("git push\n  --force".into(), "\u{2717} 1".into())];
        panel.push("PUSH");
        assert_eq!(panel.rows(), vec![("git push \u{23ce}   --force".to_string(), "\u{2717} 1".to_string(), "git push\n  --force")]);
        assert_eq!(panel.accept(), Some(Request::Paste("git push\n  --force".into())));
        assert_eq!(panel.delete(), Some(Request::ForgetCommand("git push\n  --force".into())));
        panel.save();
        panel.push("Force push");
        assert_eq!(panel.accept(), Some(Request::Save(snippet("Force push", "git push\n  --force"))));
        panel.switch();
        assert_eq!(panel.mode, Mode::History);

        // Autocomplete: Return types what is left of the word; Tab stays.
        let mut complete = Panel::new(Mode::Complete, &history, &book, None);
        complete.completions = vec![("src/main.rs".into(), "on screen".into(), "c/main.rs".into()), ("src/render.rs".into(), "on screen".into(), "c/render.rs".into())];
        complete.switch();
        assert_eq!(complete.mode, Mode::Complete);
        complete.push("rend");
        assert_eq!(complete.accept(), Some(Request::Type("c/render.rs".into())));
        assert_eq!(complete.delete(), None);
        complete.save();
        assert!(complete.naming.is_none());

        // The other list: found by title or by text, deleted on the
        // second asking, made from the terminal's selection.
        panel.switch();
        assert_eq!(panel.mode, Mode::Snippets);
        panel.push("tail");
        assert_eq!(panel.rows()[0].0, "Logs");
        assert_eq!(panel.accept(), Some(Request::Paste("tail -f app.log".into())));
        assert_eq!(panel.delete(), None);
        assert_eq!(panel.delete(), Some(Request::DeleteSnippet("Logs".into())));
        panel.save();
        panel.push("From screen");
        assert_eq!(panel.accept(), Some(Request::Save(snippet("From screen", "selected text"))));
        let mut bare = Panel::new(Mode::Snippets, &history, &Book::default(), None);
        bare.save();
        assert!(bare.naming.is_none() && !bare.note.is_empty());
        assert_eq!(bare.accept(), None);

        let geo = Geometry::new(2000.0, 1200.0, &panel, 2.0, &mut |t| t.len() as f32 * 14.0);
        let row = geo.row(0);
        assert_eq!(geo.hit(row.x + 5.0, row.y + 5.0, &panel), Some(0));
        assert_eq!(geo.hit(row.x + 5.0, row.y - 5.0, &panel), None);
    }

    #[test]
    fn open_quickly_matches_every_word() {
        let mut panel = Panel::new(Mode::Quick, &History::default(), &Book::default(), None);
        let place = |name: &str, note: &str, key: &str| (name.to_string(), note.to_string(), key.to_string());
        panel.places = vec![
            place("zsh", "~/src/zero \u{b7} cargo \u{b7} tab 1", "pane:1.1"),
            place("logs", "~/var/log \u{b7} tail \u{b7} window 2 tab 1", "pane:2.4"),
            place("vim zero", "~/src/zero \u{b7} vim \u{b7} tab 2", "pane:1.2"),
            place("New tab: Production", "profile", "profile:2"),
            place("Restore: Work", "2 windows, 3 tabs", "arrangement:Work"),
        ];
        let keys = |panel: &Panel| panel.rows().into_iter().map(|(_, _, key)| key.to_string()).collect::<Vec<_>>();
        assert_eq!(keys(&panel).len(), 5);
        panel.push("zero");
        // The name matching comes first.
        assert_eq!(keys(&panel), ["pane:1.2", "pane:1.1"]);
        panel.push(" cargo");
        assert_eq!(keys(&panel), ["pane:1.1"]);
        assert_eq!(panel.accept(), Some(Request::Go("pane:1.1".into())));
        panel.cancel();
        panel.push("PROD");
        assert_eq!(keys(&panel), ["profile:2"]);
        panel.switch();
        assert_eq!(panel.mode, Mode::Quick, "Tab stays in Open Quickly");
        panel.save();
        assert!(panel.naming.is_none());
        assert_eq!(panel.delete(), None);
        panel.cancel();
        panel.push("nothing like it");
        assert_eq!(panel.accept(), None);
    }
}
