//! Find: per-pane search state and the bar drawn in the pane's top-right
//! corner. Geometry and hit-testing live here, as for the tab bar.

use crate::layout::Rect;
use crate::render::{Gpu, Inst};
use crate::term::{Pos, Terminal};
use crate::theme::{self, mix};

/// Highlight colours for matches, as in iTerm2: yellow, with the current
/// match picked out in orange.
pub const MATCH_BG: theme::Rgb = [255, 225, 60];
pub const CURRENT_BG: theme::Rgb = [255, 150, 50];
pub const MATCH_FG: theme::Rgb = [0, 0, 0];

/// The pattern for a query, or `None` if there is nothing to search for.
/// Plain queries match literally. Case is ignored unless the query has an
/// uppercase letter (escapes like `\S` do not count).
pub fn compile(query: &str, regex: bool) -> Option<Result<regex::Regex, regex::Error>> {
    if query.is_empty() {
        return None;
    }
    let mut escaped = false;
    let exact = query.chars().any(|c| {
        let counts = c.is_uppercase() && !(regex && escaped);
        escaped = c == '\\' && !escaped;
        counts
    });
    let pattern = if regex { query.to_string() } else { regex::escape(query) };
    Some(regex::RegexBuilder::new(&pattern).case_insensitive(!exact).build())
}

#[derive(Default)]
pub struct Search {
    pub query: String,
    /// Treat the query as a regular expression.
    pub regex: bool,
    /// The query is not a valid regular expression.
    pub invalid: bool,
    /// Inclusive cell ranges, oldest first.
    pub matches: Vec<(Pos, Pos)>,
    pub current: Option<usize>,
    /// Whether typing goes to the find field rather than the terminal.
    pub focused: bool,
    /// The buffer or the query changed since `matches` was computed.
    dirty: bool,
    /// Scroll the current match into view on the next refresh.
    reveal: bool,
    /// Where the current match was, so it survives a recompute.
    anchor: Option<Pos>,
}

impl Search {
    pub fn open(regex: bool) -> Search {
        Search { focused: true, regex, ..Search::default() }
    }

    pub fn toggle_regex(&mut self) {
        self.regex = !self.regex;
        self.edited();
    }

    /// The terminal's contents changed.
    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn push(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.edited();
    }

    pub fn backspace(&mut self, word: bool) {
        if word {
            let kept = self.query.trim_end().trim_end_matches(|c: char| !c.is_whitespace()).len();
            self.query.truncate(kept);
        } else {
            self.query.pop();
        }
        self.edited();
    }

    fn edited(&mut self) {
        self.dirty = true;
        self.reveal = true;
    }

    /// Move to the next older (`-1`) or newer (`1`) match, wrapping around.
    pub fn step(&mut self, delta: isize) {
        let n = self.matches.len() as isize;
        if n == 0 {
            return;
        }
        let next = match self.current {
            Some(i) => (i as isize + delta).rem_euclid(n),
            None => n - 1,
        };
        self.current = Some(next as usize);
        self.anchor = Some(self.matches[next as usize].0);
        self.reveal = true;
    }

    pub fn current_match(&self) -> Option<(Pos, Pos)> {
        self.current.and_then(|i| self.matches.get(i).copied())
    }

    /// Bring `matches` up to date. Returns the match to scroll to and select,
    /// when the user has just moved to one.
    pub fn refresh(&mut self, term: &mut Terminal) -> Option<(Pos, Pos)> {
        if self.dirty {
            self.dirty = false;
            let pattern = compile(&self.query, self.regex);
            self.invalid = matches!(pattern, Some(Err(_)));
            self.matches = match pattern {
                Some(Ok(pattern)) => term.search(&pattern),
                _ => Vec::new(),
            };
            // Stay on the same match, or else the nearest one before it;
            // a fresh search starts from the newest match.
            self.current = match self.anchor {
                _ if self.matches.is_empty() => None,
                Some(anchor) => {
                    let after = self.matches.partition_point(|m| m.0 <= anchor);
                    Some(after.saturating_sub(1))
                }
                None => Some(self.matches.len() - 1),
            };
            self.anchor = self.current_match().map(|m| m.0);
        }
        if !std::mem::take(&mut self.reveal) {
            return None;
        }
        let found = self.current_match()?;
        term.reveal_line(found.0 .0);
        Some(found)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Field,
    Regex,
    Older,
    Newer,
    Close,
}

#[derive(Clone, Copy)]
pub struct Geometry {
    pub bar: Rect,
    scale: f32,
}

impl Geometry {
    /// The bar for a pane, or `None` if the pane is too small to hold one.
    pub fn new(pane: Rect, scale: f32) -> Option<Geometry> {
        let margin = (6.0 * scale).round();
        let w = (370.0 * scale).round().min(pane.w - 2.0 * margin);
        let h = (30.0 * scale).round();
        if w < 120.0 * scale || pane.h < h + 2.0 * margin {
            return None;
        }
        let bar = Rect { x: pane.x + pane.w - margin - w, y: pane.y + margin, w, h };
        Some(Geometry { bar, scale })
    }

