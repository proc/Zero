//! Copy mode: select text with the keyboard (Cmd+Shift+C).
//!
//! A cursor of its own moves over the screen and the history with vi's
//! keys; `v` or `V` starts a selection that the cursor then stretches, and
//! `y` copies it. Nothing typed reaches the program meanwhile.
//!
//! | Keys | |
//! |---|---|
//! | `h` `j` `k` `l`, arrows | Move |
//! | `w` `b` `e` | Next word, previous word, end of word |
//! | `0` `^` `$`, Home, End | Start of the line, its first character, its end |
//! | `g g`, `G` | First line of the history, last line |
//! | `H` `M` `L` | Top, middle, bottom of what is showing |
//! | Ctrl+B / Ctrl+F, Page Up / Down | A page up or down |
//! | Ctrl+U / Ctrl+D | Half a page |
//! | `v` or Space, `V` | Select characters, select whole lines |
//! | `o` | Move to the other end of the selection |
//! | `/` `?`, `n` `N` | Find; next and previous match |
//! | `y` or Return | Copy the selection and leave |
//! | Esc, `q` | Drop the selection; without one, leave |

use crate::term::{Pos, Terminal, WIDE, WIDE_CONT};

/// A key, as copy mode sees it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Input {
    Char(char),
    /// A letter typed with Control held.
    Ctrl(char),
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Enter,
    Escape,
}

/// What a key asks of the window, beyond moving the cursor.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    Stay,
    /// Copy the selection, then leave copy mode.
    Copy,
    Leave,
    /// Open the find bar.
    Find,
    /// Go to the next match (older, `-1`) or the previous one.
    FindStep(isize),
}

#[derive(Clone, PartialEq, Debug)]
pub struct CopyMode {
    pub cursor: Pos,
    /// Where the selection started, while there is one.
    pub anchor: Option<Pos>,
    /// The selection takes whole lines.
    pub lines: bool,
    /// The column vertical moves aim for, kept across short lines.
    want: usize,
    /// A `g` has been typed and waits for its second.
    pending: bool,
}

/// First and last lines the cursor may be on: all of the history, and the
/// screen down to its last line with anything on it (or the program's
/// cursor, if that is lower).
fn bounds(term: &Terminal) -> (i64, i64) {
    let first = term.total_pushed - term.scrollback.len() as i64;
    let screen = term.total_pushed..term.total_pushed + term.rows as i64;
    let used = screen.rev().find(|id| end_col(term, *id).is_some()).unwrap_or(term.total_pushed);
    (first, used.max(term.cursor_line()))
}

/// Column of the last place on a line the cursor may be: its last
/// character, the end of the row if the line wraps on, or where the
/// program's own cursor is. `None` for a blank line.
fn end_col(term: &Terminal, id: i64) -> Option<usize> {
    let row = term.line(id)?;
    let text = row.cells.iter().rposition(|c| c.c != ' ' || c.flags & (WIDE_CONT | crate::term::IMAGE) != 0);
    let wraps = (row.wrapped && !row.cells.is_empty()).then(|| row.cells.len() - 1);
    let cursor = (id == term.cursor_line() && true).then(|| term.x.min(row.cells.len().saturating_sub(1)));
    let last = text.max(wraps).max(cursor)?;
    // On a wide character's first cell, not its second.
    Some(if row.cells[last].flags & WIDE_CONT != 0 { last.saturating_sub(1) } else { last })
}

fn wrapped(term: &Terminal, id: i64) -> bool {
    term.line(id).is_some_and(|r| r.wrapped)
}

/// 0 for a blank, 1 for what words are made of, 2 for other punctuation.
fn class(term: &Terminal, pos: Pos) -> u8 {
    let Some(cell) = term.line(pos.0).and_then(|r| r.cells.get(pos.1)) else { return 0 };
    if cell.c == ' ' && cell.flags & WIDE_CONT == 0 {
        0
    } else if cell.c.is_alphanumeric() || cell.c == '_' || cell.flags & WIDE_CONT != 0 {
        1
    } else {
        2
    }
}

