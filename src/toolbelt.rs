//! The toolbelt (Cmd+Shift+B): a column down the window's right side with
//! the focused pane's running jobs and annotations, and the directories and
//! commands of the command history. A click on a note scrolls to it; one on
//! a directory or command types it at the prompt, without running it.

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::theme::{self, mix};

/// How wide the toolbelt is, in points, and the most of the window it takes.
pub const WIDTH_PT: f32 = 280.0;
const MOST: f32 = 0.45;

/// One entry in a section.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A process in the focused pane: its id and name.
    Job(u32, String),
    /// An annotation in the focused pane: where its line starts, and the
    /// note and the text it is on.
    Note { line: i64, text: String, quote: String },
    Dir(String),
    Command(String),
}

/// What the toolbelt shows.
#[derive(Clone, Debug, Default)]
pub struct Belt {
    pub jobs: Vec<(u32, String)>,
    pub notes: Vec<(i64, String, String)>,
    pub dirs: Vec<String>,
    pub commands: Vec<String>,
    /// The row under the pointer.
    pub hover: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Header(&'static str),
    /// What a section says when it has nothing.
    Empty(&'static str),
    Item(Item),
}

#[derive(Clone, Debug)]
pub struct Row {
    pub rect: Rect,
    pub kind: Kind,
}

/// How wide the toolbelt is in a window this wide.
pub fn width(window: f32, scale: f32) -> f32 {
    (WIDTH_PT * scale).round().min((window * MOST).round()).max(0.0)
}

/// The first `most` distinct values of a list that is newest first.
pub fn recent<'a>(values: impl Iterator<Item = &'a str>, most: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !value.trim().is_empty() && !out.iter().any(|v| v == value) {
            out.push(value.to_string());
            if out.len() == most {
                break;
            }
        }
    }
    out
}

impl Belt {
    /// The rows, top to bottom, as many as fit in `rect`.
    pub fn rows(&self, rect: Rect, scale: f32) -> Vec<Row> {
        let header_h = (30.0 * scale).round();
        let row_h = (24.0 * scale).round();
        let sections: [(&'static str, &'static str, usize, Vec<Item>); 4] = [
            ("JOBS", "Nothing running.", 6, self.jobs.iter().map(|(pid, name)| Item::Job(*pid, name.clone())).collect()),
            (
                "NOTES",
                "No annotations. \u{2325}\u{2318}A notes the selection.",
                8,
                self.notes.iter().map(|(line, text, quote)| Item::Note { line: *line, text: text.clone(), quote: quote.clone() }).collect(),
            ),
            ("RECENT DIRECTORIES", "None yet.", 8, self.dirs.iter().map(|d| Item::Dir(d.clone())).collect()),
            ("RECENT COMMANDS", "None yet.", usize::MAX, self.commands.iter().map(|c| Item::Command(c.clone())).collect()),
        ];
        let mut out = Vec::new();
        let mut y = rect.y + (6.0 * scale).round();
        let bottom = rect.y + rect.h;
        let mut put = |kind: Kind, h: f32, y: &mut f32| {
            if *y + h > bottom {
                return false;
            }
            out.push(Row { rect: Rect { x: rect.x, y: *y, w: rect.w, h }, kind });
            *y += h;
            true
        };
        for (title, empty, most, items) in sections {
            if !put(Kind::Header(title), header_h, &mut y) {
                break;
            }
            if items.is_empty() {
                put(Kind::Empty(empty), row_h, &mut y);
            }
            for item in items.into_iter().take(most) {
                if !put(Kind::Item(item), row_h, &mut y) {
                    break;
                }
            }
        }
        out
    }
}

/// The row under a point, by index.
pub fn hit(rows: &[Row], x: f32, y: f32) -> Option<usize> {
    rows.iter().position(|row| matches!(row.kind, Kind::Item(_)) && row.rect.contains(x, y))
}

