//! Instant replay: step back through what a pane's screen showed
//! (Cmd+Opt+B).
//!
//! As output arrives, the screen is recorded: at most ten times a second,
//! each frame holding its lines by reference, so a line that has not
//! changed (or has only scrolled) is kept once however many frames show
//! it. The oldest frames are dropped once a pane's recording passes its
//! memory budget. Recordings live in memory only and go with the pane.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::term::{Cell, Row, Terminal};

/// The least time between two frames.
pub const INTERVAL: Duration = Duration::from_millis(100);

/// One recorded line: its cells up to the last one that is not blank.
#[derive(PartialEq)]
struct Line {
    cells: Vec<Cell>,
    wrapped: bool,
    stamp: u32,
}

impl Line {
    fn bytes(&self) -> usize {
        self.cells.len() * std::mem::size_of::<Cell>() + 48
    }
}

/// The screen at one moment.
pub struct Frame {
    /// Counts up from the first frame the pane ever recorded.
    pub serial: u64,
    /// When, in milliseconds since 1970.
    pub at_ms: u64,
    pub cols: usize,
    lines: Vec<(u64, Arc<Line>)>,
    /// Where the cursor was, if it was showing.
    cursor: Option<(usize, usize)>,
    /// Memory this frame added: its new lines and its own list.
    own: usize,
}

fn digest(cells: &[Cell], wrapped: bool) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for cell in cells {
        (cell.c, cell.flags, cell.link, cell.cluster).hash(&mut hasher);
    }
    wrapped.hash(&mut hasher);
    hasher.finish()
}

/// A pane's recording.
pub struct Recorder {
    frames: VecDeque<Frame>,
    bytes: usize,
    /// Most memory the recording may take; 0 records nothing.
    pub budget: usize,
    next_serial: u64,
    last: Option<Instant>,
    /// Output has arrived since the last frame.
    pending: bool,
}

impl Recorder {
    pub fn new(budget: usize) -> Recorder {
        Recorder { frames: VecDeque::new(), bytes: 0, budget, next_serial: 0, last: None, pending: false }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Memory the recording takes, near enough.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
        self.trim();
        if budget == 0 {
            self.pending = false;
        }
    }

    /// Output arrived: record the screen if the last frame is old enough.
    /// Otherwise returns when to call [`tick`](Self::tick).
    pub fn note(&mut self, term: &Terminal, now: Instant) -> Option<Instant> {
        if self.budget == 0 {
            return None;
        }
        self.pending = true;
        self.tick(term, now)
    }

    /// Record the screen if output is waiting and it is time. Returns when
    /// to call again, if output is still waiting.
    pub fn tick(&mut self, term: &Terminal, now: Instant) -> Option<Instant> {
        if !self.pending {
            return None;
        }
        match self.last.map(|last| last + INTERVAL).filter(|due| *due > now) {
            Some(due) => Some(due),
            None => {
                self.capture(term, now);
                None
            }
        }
    }

    /// Record the screen as it is now.
    pub fn capture(&mut self, term: &Terminal, now: Instant) {
        self.pending = false;
        if self.budget == 0 {
            return;
        }
        self.last = Some(now);
        let previous = self.frames.back();
        let mut own = 64;
        let mut lines = Vec::with_capacity(term.rows);
        for (y, row) in term.screen_rows().iter().enumerate() {
            let used = row.cells.iter().rposition(|c| *c != Cell::default()).map_or(0, |last| last + 1);
            let cells = &row.cells[..used];
            let sum = digest(cells, row.wrapped);
            // The same line as before: where it was, a line lower (the
            // screen scrolled), or anywhere else on the last frame.
            let same = |(old_sum, old): &&(u64, Arc<Line>)| *old_sum == sum && old.wrapped == row.wrapped && old.cells == cells;
            let found = previous.and_then(|frame| {
                let near = [y, y + 1].into_iter().filter_map(|at| frame.lines.get(at)).find(same);
                near.or_else(|| frame.lines.iter().find(same))
            });
            let line = match found {
                Some((_, old)) => old.clone(),
                None => {
                    let line = Line { cells: cells.to_vec(), wrapped: row.wrapped, stamp: row.stamp };
                    own += line.bytes();
                    Arc::new(line)
                }
            };
            own += 24;
            lines.push((sum, line));
        }
        let cursor = (term.cursor_visible && term.display_offset == 0).then_some((term.x, term.y));
        // Nothing moved: no frame.
        let unchanged = previous.is_some_and(|frame| {
            frame.cursor == cursor && frame.cols == term.cols && frame.lines.len() == lines.len() && frame.lines.iter().zip(&lines).all(|(a, b)| Arc::ptr_eq(&a.1, &b.1))
        });
        if unchanged {
            return;
        }
        let at_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        self.frames.push_back(Frame { serial: self.next_serial, at_ms, cols: term.cols, lines, cursor, own });
        self.next_serial += 1;
        self.bytes += own;
        self.trim();
    }

    /// Drop the oldest frames until the recording fits its budget. (A
    /// dropped frame's lines stay while later frames show them: at most a
    /// screenful more than is counted.)
    fn trim(&mut self) {
        while self.bytes > self.budget && !self.frames.is_empty() {
            if let Some(frame) = self.frames.pop_front() {
                self.bytes -= frame.own;
            }
        }
    }

    /// Where the frame numbered `serial` is now, or the nearest there is.
    pub fn index_of(&self, serial: u64) -> Option<usize> {
        let first = self.frames.front()?.serial;
        Some((serial.saturating_sub(first) as usize).min(self.frames.len() - 1))
    }