/// The cell after `pos` in reading order, and whether a line ended between
/// them. `None` at the very end.
fn next(term: &Terminal, pos: Pos) -> Option<(Pos, bool)> {
    let wide = term.line(pos.0).and_then(|r| r.cells.get(pos.1)).is_some_and(|c| c.flags & WIDE != 0);
    let col = pos.1 + 1 + wide as usize;
    if end_col(term, pos.0).is_some_and(|end| col <= end) {
        return Some(((pos.0, col), false));
    }
    (pos.0 < bounds(term).1).then(|| ((pos.0 + 1, 0), !wrapped(term, pos.0)))
}

/// The cell before `pos`, likewise.
fn previous(term: &Terminal, pos: Pos) -> Option<(Pos, bool)> {
    if pos.1 > 0 {
        let cont = term.line(pos.0).and_then(|r| r.cells.get(pos.1 - 1)).is_some_and(|c| c.flags & WIDE_CONT != 0);
        return Some(((pos.0, (pos.1 - 1).saturating_sub(cont as usize)), false));
    }
    (pos.0 > bounds(term).0).then(|| ((pos.0 - 1, end_col(term, pos.0 - 1).unwrap_or(0)), !wrapped(term, pos.0 - 1)))
}

impl CopyMode {
    /// Start where the program's cursor is, or at the bottom of what is
    /// showing if the view is scrolled back.
    pub fn new(term: &Terminal) -> CopyMode {
        let cursor = if term.display_offset == 0 {
            (term.cursor_line(), term.x.min(term.cols - 1))
        } else {
            (term.top_id() + term.rows as i64 - 1, 0)
        };
        let mut mode = CopyMode { cursor, anchor: None, lines: false, want: cursor.1, pending: false };
        mode.settle(term, false);
        mode
    }

    /// Keep the cursor on a line that exists and on a character of it.
    /// `keep` leaves the remembered column alone (vertical moves).
    fn settle(&mut self, term: &Terminal, keep: bool) {
        let (first, last) = bounds(term);
        self.cursor.0 = self.cursor.0.clamp(first, last);
        let wanted = if keep { self.want } else { self.cursor.1 };
        let mut col = wanted.min(end_col(term, self.cursor.0).unwrap_or(0));
        let cont = term.line(self.cursor.0).and_then(|r| r.cells.get(col)).is_some_and(|c| c.flags & WIDE_CONT != 0);
        if cont && col > 0 {
            col -= 1;
        }
        self.cursor.1 = col;
        if !keep {
            self.want = col;
        }
    }

    /// The selection as it stands: first and last cell, inclusive.
    pub fn selection(&self, term: &Terminal) -> Option<(Pos, Pos)> {
        let anchor = self.anchor?;
        let (start, mut end) = (anchor.min(self.cursor), anchor.max(self.cursor));
        if self.lines {
            return Some(((start.0, 0), (end.0, usize::MAX)));
        }
        if term.line(end.0).and_then(|r| r.cells.get(end.1)).is_some_and(|c| c.flags & WIDE != 0) {
            end.1 += 1;
        }
        Some((start, end))
    }

    /// Scroll the view so the cursor shows.
    pub fn reveal(&self, term: &mut Terminal) {
        let top = term.top_id();
        let line = self.cursor.0;
        if line < top {
            term.scroll_view(top - line);
        } else if line >= top + term.rows as i64 {
            term.scroll_view(-(line - (top + term.rows as i64 - 1)));
        }
    }

    /// Put the cursor on a cell (a search match), dropping the selection.
    pub fn jump(&mut self, term: &Terminal, pos: Pos) {
        self.cursor = pos;
        self.anchor = None;
        self.settle(term, false);
    }

