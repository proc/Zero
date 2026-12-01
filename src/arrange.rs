//! Window arrangements: every window's place and size, its tabs, their
//! splits, and each pane's profile and directory, saved under a name and
//! opened again later (Cmd+Shift+S and Cmd+Shift+R).
//!
//! They are kept in `arrangements`, beside the config file, as plain text:
//!
//! ```text
//! [arrangement Work]
//! window 120 80 2000 1280
//! tab active
//! split side 0.5
//! pane focus /Users/me/src/zero Default
//! pane - /Users/me Default
//! ```
//!
//! A `split` is followed by its two halves, so the lines need no nesting.
//! What is saved is the layout, not the programs: restoring starts each
//! pane's profile afresh in the saved directory.

use std::path::PathBuf;

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// Limits on what is read from the file.
const MAX_ARRANGEMENTS: usize = 64;
const MAX_WINDOWS: usize = 16;
const MAX_TABS: usize = 32;
const MAX_PANES: usize = 32;
pub const MAX_NAME: usize = 48;

#[derive(Clone, PartialEq, Debug)]
pub enum Tree {
    Pane {
        profile: String,
        dir: Option<String>,
        focus: bool,
        /// Session restoration only: the key of what the pane showed.
        saved: Option<String>,
    },
    /// `side` places `a` left of `b`; otherwise above it.
    Split { side: bool, ratio: f32, a: Box<Tree>, b: Box<Tree> },
}

impl Tree {
    pub fn panes(&self) -> usize {
        match self {
            Tree::Pane { .. } => 1,
            Tree::Split { a, b, .. } => a.panes() + b.panes(),
        }
    }
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Window {
    /// Outer position and inner size, in pixels.
    pub position: (i32, i32),
    pub size: (u32, u32),
    pub fullscreen: bool,
    pub tabs: Vec<Tree>,
    pub active: usize,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Arrangement {
    pub name: String,
    pub windows: Vec<Window>,
}

impl Arrangement {
    /// "2 windows, 5 tabs".
    pub fn summary(&self) -> String {
        let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
        let tabs = self.windows.iter().map(|w| w.tabs.len()).sum();
        let panes: usize = self.windows.iter().flat_map(|w| &w.tabs).map(Tree::panes).sum();
        let mut out = format!("{}, {}", count(self.windows.len(), "window"), count(tabs, "tab"));
        if panes > tabs {
            out.push_str(&format!(", {}", count(panes, "pane")));
        }
        out
    }
}

/// A name as it is stored: one line, no brackets, of bounded length.
pub fn clean_name(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control() && *c != '[' && *c != ']').collect();
    name.trim().chars().take(MAX_NAME).collect::<String>().trim().to_string()
}

/// Percent-encode what would break a space-separated field.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c == ' ' || c == '%' || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten();
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn write_tree(tree: &Tree, out: &mut String) {
    match tree {
        Tree::Pane { profile, dir, focus, saved } => {
            if let Some(key) = saved {
                out.push_str(&format!("content {}\n", encode(key)));
            }
            let dir = dir.as_deref().map_or("-".to_string(), encode);
            out.push_str(&format!("pane {} {dir} {profile}\n", if *focus { "focus" } else { "-" }));
        }
        Tree::Split { side, ratio, a, b } => {
            out.push_str(&format!("split {} {ratio}\n", if *side { "side" } else { "down" }));
            write_tree(a, out);
            write_tree(b, out);
        }
    }
}

pub fn serialize(list: &[Arrangement]) -> String {
    let mut out = String::from("# Window arrangements saved by Zero (Cmd+Shift+S).\n");
    for arrangement in list {
        out.push_str(&format!("\n[arrangement {}]\n", arrangement.name));
        for window in &arrangement.windows {
            let ((x, y), (w, h)) = (window.position, window.size);
            out.push_str(&format!("window {x} {y} {w} {h}{}\n", if window.fullscreen { " fullscreen" } else { "" }));
            for (i, tab) in window.tabs.iter().enumerate() {
                out.push_str(if i == window.active { "tab active\n" } else { "tab\n" });
                write_tree(tab, &mut out);
            }
        }
    }
    out
}

/// Read one tree from the lines; `budget` bounds how many panes it may have.
fn read_tree<'a>(lines: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>, budget: &mut usize) -> Option<Tree> {
    let mut line = *lines.peek()?;
    // A pane may be preceded by the key of its saved contents.
    let saved = line.strip_prefix("content ").map(|key| decode(key.trim()));
    if saved.is_some() {
        lines.next();
        line = *lines.peek()?;
    }
    let mut words = line.splitn(4, ' ');
    match words.next()? {
        "split" if saved.is_some() => None,
        "pane" => {
            lines.next();
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            let focus = words.next()? == "focus";
            let dir = Some(words.next()?).filter(|d| *d != "-").map(decode);
            Some(Tree::Pane { profile: words.next().unwrap_or("").trim().to_string(), dir, focus, saved })
        }
        "split" => {
            lines.next();
            let side = words.next()? == "side";
            let ratio = words.next()?.parse::<f32>().ok().filter(|r| r.is_finite())?.clamp(0.1, 0.9);
            let a = read_tree(lines, budget)?;
            let b = read_tree(lines, budget)?;
            Some(Tree::Split { side, ratio, a: Box::new(a), b: Box::new(b) })
        }
        _ => None,
    }
}