    /// Buttons sit at the right edge: regex, older, newer, close.
    fn button(&self, from_right: usize) -> Rect {
        let w = (24.0 * self.scale).round();
        let pad = (4.0 * self.scale).round();
        Rect {
            x: self.bar.x + self.bar.w - pad - (from_right + 1) as f32 * w,
            y: self.bar.y + pad,
            w,
            h: self.bar.h - 2.0 * pad,
        }
    }

    fn field(&self) -> Rect {
        let pad = (4.0 * self.scale).round();
        let right = self.button(3).x - pad;
        Rect { x: self.bar.x + pad, y: self.bar.y + pad, w: right - self.bar.x - pad, h: self.bar.h - 2.0 * pad }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if !self.bar.contains(x, y) {
            return None;
        }
        Some(if self.button(0).contains(x, y) {
            Hit::Close
        } else if self.button(1).contains(x, y) {
            Hit::Newer
        } else if self.button(2).contains(x, y) {
            Hit::Older
        } else if self.button(3).contains(x, y) {
            Hit::Regex
        } else {
            Hit::Field
        })
    }
}

pub fn draw(
    gpu: &mut Gpu,
    out: &mut Vec<Inst>,
    geo: &Geometry,
    search: &Search,
    caret_on: bool,
    hover: Option<Hit>,
    // Text being composed with an input method, shown after the query.
    composing: &str,
) {
    let t = gpu.config.theme.clone();
    let s = geo.scale;
    let line = s.round().max(1.0);
    let bar_bg = t.tab_bar();
    let dim = t.tab_inactive_fg();
    let center_y = geo.bar.y + geo.bar.h / 2.0;

    // Border, then the bar itself.
    gpu.rect(out, geo.bar.grow(line), theme::rgba(t.divider(), 1.0));
    gpu.rect(out, geo.bar, theme::rgba(bar_bg, 1.0));

    let field = geo.field();
    let edge = if search.focused { t.accent() } else { t.divider() };
    gpu.rect(out, field, theme::rgba(edge, 1.0));
    gpu.rect(out, field.grow(-line), theme::rgba(t.bg, 1.0));

    // Match count on the right of the field.
    let inset = (7.0 * s).round();
    let count = match (search.query.is_empty(), search.current) {
        (true, _) => String::new(),
        _ if search.invalid => "Bad pattern".to_string(),
        (false, Some(i)) => format!("{} of {}", i + 1, search.matches.len()),
        (false, None) => "No matches".to_string(),
    };
    let count_w = gpu.ui_text_width(&count);
    let count_x = field.x + field.w - inset - count_w;
    let missing = !search.query.is_empty() && search.current.is_none();
    let count_color = if missing { t.ansi[1] } else { dim };
    gpu.ui_text(out, &count, count_x, center_y, count_w + 1.0, theme::rgba(count_color, 1.0));

    // The query, showing its tail when it is too long for the field.
    let text_x = field.x + inset;
    let room = (count_x - inset - text_x).max(0.0);
    if search.query.is_empty() && !search.focused {
        gpu.ui_text(out, if search.regex { "Find regex" } else { "Find" }, text_x, center_y, room, theme::rgba(dim, 1.0));
    }
    let query = format!("{}{composing}", search.query);
    let mut shown = query.as_str();
    while gpu.ui_text_width(shown) > room && !shown.is_empty() {
        let mut chars = shown.chars();
        chars.next();
        shown = chars.as_str();
    }
    let w = gpu.ui_text(out, shown, text_x, center_y, room + 1.0, theme::rgba(t.fg, 1.0));
    if !composing.is_empty() {
        // Underline the part that is not committed yet.
        let part = gpu.ui_text_width(composing).min(w);
        let under = Rect { x: (text_x + w - part).round(), y: (center_y + 9.0 * s).round(), w: part, h: line };
        gpu.rect(out, under, theme::rgba(t.fg, 1.0));
    }
    if search.focused && caret_on {
        let h = (16.0 * s).round();
        let caret = Rect { x: (text_x + w).round(), y: (center_y - h / 2.0).round(), w: line, h };
        gpu.rect(out, caret, theme::rgba(t.fg, 1.0));
    }

    for (i, (glyph, hit)) in [("×", Hit::Close), ("↓", Hit::Newer), ("↑", Hit::Older)].into_iter().enumerate() {
        let r = geo.button(i);
        if hover == Some(hit) {
            gpu.rect(out, r, theme::rgba(mix(bar_bg, t.fg, 0.18), 1.0));
        }
        let w = gpu.ui_text_width(glyph);
        let enabled = hit == Hit::Close || !search.matches.is_empty();
        let color = if enabled { t.fg } else { mix(dim, bar_bg, 0.5) };
        gpu.ui_text(out, glyph, r.x + (r.w - w) / 2.0, center_y, r.w, theme::rgba(color, 1.0));
    }

    // The regex toggle: filled while on.
    let r = geo.button(3);
    let label = ".*";
    let w = gpu.ui_text_width(label);
    let color = if search.regex {
        gpu.rect(out, r, theme::rgba(t.accent(), 1.0));
        t.bg
    } else {
        if hover == Some(Hit::Regex) {
            gpu.rect(out, r, theme::rgba(mix(bar_bg, t.fg, 0.18), 1.0));
        }
        dim
    };
    gpu.ui_text(out, label, r.x + (r.w - w) / 2.0, center_y, r.w, theme::rgba(color, 1.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_and_keeps_its_place() {
        let mut term = Terminal::new(20, 4);
        for i in 0..10 {
            term.feed(format!("item {i} foo\r\n").as_bytes());
        }
        let mut search = Search::open(false);
        search.push("foo");
        // A new search lands on the newest match, which is already visible.
        let found = search.refresh(&mut term).unwrap();
        assert_eq!(search.matches.len(), 10);
        assert_eq!(search.current, Some(9));
        assert_eq!(found.0 .1, 7);
        assert_eq!(term.display_offset, 0);

        // Stepping back far enough scrolls history into view.
        for _ in 0..6 {
            search.step(-1);
        }
        let found = search.refresh(&mut term).unwrap();
        assert_eq!(search.current, Some(3));
        assert!(term.display_offset > 0);
        let top = term.top_id();
        assert!((top..top + 4).contains(&found.0 .0));

        // New output neither moves the current match nor scrolls the view.
        let offset = term.display_offset;
        term.feed(b"another foo\r\n");
        search.invalidate();
        assert_eq!(search.refresh(&mut term), None);
        assert_eq!(search.matches.len(), 11);
        assert_eq!(search.current, Some(3));
        assert_eq!(term.display_offset, offset + 1);

        // Wrapping, and a query with no matches.
        search.step(-4);
        assert_eq!(search.current, Some(10));
        search.push("zzz");
        assert_eq!(search.refresh(&mut term), None);
        assert_eq!(search.current, None);
        search.backspace(true);
        assert_eq!(search.query, "");

        // Regex mode, including a pattern that is not finished yet.
        search.push("item [0-3] f");
        search.toggle_regex();
        search.refresh(&mut term);
        assert_eq!((search.matches.len(), search.invalid), (4, false));
        search.push("(");
        search.refresh(&mut term);
        assert_eq!((search.matches.len(), search.invalid), (0, true));
        search.toggle_regex();
        search.refresh(&mut term);
        assert!(!search.invalid);
    }

    #[test]
    fn hit_testing() {
        let pane = Rect { x: 100.0, y: 50.0, w: 1000.0, h: 600.0 };
        let geo = Geometry::new(pane, 2.0).unwrap();
        assert_eq!(geo.bar, Rect { x: 348.0, y: 62.0, w: 740.0, h: 60.0 });
        assert_eq!(geo.hit(200.0, 80.0), None);
        assert_eq!(geo.hit(500.0, 90.0), Some(Hit::Field));
        assert_eq!(geo.hit(1070.0, 90.0), Some(Hit::Close));
        assert_eq!(geo.hit(1020.0, 90.0), Some(Hit::Newer));
        assert_eq!(geo.hit(970.0, 90.0), Some(Hit::Older));
        assert_eq!(geo.hit(900.0, 90.0), Some(Hit::Regex));
        assert!(Geometry::new(Rect { w: 150.0, ..pane }, 2.0).is_none());
    }
}