    pub fn frame(&self, index: usize) -> Option<&Frame> {
        self.frames.get(index)
    }

    /// A terminal showing the frame at `index`, for drawing and selecting
    /// from: `live` lends it what the cells refer to.
    pub fn view(&self, index: usize, live: &Terminal) -> Option<Terminal> {
        let frame = self.frames.get(index)?;
        let rows = frame
            .lines
            .iter()
            .map(|(_, line)| {
                let mut cells = line.cells.clone();
                cells.resize(frame.cols.max(cells.len()), Cell::default());
                Row { cells, wrapped: line.wrapped, stamp: line.stamp }
            })
            .collect();
        Some(live.still(frame.cols, rows, frame.cursor))
    }
}

/// A pane's replay, while it is on: the frame being shown.
pub struct Replay {
    pub serial: u64,
    pub view: Terminal,
}

/// "2m 13s ago".
pub fn ago(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0 => "now".to_string(),
        1..=59 => format!("{secs}s ago"),
        60..=3599 => format!("{}m {:02}s ago", secs / 60, secs % 60),
        _ => format!("{}h {:02}m ago", secs / 3600, secs % 3600 / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(term: &Terminal) -> String {
        term.selection_text((0, 0), (term.rows as i64, usize::MAX)).trim_end().to_string()
    }

    #[test]
    fn records_and_replays_the_screen() {
        let mut term = Terminal::new(20, 4);
        let mut rec = Recorder::new(1 << 20);
        let start = Instant::now();
        let at = |n: u64| start + INTERVAL * n as u32;

        term.feed(b"one\r\n");
        assert_eq!(rec.note(&term, at(0)), None);
        term.feed("tw\u{f6} \x1b[31mred\x1b[0m\r\n".as_bytes());
        assert_eq!(rec.note(&term, at(1)), None);
        // Too soon after the last frame: recorded when its time comes.
        term.feed(b"three");
        let due = rec.note(&term, at(1) + INTERVAL / 2);
        assert_eq!(due, Some(at(2)));
        assert_eq!(rec.len(), 2);
        assert_eq!(rec.tick(&term, at(1) + INTERVAL / 2), Some(at(2)));
        assert_eq!(rec.tick(&term, at(2)), None);
        assert_eq!(rec.len(), 3);
        // Nothing new: no frame, however often it is asked.
        assert_eq!(rec.tick(&term, at(9)), None);
        rec.capture(&term, at(9));
        assert_eq!(rec.len(), 3);
        // The cursor alone moving is something new.
        term.feed(b"\x1b[H");
        rec.capture(&term, at(10));
        assert_eq!(rec.len(), 4);

        let first = rec.view(0, &term).unwrap();
        assert_eq!(text(&first), "one");
        assert_eq!((first.x, first.y, first.cols, first.rows), (0, 1, 20, 4));
        let second = rec.view(1, &term).unwrap();
        assert_eq!(text(&second), "one\ntw\u{f6} red");
        assert_eq!(second.line(1).unwrap().cells[4].fg, crate::term::Color::Indexed(1));
        assert_eq!(text(&rec.view(2, &term).unwrap()), "one\ntw\u{f6} red\nthree");
        assert_eq!((rec.view(3, &term).unwrap().x, rec.view(3, &term).unwrap().y), (0, 0));
        assert!(rec.view(4, &term).is_none());
        assert_eq!((rec.frame(0).unwrap().serial, rec.frame(3).unwrap().serial), (0, 3));
    }

    #[test]
    fn shares_lines_and_keeps_to_its_budget() {
        let mut term = Terminal::new(40, 10);
        let mut rec = Recorder::new(1 << 20);
        let start = Instant::now();
        for n in 0..200u32 {
            term.feed(format!("line number {n} of the output\r\n").as_bytes());
            rec.capture(&term, start + INTERVAL * n);
        }
        assert_eq!(rec.len(), 200);
        // Each frame adds one line of 30 cells and a list of ten: far less
        // than a screen of 400 cells.
        let per_frame = rec.bytes() / 200;
        assert!(per_frame < 30 * std::mem::size_of::<Cell>() + 400, "{per_frame}");
        assert_eq!(text(&rec.view(100, &term).unwrap()).lines().last(), Some("line number 100 of the output"));

        // A smaller budget drops the oldest; frames keep their numbers.
        rec.set_budget(rec.bytes() / 4);
        assert!(rec.len() <= 50 && rec.len() >= 40, "{}", rec.len());
        assert!(rec.bytes() <= rec.budget);
        let oldest = rec.frame(0).unwrap().serial;
        assert_eq!(oldest as usize, 200 - rec.len());
        assert_eq!(rec.index_of(199), Some(rec.len() - 1));
        assert_eq!(rec.index_of(3), Some(0));
        assert_eq!(text(&rec.view(rec.len() - 1, &term).unwrap()).lines().last(), Some("line number 199 of the output"));
        // Off: nothing kept, nothing recorded.
        rec.set_budget(0);
        assert_eq!((rec.len(), rec.index_of(199)), (0, None));
        assert_eq!(rec.note(&term, start), None);
        assert_eq!(rec.len(), 0);

        assert_eq!(ago(400), "now");
        assert_eq!(ago(59_000), "59s ago");
        assert_eq!(ago(133_000), "2m 13s ago");
        assert_eq!(ago(3_725_000), "1h 02m ago");
    }
}