pub fn draw(gpu: &mut Gpu, out: &mut Vec<Inst>, rect: Rect, rows: &[Row], hover: Option<usize>) {
    let t = gpu.config.theme.clone();
    let s = gpu.scale;
    let line = s.round().max(1.0);
    let pad = (12.0 * s).round();
    let fg = theme::rgba(t.fg, 1.0);
    let dim = theme::rgba(t.tab_inactive_fg(), 1.0);
    let home = std::env::var("HOME").unwrap_or_default();
    let short = |dir: &str| match dir.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => dir.to_string(),
    };
    gpu.rect(out, rect, theme::rgba(t.tab_bar(), 1.0));
    gpu.rect(out, Rect { w: line, ..rect }, theme::rgba(t.divider(), 1.0));
    for (index, row) in rows.iter().enumerate() {
        let r = row.rect;
        let (x, w, center) = (r.x + pad, r.w - 2.0 * pad, r.y + r.h / 2.0);
        match &row.kind {
            Kind::Header(title) => {
                gpu.ui_text(out, title, x, center + (3.0 * s).round(), w, theme::rgba(t.accent(), 1.0));
            }
            Kind::Empty(text) => {
                gpu.ui_text(out, text, x, center, w, dim);
            }
            Kind::Item(item) => {
                if hover == Some(index) {
                    let lit = mix(t.tab_bar(), t.fg, 0.12);
                    gpu.rect(out, Rect { x: r.x + line, w: r.w - line, ..r }, theme::rgba(lit, 1.0));
                }
                let (main, note) = match item {
                    Item::Job(pid, name) => (name.clone(), pid.to_string()),
                    Item::Note { text, quote, .. } => (text.clone(), format!("\u{201c}{quote}\u{201d}")),
                    Item::Dir(dir) => (short(dir), String::new()),
                    Item::Command(command) => (command.clone(), String::new()),
                };
                let note_w = if note.is_empty() { 0.0 } else { (gpu.ui_text_width(&note) + 1.0).min(w * 0.45) };
                let gap = if note.is_empty() { 0.0 } else { pad / 2.0 };
                gpu.ui_text(out, &main, x, center, (w - note_w - gap).max(0.0), fg);
                if !note.is_empty() {
                    gpu.ui_text(out, &note, x + w - note_w, center, note_w, dim);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lays_out_what_fits() {
        let belt = Belt {
            jobs: vec![(42, "vim".into())],
            notes: Vec::new(),
            dirs: vec!["/tmp".into()],
            commands: (0..50).map(|i| format!("cmd {i}")).collect(),
            hover: None,
        };
        let rect = Rect { x: 700.0, y: 30.0, w: 280.0, h: 400.0 };
        let rows = belt.rows(rect, 1.0);
        let kinds: Vec<&Kind> = rows.iter().map(|r| &r.kind).collect();
        assert_eq!(kinds[0], &Kind::Header("JOBS"));
        assert_eq!(kinds[1], &Kind::Item(Item::Job(42, "vim".into())));
        assert_eq!(kinds[2], &Kind::Header("NOTES"));
        assert!(matches!(kinds[3], Kind::Empty(_)));
        assert!(rows.iter().all(|r| r.rect.y + r.rect.h <= rect.y + rect.h));
        let last = rows.last().unwrap();
        assert!(matches!(&last.kind, Kind::Item(Item::Command(_))));
        // A click finds items, not headers.
        let job = &rows[1].rect;
        assert_eq!(hit(&rows, job.x + 5.0, job.y + 5.0), Some(1));
        assert_eq!(hit(&rows, rows[0].rect.x + 5.0, rows[0].rect.y + 5.0), None);

        assert_eq!(recent(["a", "b", "a", "", "c"].into_iter(), 10), ["a", "b", "c"]);
        assert_eq!(recent(["a", "b", "c"].into_iter(), 2), ["a", "b"]);
        assert_eq!(width(2000.0, 2.0), 560.0);
        assert_eq!(width(600.0, 2.0), 270.0);
    }
}