/// Parse the file. Anything malformed is skipped rather than fatal.
pub fn parse(text: &str) -> Vec<Arrangement> {
    let mut list: Vec<Arrangement> = Vec::new();
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).peekable();
    while let Some(line) = lines.next() {
        if let Some(name) = line.strip_prefix("[arrangement ").and_then(|l| l.strip_suffix(']')) {
            let name = clean_name(name);
            if !name.is_empty() && list.len() < MAX_ARRANGEMENTS {
                list.retain(|a| a.name != name);
                list.push(Arrangement { name, windows: Vec::new() });
            }
            continue;
        }
        let Some(arrangement) = list.last_mut() else { continue };
        let mut words = line.split(' ');
        match words.next() {
            Some("window") => {
                let mut number = || words.next().and_then(|w| w.parse::<i64>().ok());
                let (Some(x), Some(y), Some(w), Some(h)) = (number(), number(), number(), number()) else { continue };
                if arrangement.windows.len() < MAX_WINDOWS {
                    arrangement.windows.push(Window {
                        position: (x.clamp(-100_000, 100_000) as i32, y.clamp(-100_000, 100_000) as i32),
                        size: (w.clamp(1, 20_000) as u32, h.clamp(1, 20_000) as u32),
                        fullscreen: words.next() == Some("fullscreen"),
                        tabs: Vec::new(),
                        active: 0,
                    });
                }
            }
            Some("tab") => {
                let active = words.next() == Some("active");
                let mut budget = MAX_PANES;
                let tree = read_tree(&mut lines, &mut budget);
                let Some(window) = arrangement.windows.last_mut() else { continue };
                if let (Some(tree), true) = (tree, window.tabs.len() < MAX_TABS) {
                    if active {
                        window.active = window.tabs.len();
                    }
                    window.tabs.push(tree);
                }
            }
            _ => {}
        }
    }
    // Windows without tabs, and arrangements without windows, are nothing.
    for arrangement in &mut list {
        arrangement.windows.retain(|w| !w.tabs.is_empty());
    }
    list.retain(|a| !a.windows.is_empty());
    list
}

/// The saved arrangements, and the file they live in.
#[derive(Default)]
pub struct Book {
    pub list: Vec<Arrangement>,
    path: Option<PathBuf>,
}

impl Book {
    /// Load from `arrangements` beside the config file at `config`.
    pub fn load(config: Option<PathBuf>) -> Book {
        let path = config.map(|p| p.with_file_name("arrangements"));
        let text = path.as_ref().and_then(|p| {
            // (A sane size only: this is read at every launch.)
            let small = std::fs::metadata(p).ok()?.len() <= 4 << 20;
            small.then(|| std::fs::read_to_string(p).ok())?
        });
        Book { list: text.map(|t| parse(&t)).unwrap_or_default(), path }
    }

    pub fn get(&self, name: &str) -> Option<&Arrangement> {
        self.list.iter().find(|a| a.name == name)
    }

    /// Add an arrangement, in place of one with the same name.
    pub fn put(&mut self, arrangement: Arrangement) -> std::io::Result<()> {
        match self.list.iter_mut().find(|a| a.name == arrangement.name) {
            Some(old) => *old = arrangement,
            None => self.list.push(arrangement),
        }
        self.save()
    }