    fn word_forward(&mut self, term: &Terminal) {
        let mut pos = self.cursor;
        let kind = class(term, pos);
        // Off this word (or run of punctuation), then over the blanks.
        let mut broke = false;
        while !broke && class(term, pos) == kind && kind != 0 {
            let Some((to, line)) = next(term, pos) else { break };
            (pos, broke) = (to, line);
        }
        while class(term, pos) == 0 {
            // A blank line is a stop of its own.
            if pos != self.cursor && pos.1 == 0 && end_col(term, pos.0).is_none() {
                break;
            }
            let Some((to, _)) = next(term, pos) else { break };
            pos = to;
        }
        self.cursor = pos;
    }

    fn word_back(&mut self, term: &Terminal) {
        let Some((mut pos, _)) = previous(term, self.cursor) else { return };
        while class(term, pos) == 0 {
            if pos.1 == 0 && end_col(term, pos.0).is_none() {
                break;
            }
            let Some((to, _)) = previous(term, pos) else { break };
            pos = to;
        }
        let kind = class(term, pos);
        while kind != 0 {
            match previous(term, pos) {
                Some((to, false)) if class(term, to) == kind => pos = to,
                _ => break,
            }
        }
        self.cursor = pos;
    }

    fn word_end(&mut self, term: &Terminal) {
        let Some((mut pos, _)) = next(term, self.cursor) else { return };
        while class(term, pos) == 0 {
            let Some((to, _)) = next(term, pos) else { break };
            pos = to;
        }
        let kind = class(term, pos);
        while kind != 0 {
            match next(term, pos) {
                Some((to, false)) if class(term, to) == kind => pos = to,
                _ => break,
            }
        }
        self.cursor = pos;
    }

    /// Act on a key. The view follows the cursor.
    pub fn key(&mut self, term: &mut Terminal, input: Input) -> Outcome {
        let pending = std::mem::take(&mut self.pending);
        let (first, last) = bounds(term);
        let page = term.rows.saturating_sub(1).max(1) as i64;
        let mut vertical = false;
        let mut lines = |mode: &mut CopyMode, delta: i64| {
            mode.cursor.0 = (mode.cursor.0 + delta).clamp(first, last);
            vertical = true;
        };
        match input {
            Input::Char('h') | Input::Left => {
                if let Some((to, false)) = previous(term, self.cursor) {
                    self.cursor = to;
                }
            }
            Input::Char('l') | Input::Right => {
                if let Some((to, false)) = next(term, self.cursor) {
                    self.cursor = to;
                }
            }
            Input::Char('j') | Input::Down => lines(self, 1),
            Input::Char('k') | Input::Up => lines(self, -1),
            Input::Ctrl('f') | Input::PageDown => lines(self, page),
            Input::Ctrl('b') | Input::PageUp => lines(self, -page),
            Input::Ctrl('d') => lines(self, (page / 2).max(1)),
            Input::Ctrl('u') => lines(self, -(page / 2).max(1)),
            Input::Char('G') => lines(self, i64::MAX / 4),
            Input::Char('g') if pending => lines(self, i64::MIN / 4),
            Input::Char('g') => self.pending = true,
            Input::Char('H') => lines(self, term.top_id() - self.cursor.0),
            Input::Char('M') => lines(self, term.top_id() + term.rows as i64 / 2 - self.cursor.0),
            Input::Char('L') => lines(self, term.top_id() + term.rows as i64 - 1 - self.cursor.0),
            Input::Char('w') => self.word_forward(term),
            Input::Char('b') => self.word_back(term),
            Input::Char('e') => self.word_end(term),
            Input::Char('0') | Input::Home => self.cursor.1 = 0,
            Input::Char('$') | Input::End => self.cursor.1 = usize::MAX,
            Input::Char('^') => {
                let row = term.line(self.cursor.0);
                self.cursor.1 = row.and_then(|r| r.cells.iter().position(|c| c.c != ' ')).unwrap_or(0);
            }
            Input::Char('v') | Input::Char(' ') | Input::Char('V') => {
                let lines = input == Input::Char('V');
                // The same key again drops the selection; the other one
                // changes its kind.
                if self.anchor.is_some() && self.lines == lines {
                    self.anchor = None;
                } else {
                    self.anchor.get_or_insert(self.cursor);
                    self.lines = lines;
                }
            }
            Input::Char('o') => {
                if let Some(anchor) = &mut self.anchor {
                    std::mem::swap(anchor, &mut self.cursor);
                }
            }
            Input::Char('/') | Input::Char('?') => return Outcome::Find,
            Input::Char('n') => return Outcome::FindStep(-1),
            Input::Char('N') => return Outcome::FindStep(1),
            Input::Char('y') | Input::Enter => {
                if self.anchor.is_some() {
                    return Outcome::Copy;
                }
                if input == Input::Enter {
                    return Outcome::Leave;
                }
            }
            Input::Escape | Input::Ctrl('c') | Input::Char('q') => {
                if self.anchor.take().is_none() || input != Input::Escape {
                    return Outcome::Leave;
                }
            }
            _ => {}
        }
        self.settle(term, vertical);
        self.reveal(term);
        Outcome::Stay
    }