    pub fn remove(&mut self, name: &str) -> std::io::Result<()> {
        self.list.retain(|a| a.name != name);
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serialize(&self.list))
    }
}

// ---- the panel -------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Type a name to save the windows under.
    Save,
    /// Pick an arrangement to open.
    Restore,
}

/// What the panel asks the application to do.
#[derive(Clone, PartialEq, Debug)]
pub enum Request {
    Save(String),
    Restore(String),
    Delete(String),
}

/// The arrangements panel, while it is open.
pub struct Panel {
    pub mode: Mode,
    /// Names with their summaries.
    pub rows: Vec<(String, String)>,
    pub selected: usize,
    /// The name being typed (saving).
    pub name: String,
}

impl Panel {
    pub fn new(mode: Mode, book: &Book, last: &str) -> Panel {
        let rows: Vec<(String, String)> = book.list.iter().map(|a| (a.name.clone(), a.summary())).collect();
        let selected = rows.iter().position(|(name, _)| name == last).unwrap_or(0);
        let name = if last.is_empty() { "Default".to_string() } else { last.to_string() };
        Panel { mode, rows, selected, name }
    }

    /// Whether saving would replace an arrangement.
    pub fn replaces(&self) -> bool {
        let name = clean_name(&self.name);
        self.rows.iter().any(|(existing, _)| *existing == name)
    }

    pub fn push(&mut self, text: &str) {
        if self.mode == Mode::Save {
            self.name.extend(text.chars().filter(|c| !c.is_control() && *c != '[' && *c != ']'));
            self.name = self.name.chars().take(MAX_NAME).collect();
        }
    }

    pub fn backspace(&mut self) {
        self.name.pop();
    }

    /// Move the selection; when saving, the selected name is taken over.
    pub fn step(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let count = self.rows.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(count) as usize;
        if self.mode == Mode::Save {
            self.name = self.rows[self.selected].0.clone();
        }
    }

    /// What Return does.
    pub fn accept(&self) -> Option<Request> {
        match self.mode {
            Mode::Save => Some(clean_name(&self.name)).filter(|n| !n.is_empty()).map(Request::Save),
            Mode::Restore => self.rows.get(self.selected).map(|(name, _)| Request::Restore(name.clone())),
        }
    }

    /// What Cmd+Backspace does.
    pub fn delete(&self) -> Option<Request> {
        let (name, _) = self.rows.get(self.selected).filter(|_| self.mode == Mode::Restore)?;
        Some(Request::Delete(name.clone()))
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
}

impl Geometry {
    pub fn new(width: f32, height: f32, panel: &Panel, scale: f32) -> Geometry {
        let row_h = (30.0 * scale).round();
        let header = (34.0 * scale).round();
        let footer = (30.0 * scale).round();
        let field = if panel.mode == Mode::Save { (40.0 * scale).round() } else { 0.0 };
        let w = (460.0 * scale).round().min(width - 24.0 * scale).max(1.0);
        // At least one line: an empty list says so.
        let room = ((height * 0.8 - header - field - footer) / row_h).floor().max(1.0) as usize;
        let count = panel.rows.len().max(if panel.mode == Mode::Restore { 1 } else { 0 }).min(room);
        let h = header + field + count as f32 * row_h + footer;
        let rect = Rect { x: ((width - w) / 2.0).round(), y: (height * 0.14).round(), w, h };
        Geometry { panel: rect, count, header, field, row_h, scale }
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

    /// The arrangement under a point.
    pub fn hit(&self, x: f32, y: f32, panel: &Panel) -> Option<usize> {
        let slot = (0..self.count).find(|slot| self.row(*slot).contains(x, y))?;
        Some(slot + self.first(panel.selected)).filter(|i| *i < panel.rows.len())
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
    let saving = panel.mode == Mode::Save;

    gpu.rect(out, rect.grow(line), theme::rgba(t.divider(), 1.0));
    gpu.rect(out, rect, theme::rgba(bg, 1.0));
    let title = if saving { "Save Window Arrangement" } else { "Restore Window Arrangement" };
    gpu.ui_text(out, title, rect.x + pad, rect.y + geo.header / 2.0, rect.w - 2.0 * pad, dim);
    gpu.rect(out, Rect { y: rect.y + geo.header - line, h: line, ..rect }, theme::rgba(t.divider(), 1.0));

    if saving {
        // The name field.
        let field = Rect {
            x: rect.x + pad,
            y: rect.y + geo.header + (6.0 * s).round(),
            w: rect.w - 2.0 * pad,
            h: geo.field - (12.0 * s).round(),
        };
        gpu.rect(out, field.grow(line), theme::rgba(t.accent(), 1.0));
        gpu.rect(out, field, theme::rgba(t.bg, 1.0));
        let inset = (8.0 * s).round();
        let center = field.y + field.h / 2.0;
        let note = if panel.replaces() { "replaces" } else { "" };
        let note_w = gpu.ui_text_width(note);
        gpu.ui_text(out, note, field.x + field.w - inset - note_w, center, note_w + 1.0, dim);
        let room = (field.w - 3.0 * inset - note_w).max(0.0);
        let drawn = gpu.ui_text(out, &panel.name, field.x + inset, center, room, fg);
        if caret {
            let h = (16.0 * s).round();
            gpu.rect(out, Rect { x: field.x + inset + drawn + line, y: (center - h / 2.0).round(), w: line, h }, fg);
        }
    }

    let first = geo.first(panel.selected);
    if panel.rows.is_empty() && geo.count > 0 {
        let r = geo.row(0);
        gpu.ui_text(out, "Nothing saved yet: ⇧⌘S saves the open windows.", r.x + pad, r.y + r.h / 2.0, r.w - 2.0 * pad, dim);
    }
    for slot in 0..geo.count {
        let index = first + slot;
        let Some((name, summary)) = panel.rows.get(index) else { break };
        let r = geo.row(slot);
        let center = r.y + r.h / 2.0;
        // When saving, the list only shows which names are taken.
        let chosen = if saving { clean_name(&panel.name) == *name } else { index == panel.selected };
        if chosen {
            gpu.rect(out, r, theme::rgba(mix(bg, t.accent(), if saving { 0.2 } else { 0.45 }), 1.0));
        }
        let note_w = gpu.ui_text_width(summary);
        let note_x = r.x + r.w - pad - note_w;
        gpu.ui_text(out, summary, note_x, center, note_w + 1.0, dim);
        gpu.ui_text(out, name, r.x + pad, center, (note_x - 2.0 * pad - r.x).max(0.0), fg);
    }

    let footer_y = rect.y + geo.header + geo.field + geo.count as f32 * geo.row_h;
    gpu.rect(out, Rect { y: footer_y, h: line, ..rect }, theme::rgba(t.divider(), 1.0));
    let center = footer_y + (rect.y + rect.h - footer_y) / 2.0;
    let hint = if saving { "↩ Save    ↑↓ Reuse a Name    esc Cancel" } else { "↩ Open    ⌘⌫ Delete    esc Close" };
    gpu.ui_text(out, hint, rect.x + pad, center, rect.w - 2.0 * pad, dim);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(profile: &str, dir: Option<&str>, focus: bool) -> Tree {
        Tree::Pane { profile: profile.into(), dir: dir.map(String::from), focus, saved: None }
    }

    fn sample() -> Vec<Arrangement> {
        let split = Tree::Split {
            side: true,
            ratio: 0.3,
            a: Box::new(pane("Default", Some("/Users/me/src/my project"), false)),
            b: Box::new(Tree::Split {
                side: false,
                ratio: 0.5,
                a: Box::new(pane("Prod DB", Some("/tmp/100%/naïve"), true)),
                b: Box::new(pane("Default", None, false)),
            }),
        };
        vec![
            Arrangement {
                name: "Work".into(),
                windows: vec![
                    Window { position: (120, -80), size: (2000, 1280), fullscreen: false, tabs: vec![pane("Default", Some("/"), true), split], active: 1 },
                    Window { position: (0, 0), size: (800, 600), fullscreen: true, tabs: vec![pane("", None, true)], active: 0 },
                ],
            },
            Arrangement { name: "Solo".into(), windows: vec![Window { size: (640, 480), tabs: vec![pane("Default", None, true)], ..Window::default() }] },
        ]
    }

    #[test]
    fn round_trips() {
        let list = sample();
        let text = serialize(&list);
        assert!(text.contains("pane - /Users/me/src/my%20project Default\n"), "{text}");
        assert!(text.contains("pane focus /tmp/100%25/naïve Prod DB\n"), "{text}");
        assert_eq!(parse(&text), list);
        assert_eq!(list[0].summary(), "2 windows, 3 tabs, 5 panes");

        assert_eq!(list[1].summary(), "1 window, 1 tab");

        // A session's panes also say where their contents are kept.
        let keyed = |key: &str| Tree::Pane { profile: "Default".into(), dir: None, focus: false, saved: Some(key.into()) };
        let split = Tree::Split { side: false, ratio: 0.5, a: Box::new(keyed("a-1.0")), b: Box::new(pane("Default", None, true)) };
        let list = vec![Arrangement { name: "session".into(), windows: vec![Window { size: (9, 9), tabs: vec![split, keyed("a-1.2")], ..Window::default() }] }];
        let text = serialize(&list);
        assert!(text.contains("split down 0.5\ncontent a-1.0\npane - - Default\npane focus - Default\n"), "{text}");
        assert_eq!(parse(&text), list);
    }

    #[test]
    fn tolerates_damage() {
        let text = "junk\nwindow 1 2 3 4\n[arrangement  A] ]\n[arrangement A]\nwindow 0 0 100 100\ntab\nsplit side 0.5\npane - - P\n\
                    [arrangement B]\nwindow x 0 1 1\ntab\npane - - P\nwindow 0 0 99999999 5\ntab active\nsplit down 7\npane focus - P\npane - %2Fa%zz Q R\ntab\nnonsense\n\
                    [arrangement B]\nwindow 5 5 50 50\ntab\npane - - Last\n[arrangement Empty]\nwindow 0 0 1 1\n";
        let list = parse(text);
        // A's only tab ends mid-split, so A has nothing; the later B wins.
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "B");
        assert_eq!(list[0].windows.len(), 1);
        assert_eq!(list[0].windows[0].tabs, vec![pane("Last", None, false)]);

        // Numbers are clamped; odd escapes are kept as written.
        let list = parse("[arrangement C]\nwindow 0 0 99999999 5\ntab active\nsplit down 7\npane focus - P\npane - %2Fa%zz Q R\n");
        let window = &list[0].windows[0];
        assert_eq!(window.size, (20_000, 5));
        let Tree::Split { ratio, b, .. } = &window.tabs[0] else { panic!() };
        assert_eq!(*ratio, 0.9);
        assert_eq!(**b, pane("Q R", Some("/a%zz"), false));

        // A tab may not have endless panes.
        let mut text = String::from("[arrangement D]\nwindow 0 0 10 10\ntab\n");
        text.push_str(&"split side 0.5\npane - - P\n".repeat(100));
        text.push_str("pane - - P\n");
        assert!(parse(&text).is_empty());
        assert_eq!(clean_name("  [a]\nb  "), "ab");
    }

    #[test]
    fn panel_saves_and_picks() {
        let book = Book { list: sample(), path: None };
        let mut panel = Panel::new(Mode::Save, &book, "");
        assert_eq!(panel.name, "Default");
        assert!(!panel.replaces());
        for _ in 0..7 {
            panel.backspace();
        }
        panel.push("So[lo]\n");
        assert!(panel.replaces());
        assert_eq!(panel.accept(), Some(Request::Save("Solo".into())));
        assert_eq!(panel.delete(), None);
        panel.name.clear();
        assert_eq!(panel.accept(), None);
        panel.step(1);
        assert_eq!(panel.name, "Solo");

        let mut panel = Panel::new(Mode::Restore, &book, "Solo");
        assert_eq!(panel.accept(), Some(Request::Restore("Solo".into())));
        panel.step(1);
        assert_eq!(panel.accept(), Some(Request::Restore("Work".into())));
        assert_eq!(panel.delete(), Some(Request::Delete("Work".into())));
        panel.push("x");
        assert_eq!(panel.name, "Solo");

        let geo = Geometry::new(2000.0, 1200.0, &panel, 2.0);
        let row = geo.row(1);
        assert_eq!(geo.hit(row.x + 5.0, row.y + 5.0, &panel), Some(1));
        assert_eq!(geo.hit(row.x + 5.0, row.y + row.h + 5.0, &panel), None);
        let empty = Panel::new(Mode::Restore, &Book::default(), "");
        assert_eq!(empty.accept(), None);
        assert_eq!(Geometry::new(2000.0, 1200.0, &empty, 2.0).hit(1000.0, 250.0, &empty), None);
    }
}