    /// What the pane says in its corner while copy mode is on.
    pub fn label(&self) -> &'static str {
        match (self.anchor, self.lines) {
            (None, _) => "COPY MODE",
            (Some(_), false) => "COPY MODE \u{b7} SELECTING",
            (Some(_), true) => "COPY MODE \u{b7} LINES",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(mode: &mut CopyMode, term: &mut Terminal, typed: &str) -> Outcome {
        typed.chars().map(|c| mode.key(term, Input::Char(c))).last().unwrap_or(Outcome::Stay)
    }

    fn selected(mode: &CopyMode, term: &Terminal) -> String {
        mode.selection(term).map(|(a, b)| term.selection_text(a, b)).unwrap_or_default()
    }

    #[test]
    fn moves_and_selects() {
        let mut t = Terminal::new(20, 5);
        t.feed("alpha beta, gamma\r\n\r\n  let x = f.bar(1);\r\nthe quick brown fox jumps\r\n$ ".as_bytes());
        // Lines: 0 alpha…, 1 blank, 2 let…, 3-4 the quick… (wrapped), 5 "$ ".
        assert_eq!(t.total_pushed, 1);
        let mut m = CopyMode::new(&t);
        assert_eq!(m.cursor, (5, 2));
        assert_eq!(m.label(), "COPY MODE");

        // Up, keeping to characters that are there; the view follows.
        keys(&mut m, &mut t, "gg");
        assert_eq!((m.cursor, t.display_offset), ((0, 2), 1));
        keys(&mut m, &mut t, "$");
        assert_eq!(m.cursor, (0, 16));
        keys(&mut m, &mut t, "j");
        assert_eq!(m.cursor, (1, 0));
        keys(&mut m, &mut t, "j");
        assert_eq!(m.cursor, (2, 16));
        keys(&mut m, &mut t, "^");
        assert_eq!(m.cursor, (2, 2));
        keys(&mut m, &mut t, "G");
        assert_eq!((m.cursor, t.display_offset), ((5, 2), 0));

        // Words, punctuation apart, over blank lines and wraps.
        keys(&mut m, &mut t, "gg");
        let mut stops = Vec::new();
        for _ in 0..7 {
            keys(&mut m, &mut t, "w");
            stops.push(m.cursor);
        }
        assert_eq!(stops, [(0, 6), (0, 10), (0, 12), (1, 0), (2, 2), (2, 6), (2, 8)]);
        keys(&mut m, &mut t, "e");
        assert_eq!(m.cursor, (2, 10));
        keys(&mut m, &mut t, "eee");
        assert_eq!(m.cursor, (2, 15));
        keys(&mut m, &mut t, "bb");
        assert_eq!(m.cursor, (2, 11));
        // "brown fox" wraps after "brown": l and w carry on to the next row.
        m.jump(&t, (3, 16));
        keys(&mut m, &mut t, "lll");
        assert_eq!(m.cursor, (3, 19));
        keys(&mut m, &mut t, "l");
        assert_eq!(m.cursor, (4, 0));
        keys(&mut m, &mut t, "h");
        assert_eq!(m.cursor, (3, 19));
        keys(&mut m, &mut t, "b");
        assert_eq!(m.cursor, (3, 16));
        keys(&mut m, &mut t, "w");
        assert_eq!(m.cursor, (4, 0));
        // But not past the end of a line that has ended.
        keys(&mut m, &mut t, "$l");
        assert_eq!(m.cursor, (4, 4));

        // Characters, then the other end, then whole lines.
        m.jump(&t, (0, 6));
        keys(&mut m, &mut t, "ve");
        assert_eq!(selected(&m, &t), "beta");
        assert_eq!(m.label(), "COPY MODE \u{b7} SELECTING");
        keys(&mut m, &mut t, "obb");
        assert_eq!(selected(&m, &t), "alpha beta");
        keys(&mut m, &mut t, "Vjj");
        assert_eq!(selected(&m, &t), "alpha beta, gamma\n\n  let x = f.bar(1);");
        assert_eq!(keys(&mut m, &mut t, "y"), Outcome::Copy);
        // Esc drops the selection first, and leaves the second time.
        assert_eq!(m.key(&mut t, Input::Escape), Outcome::Stay);
        assert_eq!(m.selection(&t), None);
        assert_eq!(keys(&mut m, &mut t, "y"), Outcome::Stay);
        assert_eq!(m.key(&mut t, Input::Escape), Outcome::Leave);
        assert_eq!(keys(&mut m, &mut t, "/"), Outcome::Find);
        assert_eq!(keys(&mut m, &mut t, "N"), Outcome::FindStep(1));
        assert_eq!(keys(&mut m, &mut t, "q"), Outcome::Leave);
    }

    #[test]
    fn pages_and_wide_characters() {
        let mut t = Terminal::new(10, 4);
        for n in 0..20 {
            t.feed(format!("line {n}\r\n").as_bytes());
        }
        t.feed("\u{4f60}\u{597d}ab".as_bytes());
        let mut m = CopyMode::new(&t);
        let bottom = m.cursor.0;
        assert_eq!(m.cursor.1, 6);
        // Onto wide characters whole, never between their cells.
        keys(&mut m, &mut t, "0l");
        assert_eq!(m.cursor.1, 2);
        keys(&mut m, &mut t, "lh");
        assert_eq!(m.cursor.1, 2);
        keys(&mut m, &mut t, "v");
        assert_eq!(m.selection(&t), Some(((bottom, 2), (bottom, 3))));
        keys(&mut m, &mut t, "v");

        m.key(&mut t, Input::Ctrl('b'));
        assert_eq!(m.cursor.0, bottom - 3);
        m.key(&mut t, Input::PageUp);
        m.key(&mut t, Input::Ctrl('u'));
        assert_eq!(m.cursor.0, bottom - 7);
        assert_eq!(t.top_id(), bottom - 7);
        keys(&mut m, &mut t, "L");
        assert_eq!(m.cursor.0, bottom - 4);
        keys(&mut m, &mut t, "M");
        assert_eq!(m.cursor.0, bottom - 5);
        keys(&mut m, &mut t, "H");
        assert_eq!(m.cursor.0, bottom - 7);
        m.key(&mut t, Input::Ctrl('f'));
        m.key(&mut t, Input::Ctrl('d'));
        assert_eq!(m.cursor.0, bottom - 3);
        m.key(&mut t, Input::PageDown);
        m.key(&mut t, Input::PageDown);
        assert_eq!((m.cursor.0, t.display_offset), (bottom, 0));

        // Scrolled back when it starts: at the bottom of what shows.
        t.scroll_view(5);
        let m = CopyMode::new(&t);
        assert_eq!(m.cursor, (t.top_id() + 3, 0));
    }
}
