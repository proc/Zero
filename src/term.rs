//! Terminal state machine: screen grid, scrollback and escape-sequence handling.

use std::collections::VecDeque;

use unicode_width::UnicodeWidthChar;
use vte::{Params, Perform};

pub const BOLD: u16 = 1;
pub const DIM: u16 = 1 << 1;
pub const ITALIC: u16 = 1 << 2;
pub const UNDERLINE: u16 = 1 << 3;
pub const INVERSE: u16 = 1 << 4;
pub const STRIKE: u16 = 1 << 5;
pub const HIDDEN: u16 = 1 << 6;
pub const WIDE: u16 = 1 << 7;
pub const WIDE_CONT: u16 = 1 << 8;
/// The last cell of a row, left empty because the wide character that
/// came next did not fit. It is not part of the text.
pub const GAP: u16 = 1 << 9;
/// The cell is covered by an inline image (see [`Placement`]). Writing or
/// erasing the cell uncovers it.
pub const IMAGE: u16 = 1 << 10;
/// Cells that hold no text of their own.
const NO_TEXT: u16 = WIDE_CONT | GAP;


#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Color {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Cell {
    pub c: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: u16,
    /// Hyperlink (OSC 8) this cell belongs to: an index into
    /// [`Terminal::links`] plus one, or 0 for none.
    pub link: u16,
    /// When the cell holds more than one code point (a character with
    /// combining marks, or an emoji built from several), the whole sequence:
    /// an index into the terminal's cluster table plus one. `c` is then its
    /// first code point. 0 for a plain character.
    pub cluster: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Cell { c: ' ', fg: Color::Default, bg: Color::Default, flags: 0, link: 0, cluster: 0 }
    }
}

#[derive(Clone, Default)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// The line continues onto the next row (soft wrap).
    pub wrapped: bool,
    /// When something was last written on the row, in seconds since 1970;
    /// 0 if nothing has been.
    pub stamp: u32,
}

impl Row {
    fn new(cols: usize, fill: Cell) -> Row {
        Row { cells: vec![fill; cols], wrapped: false, stamp: 0 }
    }
    fn is_blank(&self) -> bool {
        self.cells.iter().all(|c| c.c == ' ' && c.bg == Color::Default && c.flags & IMAGE == 0)
    }
}

#[derive(Clone, Copy, Default)]
struct SavedCursor {
    x: usize,
    y: usize,
    pen: Cell,
    origin: bool,
    g: [bool; 2],
    shift_out: bool,
}

/// A position in the buffer: (stable line id, column).
pub type Pos = (i64, usize);

/// Something clickable: where it points and the cells it covers (inclusive).
#[derive(Clone, PartialEq, Debug)]
pub struct Link {
    pub target: String,
    pub start: Pos,
    pub end: Pos,
    /// The target is a file or folder on this machine, not a URL.
    pub path: bool,
    /// For a path: the line and column given after it (1-based, 0 if none).
    pub line: u32,
    pub column: u32,
}

/// A note on some text (an annotation). It starts `offset` cells into the
/// soft-wrapped line whose first row is `line`, and covers `len` cells, so
/// it stays on its text when the line is wrapped differently.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub line: i64,
    pub offset: usize,
    pub len: usize,
    pub text: String,
}

/// Most notes one terminal keeps, and longest note and span.
pub const MAX_NOTES: usize = 256;
pub const MAX_NOTE_TEXT: usize = 1000;
const MAX_NOTE_CELLS: usize = 10_000;

/// An inline image and the block of cells it was put in. It is drawn over
/// those of its cells that still carry the [`IMAGE`] flag.
pub struct Placement {
    pub image: std::sync::Arc<crate::images::Image>,
    /// Line of its top row, and its left column.
    pub line: i64,
    pub col: usize,
    pub cols: usize,
    pub rows: usize,
    /// Size the picture is drawn at, in cells (it may not fill the block's
    /// last column and row).
    pub extent: (f32, f32),
    /// For images shown with the kitty protocol: image and placement id.
    kitty: (u32, u32),
    /// If the picture moves: its frames, and when it started playing.
    pub animation: Option<(std::sync::Arc<crate::images::Animation>, std::time::Instant)>,
}

impl Placement {
    /// Decoded size of the picture (all its frames), in bytes.
    fn bytes(&self) -> usize {
        self.image.rgba.len() + self.animation.as_ref().map_or(0, |(a, _)| a.bytes())
    }
}

/// Where the cursor goes once an image has been placed.
#[derive(Clone, Copy, PartialEq)]
enum After {
    /// Just past the image's bottom-right corner (iTerm2, kitty).
    Beside,
    /// The start of the line below the image (sixel).
    Below,
    /// Nowhere: it stays put, and the image does not scroll the screen.
    Stay,
}

/// What is being received between `ESC _` and `ESC \` (an application
/// program command, which the kitty graphics protocol uses).
#[derive(Clone, Copy, PartialEq)]
enum Apc {
    None,
    /// An ESC arrived last; the next byte decides.
    Escape,
    Body,
    BodyEscape,
}

/// Most image data (decoded bytes) one session keeps.
const MAX_IMAGE_BYTES: usize = 256 << 20;

/// A prompt reported by the shell (shell integration, OSC 133), and the
/// command run from it.
#[derive(Clone, PartialEq, Debug)]
pub struct Mark {
    /// Line the prompt starts on.
    pub prompt: i64,
    /// Line the command's output starts on, once it is running.
    pub output: Option<i64>,
    /// Line just past the output, once the command has finished.
    pub end: Option<i64>,
    /// Exit status, if the shell reported one.
    pub exit: Option<i32>,
    /// Where what the user types starts (the end of the prompt), and the
    /// command they ran from here, once it is running.
    input: Option<Pos>,
    pub command: Option<String>,
    /// When it started, in seconds since 1970.
    pub at: u64,
    /// The shell reprints this whole prompt when the window is resized
    /// (zsh and fish do; bash, which says `redraw=0`, does not).
    redraws: bool,
    started: Option<std::time::Instant>,
}

/// A command that has finished, as shell integration reported it.
#[derive(Clone, PartialEq, Debug)]
pub struct Ran {
    pub command: String,
    pub exit: Option<i32>,
    pub took: std::time::Duration,
    /// When it started, in seconds since 1970.
    pub at: u64,
    /// The directory it ran in, if the shell says where it is.
    pub dir: Option<String>,
}

/// Longest command line kept.
const MAX_COMMAND: usize = 4096;

/// Most prompts remembered per session.
const MAX_MARKS: usize = 10_000;

/// URLs recognised in plain terminal text.
fn url_pattern() -> &'static regex::Regex {
    static PATTERN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    PATTERN.get_or_init(|| {
        // Stops at whitespace, quotes, brackets that never appear in URLs,
        // and box-drawing characters (borders drawn right after a URL).
        let body = r#"[^\s<>"`{}|\\^\x00-\x1f\x7f\x{2500}-\x{259f}]+"#;
        regex::Regex::new(&format!(r"(?i)\b(?:https?|ftp|file)://{body}|\bmailto:{body}")).unwrap()
    })
}

/// The text of a run of cells, and the cell behind each byte of it.
fn line_text(cells: &[(Pos, &Cell)], clusters: &[String]) -> (String, Vec<Pos>) {
    let mut text = String::new();
    let mut at: Vec<Pos> = Vec::new();
    for (p, cell) in cells.iter().filter(|(_, cell)| cell.flags & NO_TEXT == 0) {
        push_cell(&mut text, cell, clusters);
        at.resize(text.len(), *p);
    }
    (text, at)
}

/// A note's text: one line, no control characters, bounded.
pub fn clean_note(text: &str) -> String {
    let flat: String = text.chars().map(|c| if c == '\n' || c == '\t' { ' ' } else { c }).filter(|c| !c.is_control()).collect();
    flat.trim().chars().take(MAX_NOTE_TEXT).collect()
}

/// Append a cell's text: its character, or its whole cluster.
fn push_cell(text: &mut String, cell: &Cell, clusters: &[String]) {
    match clusters.get((cell.cluster as usize).wrapping_sub(1)) {
        Some(cluster) => text.push_str(cluster),
        None => text.push(cell.c),
    }
}

/// Skin-tone modifiers, which change the emoji before them.
fn is_emoji_modifier(c: char) -> bool {
    ('\u{1f3fb}'..='\u{1f3ff}').contains(&c)
}

/// Regional indicators: a pair of them is a flag.
fn is_regional_indicator(c: char) -> bool {
    ('\u{1f1e6}'..='\u{1f1ff}').contains(&c)
}

/// Longest sequence of code points kept in one cell; more are dropped.
const MAX_CLUSTER: usize = 24;

/// Drop punctuation that follows a URL in prose rather than ending it.
fn trim_url(mut url: &str) -> &str {
    while let Some(last) = url.chars().last() {
        let unbalanced = |open: char, close: char| url.matches(close).count() > url.matches(open).count();
        let strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' => true,
            ')' => unbalanced('(', ')'),
            ']' => unbalanced('[', ']'),
            _ => false,
        };
        if !strip {
            break;
        }
        url = &url[..url.len() - last.len_utf8()];
    }
    url
}

pub struct Terminal {
    pub cols: usize,
    pub rows: usize,
    screen: Vec<Row>,
    /// The inactive screen (primary while the alternate screen is shown).
    other: Vec<Row>,
    pub scrollback: VecDeque<Row>,
    /// Maximum number of scrollback lines kept.
    pub scrollback_limit: usize,
    /// Set when the application rings the bell; cleared by the UI.
    pub bell: bool,
    /// Number of lines ever pushed into scrollback; gives lines stable ids.
    pub total_pushed: i64,
    /// How many lines the view is scrolled back into history.
    pub display_offset: usize,
    pub alt: bool,

    pub x: usize,
    pub y: usize,
    pen: Cell,
    wrap_pending: bool,
    saved: [SavedCursor; 2],
    scroll_top: usize,
    scroll_bottom: usize,
    tabs: Vec<bool>,
    last_char: char,
    /// Whether G0/G1 are the DEC line-drawing set, and which is active.
    g: [bool; 2],
    shift_out: bool,

    origin: bool,
    autowrap: bool,
    insert: bool,
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub cursor_visible: bool,
    /// DECSCUSR value: 0-2 block, 3-4 underline, 5-6 bar.
    pub cursor_shape: u8,
    /// 0 off, 1 clicks (1000), 2 click+drag (1002), 3 all motion (1003).
    pub mouse_mode: u8,
    pub mouse_sgr: bool,
    pub focus_events: bool,

    pub title: String,
    pub cwd: Option<String>,
    /// The host the shell says it is on (OSC 7 or OSC 1337 RemoteHost).
    pub host: Option<String>,
    /// The user the shell says it runs as (OSC 1337 RemoteHost).
    pub user: Option<String>,
    /// A badge format the program set for this terminal (OSC 1337
    /// SetBadgeFormat), replacing the profile's; empty for no badge.
    pub badge: Option<String>,
    /// Variables the program defined (OSC 1337 SetUserVar), for badges.
    pub user_vars: std::collections::HashMap<String, String>,
    /// Prompts and commands, oldest first.
    pub marks: Vec<Mark>,
    /// Annotations, oldest first; only on the main screen.
    pub notes: Vec<Note>,
    /// How many commands have finished here, and the last one's status.
    pub commands_done: (u64, Option<i32>),
    /// The shell has reported a command starting, so a prompt with nothing
    /// after it really is a prompt and not a program's output.
    commands_seen: bool,
    /// Commands that have just finished: exit status and running time.
    /// Cleared by the UI.
    pub completed: Vec<(Option<i32>, std::time::Duration)>,
    /// The same commands with their text, for the command history. Also
    /// cleared by the UI.
    pub ran: Vec<Ran>,
    /// The time, in seconds since 1970, as of the output being read: what
    /// rows are stamped with.
    now: u32,
    /// Inline images, oldest first.
    pub placements: Vec<Placement>,
    /// tmux control mode (`tmux -CC`): while it lasts, everything the
    /// program sends is tmux's line protocol rather than terminal output.
    /// It is collected in `tmux_bytes` for the UI, which is also told when
    /// the mode ends.
    pub tmux_mode: bool,
    pub tmux_bytes: Vec<u8>,
    pub tmux_ended: bool,
    /// Text of a `ESC k … ESC \` title (the way screen and tmux are told a
    /// window's name) being received; it is not printed.
    title_string: Option<String>,
    /// A sixel image being received.
    sixel: Option<crate::sixel::Decoder>,
    /// Kitty graphics: the command string being received, images sent but
    /// kept for later display (by id), and a transmission still arriving in
    /// chunks.
    apc: Apc,
    apc_data: Vec<u8>,
    kitty_images: Vec<(u32, std::sync::Arc<crate::images::Image>)>,
    kitty_chunks: Option<(crate::kitty::Command, Vec<u8>)>,
    /// A multi-part image being received: its arguments and data so far.
    multipart: Option<(String, Vec<u8>)>,
    /// Size of a cell in pixels and pixels per point, kept up to date by
    /// the UI: needed to turn an image's size into cells.
    pub cell_px: (f32, f32),
    pub px_scale: f32,
    /// The multi-code-point sequences cells refer to, and their ids.
    clusters: Vec<String>,
    cluster_ids: std::collections::HashMap<String, u16>,
    /// Base cell of the character printed last, while nothing else has
    /// happened since: what a following combining mark attaches to.
    joinable: Option<(usize, usize)>,
    /// Ids of lines the application has finished (moved off with a line
    /// feed) since the UI last asked, for triggers.
    finished: Vec<i64>,
    /// Targets of the OSC 8 hyperlinks cells refer to.
    pub links: Vec<String>,
    /// Bytes the terminal wants to send back to the application.
    pub responses: Vec<u8>,
    parser: Option<vte::Parser>,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Terminal {
        let (cols, rows) = (cols.max(2), rows.max(1));
        Terminal {
            cols,
            rows,
            screen: vec![Row::new(cols, Cell::default()); rows],
            other: vec![Row::new(cols, Cell::default()); rows],
            scrollback: VecDeque::new(),
            scrollback_limit: 10_000,
            bell: false,
            total_pushed: 0,
            display_offset: 0,
            alt: false,
            x: 0,
            y: 0,
            pen: Cell::default(),
            wrap_pending: false,
            saved: [SavedCursor::default(); 2],
            scroll_top: 0,
            scroll_bottom: rows - 1,
            tabs: default_tabs(cols),
            last_char: ' ',
            g: [false; 2],
            shift_out: false,
            origin: false,
            autowrap: true,
            insert: false,
            app_cursor: false,
            bracketed_paste: false,
            cursor_visible: true,
            cursor_shape: 0,
            mouse_mode: 0,
            mouse_sgr: false,
            focus_events: false,
            title: String::new(),
            cwd: None,
            host: None,
            user: None,
            badge: None,
            user_vars: std::collections::HashMap::new(),
            placements: Vec::new(),
            tmux_mode: false,
            tmux_bytes: Vec::new(),
            tmux_ended: false,
            title_string: None,
            sixel: None,
            apc: Apc::None,
            apc_data: Vec::new(),
            kitty_images: Vec::new(),
            kitty_chunks: None,
            multipart: None,
            cell_px: (8.0, 16.0),
            px_scale: 1.0,
            clusters: Vec::new(),
            cluster_ids: std::collections::HashMap::new(),
            joinable: None,
            marks: Vec::new(),
            notes: Vec::new(),
            commands_done: (0, None),
            commands_seen: false,
            completed: Vec::new(),
            ran: Vec::new(),
            now: crate::clock::now() as u32,
            finished: Vec::new(),
            links: Vec::new(),
            responses: Vec::new(),
            parser: Some(vte::Parser::new()),
        }
    }

    /// Feed raw bytes from the application.
    pub fn feed(&mut self, bytes: &[u8]) {
        /// Longest application program command kept.
        const MAX_APC: usize = 128 << 20;
        self.now = crate::clock::now() as u32;
        let mut parser = self.parser.take().unwrap_or_else(vte::Parser::new);
        // The escape-sequence parser discards application program commands
        // (`ESC _ … ESC \`), which carry kitty graphics, so those are picked
        // out here and everything else is passed on in order.
        let mut rest = bytes;
        while !rest.is_empty() {
            if self.tmux_mode {
                // Everything up to the string terminator (ESC \) is tmux's.
                let before = self.tmux_bytes.len();
                self.tmux_bytes.extend_from_slice(rest);
                let from = before.saturating_sub(1);
                let Some(end) = self.tmux_bytes[from..].windows(2).position(|w| w == b"\x1b\\") else {
                    break;
                };
                let end = from + end;
                rest = &rest[end + 2 - before..];
                self.tmux_bytes.truncate(end);
                (self.tmux_mode, self.tmux_ended) = (false, true);
                // Let the parser leave its device-control state too.
                parser.advance(self, b"\x1b\\");
                continue;
            }
            let escape = rest.iter().position(|b| *b == 0x1b);
            match self.apc {
                Apc::None => {
                    let end = escape.unwrap_or(rest.len());
                    // Stops early if this text switches tmux mode on.
                    let done = parser.advance_until_terminated(self, &rest[..end]);
                    if done < end {
                        rest = &rest[done..];
                        continue;
                    }
                    rest = &rest[(end + 1).min(rest.len())..];
                    if escape.is_some() {
                        self.apc = Apc::Escape;
                    }
                }
                Apc::Escape => {
                    if rest[0] == b'_' {
                        self.apc = Apc::Body;
                        self.apc_data.clear();
                        rest = &rest[1..];
                    } else {
                        // An ordinary escape sequence after all.
                        self.apc = Apc::None;
                        parser.advance(self, &[0x1b]);
                    }
                }
                Apc::Body => {
                    let end = escape.unwrap_or(rest.len());
                    if self.apc_data.len() + end <= MAX_APC {
                        self.apc_data.extend_from_slice(&rest[..end]);
                    }
                    rest = &rest[(end + 1).min(rest.len())..];
                    if escape.is_some() {
                        self.apc = Apc::BodyEscape;
                    }
                }
                Apc::BodyEscape => {
                    if rest[0] == b'\\' {
                        rest = &rest[1..];
                        self.apc = Apc::None;
                        let data = std::mem::take(&mut self.apc_data);
                        if let Some(graphics) = data.strip_prefix(b"G") {
                            self.kitty_graphics(graphics);
                        }
                    } else {
                        // Cut short by another escape sequence.
                        self.apc_data.clear();
                        self.apc = Apc::Escape;
                    }
                }
            }
        }
        self.parser = Some(parser);
    }

    // ---- view / buffer access -------------------------------------------

    /// Line id of the first visible row.
    pub fn top_id(&self) -> i64 {
        self.total_pushed - self.display_offset as i64
    }

    pub fn line(&self, id: i64) -> Option<&Row> {
        let first = self.total_pushed - self.scrollback.len() as i64;
        if id < first {
            None
        } else if id < self.total_pushed {
            self.scrollback.get((id - first) as usize)
        } else {
            self.screen.get((id - self.total_pushed) as usize)
        }
    }

    /// Scroll the view; positive moves back into history.
    pub fn scroll_view(&mut self, delta: i64) {
        let max = self.scrollback.len() as i64;
        self.display_offset = (self.display_offset as i64 + delta).clamp(0, max) as usize;
    }

    pub fn set_scrollback_limit(&mut self, limit: usize) {
        self.scrollback_limit = limit;
        while self.scrollback.len() > limit {
            self.scrollback.pop_front();
        }
        self.display_offset = self.display_offset.min(self.scrollback.len());
    }

    pub fn scroll_to_bottom(&mut self) {
        self.display_offset = 0;
    }

    /// Drop history and everything except the cursor's line (Cmd+K).
    pub fn clear_buffer(&mut self) {
        self.marks.clear();
        self.notes.clear();
        self.placements.clear();
        self.scrollback.clear();
        self.display_offset = 0;
        if !self.alt {
            let current = std::mem::take(&mut self.screen[self.y]);
            for row in &mut self.screen {
                *row = Row::new(self.cols, Cell::default());
            }
            self.screen[0] = current;
            self.y = 0;
        }
    }

    // ---- autocomplete ------------------------------------------------------

    /// The text of the line the cursor is on, up to the cursor.
    pub fn before_cursor(&self) -> String {
        let line = self.cursor_line();
        let mut start = line;
        while line - start < 64 && self.line(start - 1).is_some_and(|row| row.wrapped) {
            start -= 1;
        }
        match self.x {
            0 if start == line => String::new(),
            0 => self.selection_text((start, 0), (line - 1, usize::MAX)),
            x => self.selection_text((start, 0), (line, x - 1)),
        }
    }

    /// What has been typed at the prompt so far, if the shell has marked
    /// where the prompt ends and no command is running.
    pub fn typed(&self) -> Option<String> {
        let from = self.marks.last().filter(|mark| mark.output.is_none() && !self.alt)?.input?;
        let to = (self.cursor_line(), self.x);
        match to.cmp(&from) {
            std::cmp::Ordering::Less => None,
            std::cmp::Ordering::Equal => Some(String::new()),
            std::cmp::Ordering::Greater if to.1 == 0 => Some(self.selection_text(from, (to.0 - 1, usize::MAX))),
            std::cmp::Ordering::Greater => Some(self.selection_text(from, (to.0, to.1 - 1))),
        }
    }

    // ---- instant replay ----------------------------------------------------

    /// The rows of the screen that is showing (the alternate one, while a
    /// full-screen program has it).
    pub fn screen_rows(&self) -> &[Row] {
        &self.screen
    }

    /// A terminal that only shows `rows`, with the cursor at `cursor` (or
    /// hidden): a recorded screen, to draw and select from. Its cells may
    /// refer to this terminal's hyperlinks and character sequences.
    pub fn still(&self, cols: usize, rows: Vec<Row>, cursor: Option<(usize, usize)>) -> Terminal {
        let mut still = Terminal::new(cols, rows.len());
        let (cols, count) = (still.cols, still.rows);
        still.screen = rows;
        still.screen.resize(count, Row::new(cols, Cell::default()));
        for row in &mut still.screen {
            row.cells.resize(cols, Cell::default());
        }
        still.cursor_visible = cursor.is_some();
        (still.x, still.y) = cursor.map_or((0, 0), |(x, y)| (x.min(cols - 1), y.min(count - 1)));
        still.cursor_shape = self.cursor_shape;
        still.clusters = self.clusters.clone();
        still.links = self.links.clone();
        (still.cell_px, still.px_scale) = (self.cell_px, self.px_scale);
        still
    }

    // ---- session restoration ---------------------------------------------

    /// What is on the main screen and in the history, as text a terminal
    /// can be fed to show it again: characters, their colours and styles,
    /// and hyperlinks. Wrapped lines are written whole, so they wrap anew
    /// at whatever width they are restored to. At most the last `max_rows`
    /// rows; images are left out.
    pub fn transcript(&self, max_rows: usize) -> Vec<u8> {
        let screen = if self.alt { &self.other } else { &self.screen };
        let rows: Vec<&Row> = self.scrollback.iter().chain(screen.iter()).collect();
        // Nothing after the last line with anything on it.
        let end = rows.iter().rposition(|row| !row.is_blank()).map_or(0, |last| last + 1);
        let mut start = end.saturating_sub(max_rows);
        // Not from the middle of a wrapped line.
        while start > 0 && start < end && rows[start - 1].wrapped {
            start += 1;
        }
        let plain = |cell: &Cell| cell.c == ' ' && cell.bg == Color::Default && cell.flags & (INVERSE | UNDERLINE | STRIKE) == 0;
        let mut out = String::new();
        let (mut pen, mut link) = (Cell::default(), 0u16);
        // Annotations go in as iTerm2's AddAnnotation, just before their
        // first cell: where each soft-wrapped line starts, and how far in.
        let first_id = self.total_pushed - self.scrollback.len() as i64;
        let (mut logical, mut along) = (first_id + start as i64, 0usize);
        for (index, row) in rows[start..end].iter().enumerate() {
            let last = start + index + 1 == end;
            let id = first_id + (start + index) as i64;
            if index == 0 || !rows[start + index - 1].wrapped {
                (logical, along) = (id, 0);
            }
            // A row that wraps counts to its very end; otherwise the blank
            // cells after its text are not written.
            let used = if row.wrapped && !last {
                row.cells.len()
            } else {
                row.cells.iter().rposition(|cell| !plain(cell)).map_or(0, |at| at + 1)
            };
            for (x, cell) in row.cells[..used].iter().enumerate() {
                for note in self.notes.iter().filter(|n| n.line == logical && n.offset == along + x) {
                    out.push_str(&format!("\x1b]1337;AddAnnotation={}|{}\x07", note.len, note.text));
                }
                if cell.flags & NO_TEXT != 0 {
                    continue;
                }
                let styles = BOLD | DIM | ITALIC | UNDERLINE | INVERSE | STRIKE | HIDDEN;
                if (cell.fg, cell.bg, cell.flags & styles) != (pen.fg, pen.bg, pen.flags & styles) {
                    out.push_str("\x1b[0");
                    for (flag, code) in [(BOLD, 1), (DIM, 2), (ITALIC, 3), (UNDERLINE, 4), (INVERSE, 7), (HIDDEN, 8), (STRIKE, 9)] {
                        if cell.flags & flag != 0 {
                            out.push_str(&format!(";{code}"));
                        }
                    }
                    for (color, base) in [(cell.fg, 38), (cell.bg, 48)] {
                        match color {
                            Color::Default => {}
                            Color::Indexed(n) => out.push_str(&format!(";{base};5;{n}")),
                            Color::Rgb(r, g, b) => out.push_str(&format!(";{base};2;{r};{g};{b}")),
                        }
                    }
                    out.push('m');
                    pen = *cell;
                }
                if cell.link != link {
                    link = cell.link;
                    let target = self.links.get((link as usize).wrapping_sub(1)).map_or("", String::as_str);
                    let target: String = target.chars().filter(|c| !c.is_control()).collect();
                    out.push_str(&format!("\x1b]8;;{target}\x1b\\"));
                }
                let from = out.len();
                push_cell(&mut out, cell, &self.clusters);
                if out[from..].chars().any(char::is_control) {
                    out.truncate(from);
                    out.push(' ');
                }
            }
            along += row.cells.len();
            if !row.wrapped || last {
                // Plainly, so the new line is not filled with a colour.
                if (pen.fg, pen.bg, pen.flags) != (Color::Default, Color::Default, 0) {
                    out.push_str("\x1b[0m");
                    pen = Cell::default();
                }
                out.push_str("\r\n");
            }
        }
        if link != 0 {
            out.push_str("\x1b]8;;\x1b\\");
        }
        out.into_bytes()
    }

    /// Show a [`transcript`](Self::transcript) again in this (new)
    /// terminal, with a line under it saying so. Nothing in it is acted on:
    /// no replies are sent, no triggers fire, and one that is more than
    /// text (it should never be) is not shown at all.
    pub fn restore(&mut self, transcript: &[u8]) {
        if transcript.is_empty() {
            return;
        }
        let (cols, rows, limit) = (self.cols, self.rows, self.scrollback_limit);
        self.feed(transcript);
        self.feed("\x1b[0m\x1b]8;;\x1b\\\x1b[2m\u{2500}\u{2500} Session restored \u{2500}\u{2500}\x1b[0m\r\n".as_bytes());
        let odd = self.alt
            || self.tmux_mode
            || self.tmux_ended
            || self.sixel.is_some()
            || self.apc != Apc::None
            || self.multipart.is_some()
            || !self.placements.is_empty()
            || !self.title.is_empty()
            || !self.marks.is_empty()
            || self.badge.is_some()
            || !self.user_vars.is_empty()
            || self.cwd.is_some()
            || self.mouse_mode != 0
            || !self.cursor_visible;
        if odd {
            *self = Terminal::new(cols, rows);
            self.scrollback_limit = limit;
            return;
        }
        self.responses.clear();
        self.finished.clear();
        self.completed.clear();
        self.ran.clear();
        self.bell = false;
    }

    /// Column range of the word under `col` on line `id`.
    pub fn word_range(&self, id: i64, col: usize) -> (usize, usize) {
        let Some(row) = self.line(id) else { return (col, col) };
        if row.cells.is_empty() {
            return (col, col);
        }
        let col = col.min(row.cells.len() - 1);
        let class = |c: &Cell| -> u8 {
            if c.c == ' ' && c.flags & WIDE_CONT == 0 {
                0
            } else if c.c.is_alphanumeric() || "_-./~:@%+#?&=".contains(c.c) || c.flags & WIDE_CONT != 0
            {
                1
            } else {
                2
            }
        };
        let k = class(&row.cells[col]);
        if k == 2 {
            return (col, col);
        }
        let (mut a, mut b) = (col, col);
        while a > 0 && class(&row.cells[a - 1]) == k {
            a -= 1;
        }
        while b + 1 < row.cells.len() && class(&row.cells[b + 1]) == k {
            b += 1;
        }
        (a, b)
    }

    /// Text between two positions (inclusive), honouring soft wraps.
    /// What a double-click on `col` of line `id` selects (smart
    /// selection): a whole URL or hyperlink; a quoted string or bracketed
    /// group, when it is the quote or bracket that was clicked; otherwise
    /// the word, without the punctuation that ends a sentence around it.
    /// Unlike [`word_range`](Self::word_range) it follows text that wraps
    /// onto further rows.
    pub fn smart_range(&self, id: i64, col: usize) -> (Pos, Pos) {
        let Some((pos, cells)) = self.logical_line(id, col) else { return ((id, col), (id, col)) };
        let (text, at) = line_text(&cells, &self.clusters);
        // Past the end of a wide character's second cell, so all of it shows.
        let whole = |(start, end): (Pos, Pos)| {
            let wide = self.line(end.0).and_then(|r| r.cells.get(end.1)).is_some_and(|c| c.flags & WIDE != 0);
            (start, (end.0, end.1 + wide as usize))
        };
        let Some(here) = at.iter().position(|p| *p == pos) else { return (pos, pos) };
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let Some(index) = chars.iter().position(|(byte, _)| *byte == here) else { return (pos, pos) };
        let span = |a: usize, b: usize| whole((at[chars[a].0], at[chars[b].0]));
        let c = chars[index].1;

        if c != ' ' {
            if let Some(link) = self.link_at(pos.0, pos.1) {
                return whole((link.start, link.end));
            }
        }
        // A quote: through the one it pairs with. The quotes before it say
        // whether it opens or closes.
        if matches!(c, '"' | '\'' | '`') {
            let same = |i: &usize| chars[*i].1 == c;
            let other = if (0..index).filter(same).count() % 2 == 0 {
                (index + 1..chars.len()).find(same)
            } else {
                (0..index).rev().find(same)
            };
            // (An apostrophe inside a word is no quote.)
            let apostrophe = c == '\'' && index > 0 && chars[index - 1].1.is_alphanumeric() && chars.get(index + 1).is_some_and(|n| n.1.is_alphanumeric());
            if let (Some(other), false) = (other, apostrophe) {
                return span(index.min(other), index.max(other));
            }
        }
        // A bracket: through its partner, counting the ones nested between.
        const PAIRS: [(char, char); 4] = [('(', ')'), ('[', ']'), ('{', '}'), ('<', '>')];
        if let Some((open, close)) = PAIRS.iter().find(|(open, close)| c == *open || c == *close) {
            let forward = c == *open;
            let mut depth = 0i32;
            let mut walk: Box<dyn Iterator<Item = usize>> = if forward { Box::new(index..chars.len()) } else { Box::new((0..=index).rev()) };
            let partner = walk.find(|i| {
                let ch = chars[*i].1;
                depth += (ch == if forward { *open } else { *close }) as i32 - (ch == if forward { *close } else { *open }) as i32;
                depth == 0
            });
            if let Some(partner) = partner {
                return span(index.min(partner), index.max(partner));
            }
        }
        // A word, or the run of blanks between two.
        let class = |c: char| -> u8 {
            if c == ' ' {
                0
            } else if c.is_alphanumeric() || "_-./~:@%+#?&=".contains(c) {
                1
            } else {
                2
            }
        };
        let k = class(c);
        if k == 2 {
            return span(index, index);
        }
        let (mut a, mut b) = (index, index);
        while a > 0 && class(chars[a - 1].1) == k {
            a -= 1;
        }
        while b + 1 < chars.len() && class(chars[b + 1].1) == k {
            b += 1;
        }
        // "see src/main.rs:12." is about `src/main.rs:12`.
        if k == 1 {
            let mut end = b;
            while end > a && ".:?=&".contains(chars[end].1) {
                end -= 1;
            }
            if index <= end && (end > a || !".:?=&".contains(chars[end].1)) {
                b = end;
            }
        }
        span(a, b)
    }

    pub fn selection_text(&self, start: Pos, end: Pos) -> String {
        let mut out = String::new();
        for id in start.0..=end.0 {
            let Some(row) = self.line(id) else { continue };
            let from = if id == start.0 { start.1 } else { 0 };
            let to = if id == end.0 { end.1.saturating_add(1) } else { usize::MAX };
            let to = to.min(row.cells.len());
            let mut line = String::new();
            for cell in row.cells.iter().take(to).skip(from).filter(|c| c.flags & NO_TEXT == 0) {
                push_cell(&mut line, cell, &self.clusters);
            }
            let reaches_end = to == row.cells.len();
            if reaches_end && !row.wrapped {
                line.truncate(line.trim_end_matches(' ').len());
            }
            out.push_str(&line);
            if id != end.0 && !(row.wrapped && reaches_end) {
                out.push('\n');
            }
        }
        out
    }

    // ---- search -----------------------------------------------------------

    /// Every match of `pattern` in the buffer (history and screen), oldest
    /// first, as inclusive cell ranges. A soft-wrapped line is searched as
    /// one line, without its trailing blanks; empty matches are skipped.
    pub fn search(&self, pattern: &regex::Regex) -> Vec<(Pos, Pos)> {
        /// Keeps a pattern like `.` from using unbounded memory.
        const MAX_MATCHES: usize = 100_000;
        let mut found = Vec::new();
        let first = self.total_pushed - self.scrollback.len() as i64;
        let last = self.total_pushed + self.rows as i64;
        // One logical line at a time: its text and the cell behind each byte.
        let mut text = String::new();
        let mut at: Vec<Pos> = Vec::new();
        for id in first..last {
            let Some(row) = self.line(id) else { continue };
            for (x, cell) in row.cells.iter().enumerate() {
                if cell.flags & NO_TEXT == 0 {
                    push_cell(&mut text, cell, &self.clusters);
                    at.resize(text.len(), (id, x));
                }
            }
            if row.wrapped && id + 1 < last {
                continue;
            }
            text.truncate(text.trim_end_matches(' ').len());
            for m in pattern.find_iter(&text).filter(|m| !m.is_empty()) {
                let end = at[m.end() - 1];
                // Cover the second half of a trailing wide character.
                let wide = self.line(end.0).is_some_and(|r| r.cells[end.1].flags & WIDE != 0);
                found.push((at[m.start()], (end.0, end.1 + wide as usize)));
            }
            if found.len() >= MAX_MATCHES {
                found.truncate(MAX_MATCHES);
                break;
            }
            text.clear();
            at.clear();
        }
        found
    }

    // ---- inline images ----------------------------------------------------

    /// Handle iTerm2's `OSC 1337` file sequences. `payload` is everything
    /// after `1337;`.
    fn file_sequence(&mut self, payload: &[u8]) {
        /// Largest multi-part transfer accepted, in base64 bytes.
        const MAX_TRANSFER: usize = 256 << 20;
        let after = |prefix: &str| payload.strip_prefix(prefix.as_bytes());
        // Short text sent in base64, with control characters dropped.
        let text = |data: &[u8], max: usize| -> Option<String> {
            use base64::Engine;
            if data.len() > 4 * max {
                return None;
            }
            let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
            Some(String::from_utf8_lossy(&bytes).chars().filter(|c| !c.is_control()).take(max).collect())
        };
        if let Some(format) = after("SetBadgeFormat=") {
            if let Some(format) = text(format, 256) {
                self.badge = Some(format);
            }
        } else if let Some(pair) = after("SetUserVar=") {
            let Some(eq) = pair.iter().position(|b| *b == b'=') else { return };
            let name = String::from_utf8_lossy(&pair[..eq]).into_owned();
            let plain = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            // A bounded number of variables, of bounded size.
            let room = self.user_vars.len() < 64 || self.user_vars.contains_key(&name);
            if let (true, true, Some(value)) = (plain, room, text(&pair[eq + 1..], 256)) {
                self.user_vars.insert(name, value);
            }
        } else if let Some(place) = after("RemoteHost=") {
            // user@host, as iTerm2's shell integration sends it.
            let place: String = String::from_utf8_lossy(place).chars().filter(|c| !c.is_control()).take(128).collect();
            if let Some((user, host)) = place.split_once('@') {
                let host = host.strip_suffix(".local").unwrap_or(host);
                self.user = (!user.is_empty()).then(|| user.to_string());
                self.host = (!host.is_empty()).then(|| host.to_string());
            }
        } else if let Some(args) = after("AddAnnotation=").or_else(|| after("AddHiddenAnnotation=")) {
            // `length|message`, or `message[|length[|x|y]]` (iTerm2).
            let args = String::from_utf8_lossy(args).into_owned();
            let parts: Vec<&str> = args.splitn(4, '|').collect();
            let number = |s: Option<&&str>| s.and_then(|s| s.trim().parse::<usize>().ok());
            let (len, text, at) = match number(parts.first()) {
                Some(len) if parts.len() > 1 => (Some(len), args[args.find('|').unwrap() + 1..].to_string(), None),
                _ => {
                    let at = number(parts.get(2)).zip(number(parts.get(3)));
                    (number(parts.get(1)), parts[0].to_string(), at)
                }
            };
            if self.alt {
                return;
            }
            let start = match at {
                Some((x, y)) if x < self.cols && y < self.rows => self.to_logical((self.total_pushed + y as i64, x)),
                Some(_) => None,
                // At the cursor; past the end of a row, on the next one.
                None => self.to_logical((self.cursor_line(), self.x)).map(|(line, offset)| (line, offset + self.wrap_pending as usize)),
            };
            let len = len.unwrap_or(self.cols.saturating_sub(self.x)).clamp(1, MAX_NOTE_CELLS);
            if let Some((line, offset)) = start {
                self.put_note(Note { line, offset, len, text: clean_note(&text) });
            }
        } else if let Some(dir) = after("CurrentDir=") {
            let dir: String = String::from_utf8_lossy(dir).chars().filter(|c| !c.is_control()).take(4096).collect();
            if dir.starts_with('/') {
                self.cwd = Some(dir);
            }
        } else if let Some(rest) = after("File=") {
            let Some(colon) = rest.iter().position(|b| *b == b':') else { return };
            let args = String::from_utf8_lossy(&rest[..colon]).into_owned();
            self.show_image(&args, &rest[colon + 1..]);
        } else if let Some(args) = after("MultipartFile=") {
            self.multipart = Some((String::from_utf8_lossy(args).into_owned(), Vec::new()));
        } else if let Some(part) = after("FilePart=") {
            match &mut self.multipart {
                Some((_, data)) if data.len() + part.len() <= MAX_TRANSFER => data.extend_from_slice(part),
                _ => self.multipart = None,
            }
        } else if payload == b"FileEnd" {
            if let Some((args, data)) = self.multipart.take() {
                self.show_image(&args, &data);
            }
        }
    }

    /// Decode an image and put it at the cursor. Files not marked for
    /// inline display (downloads) are ignored: nothing is ever written to
    /// disk.
    fn show_image(&mut self, args: &str, base64: &[u8]) {
        let args = crate::images::parse_args(args);
        if !args.inline {
            return;
        }
        let decoded = crate::images::decode_base64(base64).and_then(|bytes| crate::images::decode_animated(&bytes));
        let Some((image, animation)) = decoded else { return };
        if self.wrap_pending {
            self.x = 0;
            self.linefeed();
        }
        let (cw, ch) = (self.cell_px.0.max(1.0), self.cell_px.1.max(1.0));
        let room = (self.cols - self.x) as f32 * cw;
        let natural = (image.width as f32, image.height as f32);
        let (w, h) = crate::images::display_size(&args, natural, (cw, ch), (self.cols, self.rows), room, self.px_scale);
        self.place_image(std::sync::Arc::new(image), (w / cw, h / ch), After::Beside, (0, 0));
        if let (Some(animation), Some(placement)) = (animation, self.placements.last_mut()) {
            placement.animation = Some((std::sync::Arc::new(animation), std::time::Instant::now()));
        }
    }

    /// Put an image at the cursor, `extent` cells in size: the cells of its
    /// block are marked as covered and the cursor moves as `after` says.
    fn place_image(
        &mut self,
        image: std::sync::Arc<crate::images::Image>,
        extent: (f32, f32),
        after: After,
        kitty: (u32, u32),
    ) {
        if self.wrap_pending && after != After::Stay {
            self.x = 0;
            self.linefeed();
        }
        let cols = (extent.0.ceil() as usize).clamp(1, self.cols - self.x);
        let mut rows = (extent.1.ceil() as usize).clamp(1, 1000);
        if after == After::Stay {
            rows = rows.min(self.rows - self.y);
        }

        // Forget images that have scrolled out of history, and the oldest
        // ones if they add up to too much.
        let first = self.total_pushed - self.scrollback.len() as i64;
        self.placements.retain(|p| p.line + p.rows as i64 > first);
        let mut bytes = image.rgba.len();
        let keep = self.placements.iter().rev().take_while(|p| {
            bytes += p.bytes();
            bytes <= MAX_IMAGE_BYTES
        });
        let drop = self.placements.len() - keep.count();
        self.placements.drain(..drop);

        let (col, start) = (self.x, self.y);
        let line = self.cursor_line();
        let covered = Cell { flags: IMAGE, ..Cell::default() };
        for row in 0..rows {
            let y = if after == After::Stay { start + row } else { self.y };
            self.y = y;
            self.clear_wide_at(col);
            self.clear_wide_at(col + cols - 1);
            self.screen[y].cells[col..col + cols].fill(covered);
            if row + 1 < rows && after != After::Stay {
                self.linefeed();
            }
        }
        self.joinable = None;
        match after {
            After::Stay => (self.x, self.y) = (col, start),
            After::Below => {
                self.x = 0;
                self.linefeed();
            }
            After::Beside if col + cols >= self.cols => {
                self.x = self.cols - 1;
                self.wrap_pending = self.autowrap;
            }
            After::Beside => self.x = col + cols,
        }
        self.placements.push(Placement { image, line, col, cols, rows, extent, kitty, animation: None });
    }

    /// Take placements away, uncovering their cells.
    fn remove_placements(&mut self, doomed: impl Fn(&Placement) -> bool) {
        let first = self.total_pushed - self.scrollback.len() as i64;
        let mut kept = Vec::with_capacity(self.placements.len());
        for p in std::mem::take(&mut self.placements) {
            if !doomed(&p) {
                kept.push(p);
                continue;
            }
            for id in p.line.max(first)..p.line + p.rows as i64 {
                let row = if id < self.total_pushed {
                    self.scrollback.get_mut((id - first) as usize)
                } else {
                    self.screen.get_mut((id - self.total_pushed) as usize)
                };
                let Some(row) = row else { continue };
                let end = (p.col + p.cols).min(row.cells.len());
                for cell in &mut row.cells[p.col.min(end)..end] {
                    if cell.flags & IMAGE != 0 {
                        *cell = Cell::default();
                    }
                }
            }
        }
        self.placements = kept;
    }

    /// Write a notice of our own onto the screen, bypassing the parser (which
    /// may be in the middle of something, as in tmux mode).
    pub fn notice(&mut self, text: &str) {
        self.joinable = None;
        if self.x > 0 {
            self.x = 0;
            self.linefeed();
        }
        let pen = std::mem::replace(&mut self.pen, Cell { flags: DIM, ..Cell::default() });
        for line in text.lines() {
            line.chars().for_each(|c| self.print(c));
            self.wrap_pending = false;
            self.x = 0;
            self.linefeed();
        }
        self.pen = pen;
        self.joinable = None;
    }

    // ---- sixel -------------------------------------------------------------

    /// A sixel image has arrived whole: show it at the cursor, one image
    /// pixel per screen pixel.
    fn show_sixel(&mut self, decoder: crate::sixel::Decoder) {
        let Some((width, height, rgba)) = decoder.finish() else { return };
        let image = std::sync::Arc::new(crate::images::from_rgba(width, height, rgba));
        let (cw, ch) = (self.cell_px.0.max(1.0), self.cell_px.1.max(1.0));
        self.place_image(image, (width as f32 / cw, height as f32 / ch), After::Below, (0, 0));
    }

    // ---- kitty graphics ---------------------------------------------------

    /// Handle one kitty graphics command (the text after `ESC _ G`).
    fn kitty_graphics(&mut self, data: &[u8]) {
        /// Most image data kept for later display.
        const MAX_STORED: usize = 256 << 20;
        let split = data.iter().position(|b| *b == b';').unwrap_or(data.len());
        let (control, payload) = (&data[..split], &data[(split + 1).min(data.len())..]);
        let mut command = crate::kitty::parse(control);

        // Data sent in chunks: the first carries the keys, the rest only
        // say whether more follow.
        let payload = match self.kitty_chunks.take() {
            Some((first, mut so_far)) => {
                if so_far.len() + payload.len() <= MAX_STORED {
                    so_far.extend_from_slice(payload);
                }
                let more = command.more;
                command = first;
                if more {
                    self.kitty_chunks = Some((command, so_far));
                    return;
                }
                so_far
            }
            None if command.more => {
                self.kitty_chunks = Some((command, payload.to_vec()));
                return;
            }
            None => payload.to_vec(),
        };

        let result = match command.action {
            b'q' => crate::kitty::decode(&command, &payload).map(|_| ()),
            b't' | b'T' => crate::kitty::decode(&command, &payload).map(|image| {
                let image = std::sync::Arc::new(image);
                if command.id == 0 && command.number > 0 {
                    // Asked for by number: we choose the id and report it.
                    command.id = self.kitty_images.iter().map(|(id, _)| *id).max().unwrap_or(0) + 1;
                }
                if command.id != 0 {
                    self.kitty_images.retain(|(id, _)| *id != command.id);
                    self.kitty_images.push((command.id, image.clone()));
                    let mut bytes = 0;
                    let keep = self.kitty_images.iter().rev().take_while(|(_, i)| {
                        bytes += i.rgba.len();
                        bytes <= MAX_STORED
                    });
                    let drop = self.kitty_images.len() - keep.count();
                    self.kitty_images.drain(..drop);
                }
                if command.action == b'T' {
                    self.kitty_display(&command, image);
                }
            }),
            b'p' => match self.kitty_images.iter().find(|(id, _)| *id == command.id) {
                Some((_, image)) => {
                    let image = image.clone();
                    self.kitty_display(&command, image);
                    Ok(())
                }
                None => Err("ENOENT:no image with that id"),
            },
            b'd' => {
                self.kitty_delete(&command);
                return;
            }
            // Animation and anything newer.
            _ => Err("ENOTSUP:unsupported action"),
        };

        // Replies are only sent to commands that name an image.
        if command.id == 0 && command.number == 0 {
            return;
        }
        let message = match result {
            Ok(()) if command.quiet == 0 => "OK",
            Err(error) if command.quiet < 2 => error,
            _ => return,
        };
        let mut keys = format!("i={}", command.id);
        if command.number > 0 {
            keys.push_str(&format!(",I={}", command.number));
        }
        if command.placement > 0 {
            keys.push_str(&format!(",p={}", command.placement));
        }
        self.responses.extend_from_slice(format!("\x1b_G{keys};{message}\x1b\\").as_bytes());
    }

    /// Show a kitty image at the cursor.
    fn kitty_display(&mut self, command: &crate::kitty::Command, image: std::sync::Arc<crate::images::Image>) {
        let image = crate::kitty::crop(&image, command.source);
        let (cw, ch) = (self.cell_px.0.max(1.0), self.cell_px.1.max(1.0));
        let (w, h) = (image.width as f32, image.height as f32);
        // A size in cells if given (one of them keeps the picture's shape),
        // otherwise one image pixel per screen pixel.
        let extent = match (command.cols as f32, command.rows as f32) {
            (c, r) if c > 0.0 && r > 0.0 => (c, r),
            (c, _) if c > 0.0 => (c, c * cw * h / w / ch),
            (_, r) if r > 0.0 => (r * ch * w / h / cw, r),
            _ => (w / cw, h / ch),
        };
        // Showing an image again with the same ids moves it.
        if command.id != 0 && command.placement != 0 {
            let ids = (command.id, command.placement);
            self.remove_placements(|p| p.kitty == ids);
        }
        let after = if command.keep_cursor { After::Stay } else { After::Beside };
        self.place_image(image, extent, after, (command.id, command.placement));
    }

    fn kitty_delete(&mut self, command: &crate::kitty::Command) {
        let (top, bottom) = (self.total_pushed, self.total_pushed + self.rows as i64);
        let on_screen = move |p: &Placement| p.line < bottom && p.line + p.rows as i64 > top;
        let (id, placement) = (command.id, command.placement);
        let cursor = (self.cursor_line(), self.x);
        match command.delete.to_ascii_lowercase() {
            b'i' => self.remove_placements(|p| p.kitty.0 == id && (placement == 0 || p.kitty.1 == placement)),
            b'c' => self.remove_placements(|p| {
                (p.line..p.line + p.rows as i64).contains(&cursor.0) && (p.col..p.col + p.cols).contains(&cursor.1)
            }),
            // "All": everything visible. Other selectors are treated the
            // same way rather than leaving images behind.
            _ => self.remove_placements(on_screen),
        }
        // An uppercase selector also frees the image data.
        if command.delete.is_ascii_uppercase() {
            match command.delete {
                b'I' => self.kitty_images.retain(|(stored, _)| *stored != id),
                _ => self.kitty_images.clear(),
            }
        }
    }

    // ---- clusters ---------------------------------------------------------

    /// The full text of a cell that holds several code points.
    pub fn cluster(&self, cell: &Cell) -> Option<&str> {
        self.clusters.get((cell.cluster as usize).wrapping_sub(1)).map(String::as_str)
    }

    /// Try to add `c` to the character printed just before it, as part of
    /// the same grapheme: combining marks, variation selectors, skin tones,
    /// the second half of a flag, and anything after a zero-width joiner.
    /// Returns whether it was taken.
    fn join(&mut self, c: char, width: usize) -> bool {
        let Some((x, y)) = self.joinable else { return false };
        let Some(base) = self.screen.get(y).and_then(|row| row.cells.get(x)).copied() else { return false };
        let mut text = self.cluster(&base).map_or_else(|| base.c.to_string(), str::to_string);
        let flag = is_regional_indicator(c) && is_regional_indicator(base.c) && text.chars().count() == 1;
        if !(width == 0 || text.ends_with('\u{200d}') || is_emoji_modifier(c) || flag) {
            return false;
        }
        // Whatever happens, `c` is not a character of its own.
        if text.chars().count() >= MAX_CLUSTER {
            return true;
        }
        text.push(c);
        let id = match self.cluster_ids.get(&text) {
            Some(id) => *id,
            None if self.clusters.len() < u16::MAX as usize => {
                self.clusters.push(text.clone());
                self.cluster_ids.insert(text, self.clusters.len() as u16);
                self.clusters.len() as u16
            }
            None => return true,
        };
        let row = &mut self.screen[y].cells;
        row[x].cluster = id;
        // Two regional indicators were counted as one column each; the flag
        // they make is one wide character. So is a narrow character turned
        // into an emoji by the variation selector (keycaps, hearts).
        let widens = flag || c == '\u{fe0f}';
        if widens && base.flags & WIDE == 0 && x + 1 < self.cols && !self.wrap_pending {
            row[x].flags |= WIDE;
            row[x + 1] = Cell { c: ' ', cluster: 0, flags: (base.flags & !WIDE) | WIDE_CONT, ..base };
            if self.x + 1 >= self.cols {
                self.x = self.cols - 1;
                self.wrap_pending = self.autowrap;
            } else {
                self.x += 1;
            }
        }
        true
    }

    // ---- shell integration -----------------------------------------------

    /// Handle an OSC 133 mark. Shells and prompt themes may both send them,
    /// so repeats are harmless.
    fn shell_mark(&mut self, kind: u8, status: Option<i32>, redraws: bool, command: Option<String>) {
        if self.alt {
            return;
        }
        let line = self.cursor_line();
        match kind {
            // Prompt start. A prompt redrawn before any command ran is the
            // same prompt.
            b'A' => {
                let first = self.total_pushed - self.scrollback.len() as i64;
                let stale = self.marks.iter().take_while(|m| m.prompt < first).count();
                self.marks.drain(..stale.max(self.marks.len().saturating_sub(MAX_MARKS)));
                match self.marks.last_mut() {
                    Some(mark) if mark.output.is_none() => (mark.prompt, mark.redraws) = (line, redraws),
                    _ => self.marks.push(Mark { prompt: line, output: None, end: None, exit: None, redraws, started: None, input: None, command: None, at: 0 }),
                }
            }
            // The prompt ends: what is typed starts here.
            b'B' => {
                let at = (line, self.x);
                if let Some(mark) = self.marks.last_mut().filter(|m| m.output.is_none()) {
                    mark.input = Some(at);
                }
            }
            // The command starts running: its output begins here.
            b'C' => {
                self.commands_seen = true;
                // The command as the shell gave it, or else as it reads on
                // the screen between the prompt and here.
                let typed = self.marks.last().filter(|m| m.end.is_none() && m.command.is_none()).and_then(|m| m.input);
                let read = typed.filter(|from| *from < (line, self.x) && line - from.0 < 50).map(|from| {
                    let to = if self.x > 0 { (line, self.x - 1) } else { (line - 1, usize::MAX) };
                    self.selection_text(from, to)
                });
                // One typed after a space is, by the shells' own custom, not
                // for any history.
                let command = command.or(read).filter(|c| !c.starts_with(' ')).map(|c| clean_command(&c)).filter(|c| !c.is_empty());
                if let Some(mark) = self.marks.last_mut().filter(|m| m.end.is_none()) {
                    if mark.output.is_none() {
                        mark.started = Some(std::time::Instant::now());
                        mark.at = crate::clock::now();
                    }
                    mark.output = Some(line.max(mark.prompt));
                    if command.is_some() {
                        mark.command = command;
                    }
                }
            }
            // The command finished.
            b'D' => {
                let open = self.marks.last_mut().filter(|m| m.output.is_some() && m.end.is_none());
                if let Some(mark) = open {
                    // A cursor left mid-line means the output's last line
                    // had no newline; it still belongs to the output.
                    let partial = self.x > 0;
                    mark.end = Some((line + partial as i64).max(mark.output.unwrap_or(line)));
                    mark.exit = status;
                    self.commands_done = (self.commands_done.0 + 1, status);
                    let took = mark.started.map_or(std::time::Duration::ZERO, |t| t.elapsed());
                    if self.completed.len() < 100 {
                        self.completed.push((status, took));
                    }
                    if let (Some(command), true) = (mark.command.clone(), self.ran.len() < 100) {
                        self.ran.push(Ran { command, exit: status, took, at: mark.at, dir: self.cwd.clone() });
                    }
                }
            }
            _ => {}
        }
    }

    /// The nearest prompt above line `id`.
    pub fn mark_before(&self, id: i64) -> Option<i64> {
        self.marks.iter().rev().map(|m| m.prompt).find(|p| *p < id)
    }

    /// The nearest prompt below line `id`.
    pub fn mark_after(&self, id: i64) -> Option<i64> {
        self.marks.iter().map(|m| m.prompt).find(|p| *p > id)
    }

    /// First and last line of the output of the most recent command that
    /// has finished and printed something.
    pub fn last_output(&self) -> Option<(i64, i64)> {
        let first = self.total_pushed - self.scrollback.len() as i64;
        self.marks.iter().rev().find_map(|m| {
            let (start, end) = (m.output?.max(first), m.end?);
            (end > start).then_some((start, end - 1))
        })
    }

    /// Scroll so that line `id` is the first one shown.
    pub fn scroll_to_top_line(&mut self, id: i64) {
        let offset = self.total_pushed - id;
        self.display_offset = offset.clamp(0, self.scrollback.len() as i64) as usize;
    }

    /// Before the width changes while the shell sits at its prompt: blank
    /// the prompt, keeping its rows. On a resize the shell moves up by the
    /// height the prompt had when it was printed and prints it again; if the
    /// old prompt were rewrapped to a different height first, the shell
    /// would start in the wrong place and leave pieces of it behind.
    fn clear_prompt_for_redraw(&mut self) {
        let Some(mark) = self.marks.last() else { return };
        let at_prompt = mark.output.is_none() && mark.redraws && self.commands_seen && !self.alt;
        let top = mark.prompt - self.total_pushed;
        if !at_prompt || top < 0 || top as usize > self.y {
            return;
        }
        let top = top as usize;
        for row in &mut self.screen[top..] {
            *row = Row::new(self.cols, Cell::default());
        }
        if top > 0 {
            self.screen[top - 1].wrapped = false;
        }
        self.x = 0;
        self.wrap_pending = false;
    }

    // ---- lines, for triggers ---------------------------------------------

    /// Lines finished since the last call, oldest first.
    pub fn take_finished(&mut self) -> Vec<i64> {
        let mut lines = std::mem::take(&mut self.finished);
        lines.dedup();
        lines
    }

    /// Id of the line the cursor is on.
    pub fn cursor_line(&self) -> i64 {
        self.total_pushed + self.y as i64
    }

    // ---- annotations --------------------------------------------------------

    /// Where a cell is in its soft-wrapped line: the line's first row, and
    /// how many cells in.
    pub fn to_logical(&self, (id, col): Pos) -> Option<(i64, usize)> {
        self.line(id)?;
        let mut first = id;
        let mut offset = col;
        while id - first < 4096 {
            match self.line(first - 1) {
                Some(row) if row.wrapped => {
                    first -= 1;
                    offset += row.cells.len();
                }
                _ => break,
            }
        }
        Some((first, offset))
    }

    /// The cell `offset` cells into the soft-wrapped line starting at row
    /// `line` (the line's last cell, if it is shorter).
    pub fn from_logical(&self, line: i64, mut offset: usize) -> Option<Pos> {
        let mut id = line;
        loop {
            let row = self.line(id)?;
            let len = row.cells.len().max(1);
            if offset < len || !row.wrapped || self.line(id + 1).is_none() {
                return Some((id, offset.min(len - 1)));
            }
            offset -= len;
            id += 1;
        }
    }

    /// Each note's first and last cell, for those still in the history.
    pub fn note_spans(&self) -> Vec<(Pos, Pos)> {
        if self.alt {
            return Vec::new();
        }
        let span = |n: &Note| Some((self.from_logical(n.line, n.offset)?, self.from_logical(n.line, n.offset + n.len - 1)?));
        self.notes.iter().filter_map(span).collect()
    }

    /// The note on a cell, if any (the newest, where notes overlap).
    pub fn note_at(&self, pos: Pos) -> Option<&Note> {
        if self.alt {
            return None;
        }
        let (line, offset) = self.to_logical(pos)?;
        self.notes.iter().rev().find(|n| n.line == line && offset >= n.offset && offset < n.offset + n.len)
    }

    /// Note `text` on the cells from `start` to `end` (as far as the end of
    /// `start`'s soft-wrapped line), replacing notes it overlaps; with no
    /// text, just remove those.
    pub fn annotate(&mut self, start: Pos, end: Pos, text: &str) -> bool {
        if self.alt {
            return false;
        }
        let (Some((line, from)), Some((end_line, to))) = (self.to_logical(start), self.to_logical(end)) else { return false };
        let to = if end_line == line {
            to
        } else {
            // To the end of the first line.
            let mut id = line;
            let mut total = 0;
            while let Some(row) = self.line(id) {
                total += row.cells.len();
                if !row.wrapped {
                    break;
                }
                id += 1;
            }
            total.saturating_sub(1)
        };
        if to < from {
            return false;
        }
        let len = to - from + 1;
        self.notes.retain(|n| n.line != line || n.offset + n.len <= from || n.offset >= from + len);
        let text = clean_note(text);
        if !text.is_empty() {
            self.put_note(Note { line, offset: from, len: len.min(MAX_NOTE_CELLS), text });
        }
        true
    }

    fn put_note(&mut self, note: Note) {
        if note.text.is_empty() {
            return;
        }
        let first = self.total_pushed - self.scrollback.len() as i64;
        self.notes.retain(|n| n.line >= first && !(n.line == note.line && n.offset == note.offset));
        self.notes.push(note);
        let excess = self.notes.len().saturating_sub(MAX_NOTES);
        self.notes.drain(..excess);
    }

    /// The text of the soft-wrapped line through row `id`, without trailing
    /// blanks, and the cell behind each of its bytes.
    pub fn line_text_at(&self, id: i64) -> Option<(String, Vec<Pos>)> {
        let (_, cells) = self.logical_line(id, 0)?;
        let (mut text, mut at) = line_text(&cells, &self.clusters);
        text.truncate(text.trim_end_matches(' ').len());
        at.truncate(text.len());
        Some((text, at))
    }

    /// Recolour the cells from `start` to `end` (inclusive).
    pub fn paint(&mut self, start: Pos, end: Pos, fg: Option<Color>, bg: Option<Color>) {
        let first = self.total_pushed - self.scrollback.len() as i64;
        for id in start.0..=end.0 {
            let row = if id < first {
                continue;
            } else if id < self.total_pushed {
                self.scrollback.get_mut((id - first) as usize)
            } else {
                self.screen.get_mut((id - self.total_pushed) as usize)
            };
            let Some(row) = row else { continue };
            let from = if id == start.0 { start.1 } else { 0 };
            let mut to = if id == end.0 { end.1 + 1 } else { row.cells.len() };
            // Take the second half of a wide character along.
            if row.cells.get(to).is_some_and(|c| c.flags & WIDE_CONT != 0) {
                to += 1;
            }
            let to = to.min(row.cells.len());
            for cell in &mut row.cells[from.min(to)..to] {
                if let Some(fg) = fg {
                    cell.fg = fg;
                    // The new colours are meant literally.
                    cell.flags &= !(INVERSE | DIM | HIDDEN);
                }
                if let Some(bg) = bg {
                    cell.bg = bg;
                    cell.flags &= !INVERSE;
                }
            }
        }
    }

    // ---- links ------------------------------------------------------------

    /// The link under a cell: an explicit hyperlink (OSC 8) if the program
    /// made one, otherwise a URL found in the text. Both may run over
    /// soft-wrapped rows.
    pub fn link_at(&self, id: i64, col: usize) -> Option<Link> {
        let (pos, cells) = self.logical_line(id, col)?;
        let link = self.line(pos.0)?.cells[pos.1].link;
        if link != 0 {
            let target = self.links.get(link as usize - 1)?.clone();
            let here = cells.iter().position(|(p, _)| *p == pos)?;
            let same = |i: &usize| cells[*i].1.link == link;
            let start = (0..=here).rev().take_while(same).last()?;
            let end = (here..cells.len()).take_while(same).last()?;
            return Some(Link { target, start: cells[start].0, end: cells[end].0, path: false, line: 0, column: 0 });
        }

        let (text, at) = line_text(&cells, &self.clusters);
        url_pattern().find_iter(&text).find_map(|m| {
            let target = trim_url(m.as_str());
            let (start, end) = (at[m.start()], at[m.start() + target.len().checked_sub(1)?]);
            (start <= pos && pos <= end)
                .then(|| Link { target: target.to_string(), start, end, path: false, line: 0, column: 0 })
        })
    }

    /// The run of non-blank text under a cell, with the cell behind each of
    /// its bytes. It may run over soft-wrapped rows.
    #[cfg(test)]
    pub fn word_at(&self, id: i64, col: usize) -> Option<(String, Vec<Pos>)> {
        self.word_in_line(id, col).map(|(word, cells, _)| (word, cells))
    }

    /// Like [`Self::word_at`], plus the rest of the line after the word.
    pub fn word_in_line(&self, id: i64, col: usize) -> Option<(String, Vec<Pos>, String)> {
        let (pos, cells) = self.logical_line(id, col)?;
        let (text, at) = line_text(&cells, &self.clusters);
        let here = at.iter().position(|p| *p == pos)?;
        let blank = |i: usize| text.as_bytes()[i] == b' ';
        if blank(here) {
            return None;
        }
        let start = (0..here).rev().find(|i| blank(*i)).map_or(0, |i| i + 1);
        let end = (here..text.len()).find(|i| blank(*i)).unwrap_or(text.len());
        Some((text[start..end].to_string(), at[start..end].to_vec(), text[end..].to_string()))
    }

    /// The cells of the soft-wrapped line through `(id, col)`, in order, and
    /// that position snapped to the start of its character.
    fn logical_line(&self, id: i64, col: usize) -> Option<(Pos, Vec<(Pos, &Cell)>)> {
        /// How far to follow soft wraps in each direction.
        const REACH: i64 = 64;
        let row = self.line(id)?;
        let mut col = col.min(row.cells.len().checked_sub(1)?);
        if row.cells[col].flags & WIDE_CONT != 0 && col > 0 {
            col -= 1;
        }
        let wrapped = |id: i64| self.line(id).is_some_and(|r| r.wrapped);
        let (mut first, mut last) = (id, id);
        while id - first < REACH && wrapped(first - 1) {
            first -= 1;
        }
        while last - id < REACH && wrapped(last) && self.line(last + 1).is_some() {
            last += 1;
        }
        let cells = (first..=last)
            .filter_map(|id| Some((id, self.line(id)?)))
            .flat_map(|(id, row)| row.cells.iter().enumerate().map(move |(x, cell)| ((id, x), cell)))
            .collect();
        Some(((id, col), cells))
    }

    /// Scroll so that line `id` is visible, centring it if it was not.
    pub fn reveal_line(&mut self, id: i64) {
        let top = self.top_id();
        if id < top || id >= top + self.rows as i64 {
            let offset = self.total_pushed - id + self.rows as i64 / 2;
            self.display_offset = offset.clamp(0, self.scrollback.len() as i64) as usize;
        }
    }

    // ---- resize -----------------------------------------------------------

    /// Change the grid size. A new width rewraps every line of the normal
    /// screen and its history, so text that was wrapped flows to fit; a new
    /// height trades lines with the history.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if cols == self.cols && rows == self.rows {
            return;
        }
        // The alternate screen belongs to a full-screen program, which
        // redraws itself: it is simply cropped or padded.
        let alternate = if self.alt { &mut self.screen } else { &mut self.other };
        for row in alternate.iter_mut() {
            row.cells.resize(cols, Cell::default());
        }
        alternate.resize(rows, Row::new(cols, Cell::default()));

        if cols != self.cols {
            self.clear_prompt_for_redraw();
        }
        // The normal screen's cursor: live, or saved while the alternate
        // screen is shown.
        let (x, y, pending) = if self.alt {
            (self.saved[0].x, self.saved[0].y, false)
        } else {
            (self.x, self.y, self.wrap_pending)
        };
        let (x, y, pending) = if cols != self.cols {
            self.reflow(cols, rows, (x, y), pending)
        } else {
            (x, self.trade_rows(rows, y), pending)
        };

        self.cols = cols;
        self.rows = rows;
        for s in &mut self.saved {
            s.x = s.x.min(cols - 1);
            s.y = s.y.min(rows - 1);
        }
        if self.alt {
            (self.saved[0].x, self.saved[0].y) = (x, y);
            self.x = self.x.min(cols - 1);
            self.y = self.y.min(rows - 1);
            self.wrap_pending = false;
        } else {
            (self.x, self.y, self.wrap_pending) = (x, y, pending);
        }
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.tabs = default_tabs(cols);
        self.display_offset = self.display_offset.min(self.scrollback.len());
    }

    /// Same width, new height: the normal screen trades lines with the
    /// history. Returns the cursor's new row.
    fn trade_rows(&mut self, rows: usize, mut y: usize) -> usize {
        let cols = self.cols;
        let primary = if self.alt { &mut self.other } else { &mut self.screen };
        if rows < self.rows {
            let mut excess = self.rows - rows;
            while excess > 0 && primary.len() - 1 > y && primary.last().unwrap().is_blank() {
                primary.pop();
                excess -= 1;
            }
            for _ in 0..excess {
                self.scrollback.push_back(primary.remove(0));
                self.total_pushed += 1;
                y = y.saturating_sub(1);
            }
        } else {
            let mut add = rows - self.rows;
            while add > 0 {
                let Some(mut row) = self.scrollback.pop_back() else { break };
                row.cells.resize(cols, Cell::default());
                primary.insert(0, row);
                self.total_pushed -= 1;
                y += 1;
                add -= 1;
            }
            for _ in 0..add {
                primary.push(Row::new(cols, Cell::default()));
            }
        }
        while self.scrollback.len() > self.scrollback_limit {
            self.scrollback.pop_front();
        }
        y.min(rows - 1)
    }

    /// New width: rewrap the history and the normal screen. Rows joined by a
    /// soft wrap are one line of text, which is cut again at the new width.
    /// The cursor, the scrolled view and the prompt marks stay on the text
    /// they were on. Returns the cursor's new position and whether it is
    /// waiting to wrap.
    fn reflow(&mut self, cols: usize, rows: usize, cursor: (usize, usize), pending: bool) -> (usize, usize, bool) {
        let mut screen = std::mem::take(if self.alt { &mut self.other } else { &mut self.screen });
        // Empty rows below the cursor are not text.
        while screen.len() > cursor.1 + 1 && screen.last().is_some_and(|r| r.is_blank()) {
            screen.pop();
        }
        let history = self.scrollback.len();
        let first_id = self.total_pushed - history as i64;
        let mut old: Vec<Row> = self.scrollback.drain(..).chain(screen).collect();
        let cursor_row = history + cursor.1.min(old.len() - history - 1);

        // Where text ends on a row: after its last cell that is not blank.
        let content = |row: &Row| row.cells.iter().rposition(|c| *c != Cell::default()).map_or(0, |i| i + 1);

        let mut new: Vec<Row> = Vec::with_capacity(old.len());
        // For each old row, the new row its first cell is now on.
        let mut moved: Vec<usize> = Vec::with_capacity(old.len());
        let mut new_cursor = (0, 0, false);
        let mut cells: Vec<Cell> = Vec::new();
        let mut starts: Vec<usize> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();

        let mut i = 0;
        while i < old.len() {
            // Rows i..=j are one line of text.
            let mut j = i;
            while old[j].wrapped && j + 1 < old.len() {
                j += 1;
            }
            let has_cursor = (i..=j).contains(&cursor_row);
            // By far the most common case, a line that fits as it is, is
            // moved rather than rebuilt.
            // A row holding part of an image is cropped, never rewrapped:
            // the picture's rows must stay stacked.
            let whole = i == j
                && !has_cursor
                && (content(&old[i]) <= cols || old[i].cells.iter().any(|c| c.flags & IMAGE != 0));
            if whole {
                let mut row = std::mem::take(&mut old[i]);
                row.cells.truncate(cols);
                row.wrapped = false;
                moved.push(new.len());
                new.push(row);
                i += 1;
                continue;
            }

            cells.clear();
            starts.clear();
            // The rebuilt rows are as old as the line was.
            let stamp = old[i..=j].iter().map(|row| row.stamp).max().unwrap_or(0);
            for r in i..=j {
                starts.push(cells.len());
                let row = &old[r];
                let mut len = row.cells.len();
                if r == j {
                    len = content(row);
                } else if len > 0 && row.cells[len - 1].flags & GAP != 0 {
                    // A wide character that did not fit left a gap here.
                    len -= 1;
                }
                cells.extend_from_slice(&row.cells[..len]);
            }
            // Blanks before the cursor are part of the line being typed.
            let cursor_at = has_cursor.then(|| starts[cursor_row - i] + cursor.0 + pending as usize);
            if let Some(at) = cursor_at {
                if cells.len() < at {
                    cells.resize(at, Cell::default());
                }
            }

            let first_new = new.len();
            cuts.clear();
            let mut pos = 0;
            loop {
                cuts.push(pos);
                let mut end = (pos + cols).min(cells.len());
                // Keep both halves of a wide character on one row, leaving
                // a marked gap where it would have started.
                let split = end < cells.len() && cells[end].flags & WIDE_CONT != 0;
                if split {
                    end -= 1;
                }
                let mut row = Row { cells: cells[pos..end].to_vec(), wrapped: end < cells.len(), stamp };
                row.cells.resize(cols, Cell::default());
                if split {
                    row.cells[cols - 1].flags = GAP;
                }
                let more = row.wrapped;
                new.push(row);
                pos = end;
                if !more {
                    break;
                }
            }
            // The new row and column of a position in the line.
            let locate = |at: usize| {
                let row = cuts.partition_point(|start| *start <= at) - 1;
                (first_new + row, at - cuts[row])
            };
            for start in &starts {
                moved.push(locate(*start).0);
            }
            if let Some(at) = cursor_at {
                let (row, col) = locate(at);
                // Past the last column: the cursor waits there to wrap.
                new_cursor = (col.min(cols - 1), row, col >= cols);
            }
            i = j + 1;
        }

        // The screen is the last rows, but never so far down that the
        // cursor is left above it.
        let old_len = moved.len();
        let new_len = new.len();
        let top = new_len.saturating_sub(rows).min(new_cursor.1);
        new.truncate(top + rows);
        let mut screen = new.split_off(top);
        for row in &mut screen {
            row.cells.resize(cols, Cell::default());
        }
        screen.resize(rows, Row::new(cols, Cell::default()));
        *(if self.alt { &mut self.other } else { &mut self.screen }) = screen;

        let excess = new.len().saturating_sub(self.scrollback_limit);
        new.drain(..excess);
        // The view stays on the line it showed first.
        if self.display_offset > 0 {
            let shown = moved.get(history - self.display_offset.min(history)).copied().unwrap_or(top);
            self.display_offset = top.saturating_sub(shown);
        }
        self.scrollback = new.into();
        self.total_pushed = first_id + top as i64;

        // Line ids have changed: carry the prompt marks over, and forget
        // the lines waiting for triggers.
        let renumber = |id: i64| match id - first_id {
            before if before < 0 => id,
            index if (index as usize) < old_len => first_id + moved[index as usize] as i64,
            past => first_id + (new_len + past as usize - old_len) as i64,
        };
        for placement in &mut self.placements {
            placement.line = renumber(placement.line);
        }
        for note in &mut self.notes {
            note.line = renumber(note.line);
        }
        for mark in &mut self.marks {
            mark.prompt = renumber(mark.prompt);
            mark.output = mark.output.map(renumber);
            mark.end = mark.end.map(renumber);
        }
        self.finished.clear();
        (new_cursor.0, new_cursor.1 - top, new_cursor.2)
    }

    fn blank(&self) -> Cell {
        Cell { bg: self.pen.bg, ..Cell::default() }
    }

    fn blank_row(&self) -> Row {
        Row::new(self.cols, self.blank())
    }

    fn scroll_up_in(&mut self, top: usize, bottom: usize, n: usize, save: bool) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        for _ in 0..n.min(bottom + 1 - top) {
            let row = self.screen.remove(top);
            if save && top == 0 && !self.alt && self.scrollback_limit > 0 {
                self.scrollback.push_back(row);
                self.total_pushed += 1;
                if self.scrollback.len() > self.scrollback_limit {
                    self.scrollback.pop_front();
                }
                if self.display_offset > 0 {
                    self.display_offset = (self.display_offset + 1).min(self.scrollback.len());
                }
            }
            let blank = self.blank_row();
            self.screen.insert(bottom, blank);
        }
    }

    fn scroll_down_in(&mut self, top: usize, bottom: usize, n: usize) {
        if top > bottom || bottom >= self.rows {
            return;
        }
        for _ in 0..n.min(bottom + 1 - top) {
            self.screen.remove(bottom);
            let blank = self.blank_row();
            self.screen.insert(top, blank);
        }
    }

    fn linefeed(&mut self) {
        self.wrap_pending = false;
        if self.y == self.scroll_bottom {
            self.scroll_up_in(self.scroll_top, self.scroll_bottom, 1, true);
        } else if self.y + 1 < self.rows {
            self.y += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.wrap_pending = false;
        if self.y == self.scroll_top {
            self.scroll_down_in(self.scroll_top, self.scroll_bottom, 1);
        } else if self.y > 0 {
            self.y -= 1;
        }
    }

    /// Blank out the other half of a wide character we are about to overwrite.
    fn clear_wide_at(&mut self, x: usize) {
        let blank = self.blank();
        let row = &mut self.screen[self.y].cells;
        if row[x].flags & WIDE_CONT != 0 && x > 0 {
            row[x - 1] = blank;
        }
        if row[x].flags & WIDE != 0 && x + 1 < row.len() {
            row[x + 1] = blank;
        }
    }

    fn erase(&mut self, y: usize, from: usize, to: usize) {
        let blank = self.blank();
        let to = to.min(self.cols);
        if let Some(row) = self.screen.get_mut(y) {
            for cell in &mut row.cells[from.min(to)..to] {
                *cell = blank;
            }
            if to == self.cols {
                row.wrapped = false;
            }
        }
    }

    fn move_to(&mut self, x: usize, y: usize) {
        self.wrap_pending = false;
        self.x = x.min(self.cols - 1);
        self.y = if self.origin {
            (self.scroll_top + y).min(self.scroll_bottom)
        } else {
            y.min(self.rows - 1)
        };
    }

    fn save_cursor(&mut self) {
        self.saved[self.alt as usize] = SavedCursor {
            x: self.x,
            y: self.y,
            pen: self.pen,
            origin: self.origin,
            g: self.g,
            shift_out: self.shift_out,
        };
    }

    fn restore_cursor(&mut self) {
        let s = self.saved[self.alt as usize];
        self.x = s.x.min(self.cols - 1);
        self.y = s.y.min(self.rows - 1);
        self.pen = Cell { link: self.pen.link, ..s.pen };
        self.origin = s.origin;
        self.g = s.g;
        self.shift_out = s.shift_out;
        self.wrap_pending = false;
    }

    fn set_alt(&mut self, on: bool, save_restore: bool, clear: bool) {
        if on == self.alt {
            return;
        }
        if on {
            if save_restore {
                self.save_cursor();
            }
            std::mem::swap(&mut self.screen, &mut self.other);
            self.alt = true;
            self.display_offset = 0;
            if clear {
                for y in 0..self.rows {
                    self.screen[y] = Row::new(self.cols, Cell::default());
                }
            }
        } else {
            std::mem::swap(&mut self.screen, &mut self.other);
            self.alt = false;
            if save_restore {
                self.restore_cursor();
            }
        }
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.wrap_pending = false;
    }

    fn reset(&mut self) {
        let (cols, rows, limit) = (self.cols, self.rows, self.scrollback_limit);
        let title = std::mem::take(&mut self.title);
        let parser = self.parser.take();
        let (cell_px, px_scale) = (self.cell_px, self.px_scale);
        *self = Terminal::new(cols, rows);
        (self.cell_px, self.px_scale) = (cell_px, px_scale);
        self.scrollback_limit = limit;
        self.title = title;
        self.parser = parser;
    }

    fn set_mode(&mut self, private: bool, mode: u16, on: bool) {
        if !private {
            if mode == 4 {
                self.insert = on;
            }
            return;
        }
        match mode {
            1 => self.app_cursor = on,
            6 => {
                self.origin = on;
                self.move_to(0, 0);
            }
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            47 | 1047 => self.set_alt(on, false, mode == 1047),
            1048 => {
                if on {
                    self.save_cursor()
                } else {
                    self.restore_cursor()
                }
            }
            1049 => self.set_alt(on, true, true),
            1000 => self.mouse_mode = if on { 1 } else { 0 },
            1002 => self.mouse_mode = if on { 2 } else { 0 },
            1003 => self.mouse_mode = if on { 3 } else { 0 },
            1004 => self.focus_events = on,
            1006 => self.mouse_sgr = on,
            2004 => self.bracketed_paste = on,
            _ => {}
        }
    }

    fn sgr(&mut self, params: &Params) {
        let ps: Vec<&[u16]> = params.iter().collect();
        if ps.is_empty() {
            self.pen = Cell { link: self.pen.link, ..Cell::default() };
            return;
        }
        let mut i = 0;
        while i < ps.len() {
            let p = ps[i];
            let flags = &mut self.pen.flags;
            match p[0] {
                0 => self.pen = Cell { link: self.pen.link, ..Cell::default() },
                1 => *flags |= BOLD,
                2 => *flags |= DIM,
                3 => *flags |= ITALIC,
                4 => {
                    if p.get(1) == Some(&0) {
                        *flags &= !UNDERLINE
                    } else {
                        *flags |= UNDERLINE
                    }
                }
                7 => *flags |= INVERSE,
                8 => *flags |= HIDDEN,
                9 => *flags |= STRIKE,
                21 => *flags |= UNDERLINE,
                22 => *flags &= !(BOLD | DIM),
                23 => *flags &= !ITALIC,
                24 => *flags &= !UNDERLINE,
                27 => *flags &= !INVERSE,
                28 => *flags &= !HIDDEN,
                29 => *flags &= !STRIKE,
                n @ 30..=37 => self.pen.fg = Color::Indexed((n - 30) as u8),
                39 => self.pen.fg = Color::Default,
                n @ 40..=47 => self.pen.bg = Color::Indexed((n - 40) as u8),
                49 => self.pen.bg = Color::Default,
                n @ 90..=97 => self.pen.fg = Color::Indexed((n - 90 + 8) as u8),
                n @ 100..=107 => self.pen.bg = Color::Indexed((n - 100 + 8) as u8),
                kind @ (38 | 48 | 58) => {
                    let color = if p.len() > 1 {
                        // Colon form: 38:5:n, 38:2:r:g:b or 38:2::r:g:b.
                        match p[1] {
                            5 => p.get(2).map(|&n| Color::Indexed(n as u8)),
                            2 => {
                                let rgb = if p.len() >= 6 { &p[3..6] } else { &p[2..] };
                                (rgb.len() >= 3)
                                    .then(|| Color::Rgb(rgb[0] as u8, rgb[1] as u8, rgb[2] as u8))
                            }
                            _ => None,
                        }
                    } else {
                        // Semicolon form: 38;5;n or 38;2;r;g;b.
                        let at = |k: usize| ps.get(i + k).map(|s| s[0]);
                        match at(1) {
                            Some(5) => {
                                let c = at(2).map(|n| Color::Indexed(n as u8));
                                i += 2;
                                c
                            }
                            Some(2) => {
                                let c = match (at(2), at(3), at(4)) {
                                    (Some(r), Some(g), Some(b)) => {
                                        Some(Color::Rgb(r as u8, g as u8, b as u8))
                                    }
                                    _ => None,
                                };
                                i += 4;
                                c
                            }
                            _ => None,
                        }
                    };
                    if let Some(c) = color {
                        match kind {
                            38 => self.pen.fg = c,
                            48 => self.pen.bg = c,
                            _ => {} // underline colour: not rendered
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
}

fn default_tabs(cols: usize) -> Vec<bool> {
    (0..cols).map(|i| i % 8 == 0).collect()
}

fn line_drawing(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        _ => c,
    }
}

impl Perform for Terminal {
    fn print(&mut self, c: char) {
        if let Some(title) = &mut self.title_string {
            if title.len() < 1024 {
                title.push(c);
            }
            return;
        }
        let c = if self.g[self.shift_out as usize] { line_drawing(c) } else { c };
        let w = c.width().unwrap_or(0);
        if self.join(c, w) || w == 0 {
            return;
        }
        if self.wrap_pending {
            self.wrap_pending = false;
            if self.autowrap {
                self.screen[self.y].wrapped = true;
                self.x = 0;
                self.linefeed();
            }
        }
        if w == 2 && self.x + 1 >= self.cols {
            if !self.autowrap {
                return;
            }
            let gap = Cell { flags: GAP, ..self.blank() };
            if let Some(last) = self.screen[self.y].cells.last_mut() {
                *last = gap;
            }
            self.screen[self.y].wrapped = true;
            self.x = 0;
            self.linefeed();
        }
        if self.insert {
            let blank = self.blank();
            let (x, cols) = (self.x, self.cols);
            let row = &mut self.screen[self.y].cells;
            for _ in 0..w {
                row.insert(x, blank);
            }
            row.truncate(cols);
        }

        let (x, y) = (self.x, self.y);
        self.clear_wide_at(x);
        let mut cell = Cell { c, ..self.pen };
        cell.flags &= !(WIDE | WIDE_CONT);
        self.joinable = Some((x, y));
        if w == 2 {
            self.clear_wide_at(x + 1);
            self.screen[y].cells[x] = Cell { flags: cell.flags | WIDE, ..cell };
            self.screen[y].cells[x + 1] = Cell { c: ' ', flags: cell.flags | WIDE_CONT, ..cell };
        } else {
            self.screen[y].cells[x] = cell;
        }
        self.screen[y].stamp = self.now;
        self.last_char = c;

        if x + w >= self.cols {
            self.x = self.cols - 1;
            self.wrap_pending = self.autowrap;
        } else {
            self.x = x + w;
        }
    }

    fn terminated(&self) -> bool {
        self.tmux_mode
    }

    fn hook(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        // DCS 1000 p: tmux has entered control mode.
        if action == 'p' && intermediates.is_empty() && params.iter().next().map(|p| p[0]) == Some(1000) {
            self.tmux_mode = true;
            self.tmux_bytes.clear();
            return;
        }
        // DCS q: a sixel image follows.
        if action == 'q' && intermediates.is_empty() {
            self.sixel = Some(crate::sixel::Decoder::default());
        }
    }

    fn put(&mut self, byte: u8) {
        if let Some(sixel) = &mut self.sixel {
            sixel.put(byte);
        }
    }

    fn unhook(&mut self) {
        if let Some(sixel) = self.sixel.take() {
            self.show_sixel(sixel);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.joinable = None;
        self.title_string = None;
        match byte {
            0x07 => self.bell = true,
            0x08 => {
                self.wrap_pending = false;
                self.x = self.x.saturating_sub(1);
            }
            0x09 => {
                self.wrap_pending = false;
                let mut x = self.x + 1;
                while x < self.cols - 1 && !self.tabs[x] {
                    x += 1;
                }
                self.x = x.min(self.cols - 1);
            }
            0x0a..=0x0c => {
                // Full-screen programs redraw lines constantly; only the
                // normal screen's output counts as finished lines.
                if !self.alt && self.finished.len() < 20_000 {
                    self.finished.push(self.total_pushed + self.y as i64);
                }
                self.linefeed()
            }
            0x0d => {
                self.wrap_pending = false;
                self.x = 0;
            }
            0x0e => self.shift_out = true,
            0x0f => self.shift_out = false,
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        let Some(&code) = params.first() else { return };
        let arg = || {
            let joined = params[1..].join(&b';');
            String::from_utf8_lossy(&joined).into_owned()
        };
        match code {
            b"0" | b"2" if params.len() > 1 => self.title = arg(),
            b"7" if params.len() > 1 => {
                // file://host/path
                let url = arg();
                if let Some(rest) = url.strip_prefix("file://") {
                    if let Some(slash) = rest.find('/') {
                        self.cwd = Some(percent_decode(&rest[slash..]));
                        let host: String = rest[..slash].chars().filter(|c| !c.is_control()).take(64).collect();
                        self.host = (!host.is_empty()).then(|| host.strip_suffix(".local").unwrap_or(&host).to_string());
                    }
                }
            }
            // OSC 1337 ; File=… — iTerm2's inline images.
            b"1337" if params.len() > 1 => {
                let payload = params[1..].join(&b';');
                self.file_sequence(&payload);
            }
            // OSC 133 ; A|B|C|D [; status] — shell integration marks.
            b"133" if params.len() > 1 => {
                let status = params.get(2).and_then(|s| std::str::from_utf8(s).ok()).and_then(|s| s.parse().ok());
                let redraws = !params[2..].iter().any(|option| *option == b"redraw=0");
                // `C;cmdline_url=…`: the command line, percent-encoded.
                let command = params[2..]
                    .iter()
                    .find_map(|option| option.strip_prefix(b"cmdline_url="))
                    .filter(|encoded| encoded.len() <= 3 * MAX_COMMAND)
                    .map(|encoded| percent_decode(&String::from_utf8_lossy(encoded)));
                if let Some(&kind) = params[1].first() {
                    self.shell_mark(kind, status, redraws, command);
                }
            }
            // OSC 8 ; params ; URI — an empty URI ends the hyperlink.
            b"8" if params.len() > 2 => {
                let joined = params[2..].join(&b';');
                let uri = String::from_utf8_lossy(&joined).into_owned();
                self.pen.link = if uri.is_empty() {
                    0
                } else if self.links.last() == Some(&uri) {
                    self.links.len() as u16
                } else if self.links.len() < u16::MAX as usize {
                    self.links.push(uri);
                    self.links.len() as u16
                } else {
                    0
                };
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        self.joinable = None;
        let ps: Vec<u16> = params.iter().map(|p| p[0]).collect();
        let raw = |i: usize| ps.get(i).copied().unwrap_or(0) as usize;
        let n = |i: usize| raw(i).max(1);
        let private = intermediates.first() == Some(&b'?');

        if !intermediates.is_empty() {
            match (intermediates[0], action) {
                (b'?', 'h') | (b'?', 'l') => {
                    for &m in &ps {
                        self.set_mode(true, m, action == 'h');
                    }
                }
                (b' ', 'q') => self.cursor_shape = raw(0).min(6) as u8,
                (b'>', 'c') => self.responses.extend_from_slice(b"\x1b[>0;10;1c"),
                // XTSMGRAPHICS: how many colours and how large a picture
                // sixel may use.
                (b'?', 'S') => {
                    let reply = match raw(0) {
                        1 => "\x1b[?1;0;256S".to_string(),
                        2 => "\x1b[?2;0;4096;4096S".to_string(),
                        item => format!("\x1b[?{item};1S"),
                    };
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                (b'?', 'J') | (b'?', 'K') => {} // selective erase: unsupported
                _ => {}
            }
            let _ = private;
            return;
        }

        match action {
            '@' => {
                let blank = self.blank();
                let (x, cols) = (self.x, self.cols);
                let row = &mut self.screen[self.y].cells;
                for _ in 0..n(0).min(cols - x) {
                    row.insert(x, blank);
                }
                row.truncate(cols);
            }
            'A' => {
                let limit = if self.y >= self.scroll_top { self.scroll_top } else { 0 };
                self.y = self.y.saturating_sub(n(0)).max(limit);
                self.wrap_pending = false;
            }
            'B' | 'e' => {
                let limit = if self.y <= self.scroll_bottom { self.scroll_bottom } else { self.rows - 1 };
                self.y = (self.y + n(0)).min(limit);
                self.wrap_pending = false;
            }
            'C' | 'a' => {
                self.x = (self.x + n(0)).min(self.cols - 1);
                self.wrap_pending = false;
            }
            'D' => {
                self.x = self.x.saturating_sub(n(0));
                self.wrap_pending = false;
            }
            'E' => {
                self.y = (self.y + n(0)).min(self.rows - 1);
                self.x = 0;
                self.wrap_pending = false;
            }
            'F' => {
                self.y = self.y.saturating_sub(n(0));
                self.x = 0;
                self.wrap_pending = false;
            }
            'G' | '`' => {
                self.x = (n(0) - 1).min(self.cols - 1);
                self.wrap_pending = false;
            }
            'H' | 'f' => self.move_to(n(1) - 1, n(0) - 1),
            'I' => {
                for _ in 0..n(0) {
                    self.execute(0x09);
                }
            }
            'J' => match raw(0) {
                0 => {
                    self.erase(self.y, self.x, self.cols);
                    for y in self.y + 1..self.rows {
                        self.erase(y, 0, self.cols);
                    }
                }
                1 => {
                    for y in 0..self.y {
                        self.erase(y, 0, self.cols);
                    }
                    self.erase(self.y, 0, self.x + 1);
                }
                2 => {
                    for y in 0..self.rows {
                        self.erase(y, 0, self.cols);
                    }
                }
                3 => {
                    self.scrollback.clear();
                    self.display_offset = 0;
                }
                _ => {}
            },
            'K' => match raw(0) {
                0 => self.erase(self.y, self.x, self.cols),
                1 => self.erase(self.y, 0, self.x + 1),
                2 => self.erase(self.y, 0, self.cols),
                _ => {}
            },
            'L' => {
                if self.y >= self.scroll_top && self.y <= self.scroll_bottom {
                    self.scroll_down_in(self.y, self.scroll_bottom, n(0));
                    self.x = 0;
                }
            }
            'M' => {
                if self.y >= self.scroll_top && self.y <= self.scroll_bottom {
                    self.scroll_up_in(self.y, self.scroll_bottom, n(0), false);
                    self.x = 0;
                }
            }
            'P' => {
                let blank = self.blank();
                let (x, cols) = (self.x, self.cols);
                let row = &mut self.screen[self.y].cells;
                let count = n(0).min(cols - x);
                row.drain(x..x + count);
                row.resize(cols, blank);
            }
            'S' => self.scroll_up_in(self.scroll_top, self.scroll_bottom, n(0), true),
            'T' => self.scroll_down_in(self.scroll_top, self.scroll_bottom, n(0)),
            'X' => self.erase(self.y, self.x, self.x + n(0)),
            'Z' => {
                for _ in 0..n(0) {
                    let mut x = self.x.saturating_sub(1);
                    while x > 0 && !self.tabs[x] {
                        x -= 1;
                    }
                    self.x = x;
                }
                self.wrap_pending = false;
            }
            'b' => {
                let c = self.last_char;
                for _ in 0..n(0).min(self.cols * self.rows) {
                    self.print(c);
                }
            }
            // Window reports, which graphics programs use to size pictures:
            // the text area and one cell in pixels, and the grid in cells.
            't' => {
                let (cw, ch) = (self.cell_px.0.round() as usize, self.cell_px.1.round() as usize);
                let reply = match raw(0) {
                    14 => format!("\x1b[4;{};{}t", self.rows * ch, self.cols * cw),
                    16 => format!("\x1b[6;{ch};{cw}t"),
                    18 => format!("\x1b[8;{};{}t", self.rows, self.cols),
                    _ => String::new(),
                };
                self.responses.extend_from_slice(reply.as_bytes());
            }
            'c' => {
                if raw(0) == 0 {
                    // VT220 with sixel graphics (4) and colour (22).
                    self.responses.extend_from_slice(b"\x1b[?62;4;22c");
                }
            }
            'd' => {
                let x = self.x;
                self.move_to(x, n(0) - 1);
            }
            'g' => match raw(0) {
                0 => self.tabs[self.x] = false,
                3 => self.tabs.iter_mut().for_each(|t| *t = false),
                _ => {}
            },
            'h' | 'l' => {
                for &m in &ps {
                    self.set_mode(false, m, action == 'h');
                }
            }
            'm' => self.sgr(params),
            'n' => match raw(0) {
                5 => self.responses.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let y = if self.origin { self.y - self.scroll_top.min(self.y) } else { self.y };
                    let s = format!("\x1b[{};{}R", y + 1, self.x + 1);
                    self.responses.extend_from_slice(s.as_bytes());
                }
                _ => {}
            },
            'r' => {
                let top = n(0) - 1;
                let bottom = if raw(1) == 0 { self.rows - 1 } else { (raw(1) - 1).min(self.rows - 1) };
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                    self.move_to(0, 0);
                }
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        self.joinable = None;
        // ESC k starts a screen/tmux window title, which runs to ESC \.
        // Shells inside tmux send it; it names a window, so it is our title
        // only if nothing better has been set.
        if let Some(title) = self.title_string.take() {
            if byte == b'\\' && self.title.is_empty() {
                self.title = title;
            }
        }
        if intermediates.is_empty() && byte == b'k' {
            self.title_string = Some(String::new());
            return;
        }
        match (intermediates.first(), byte) {
            (None, b'7') => self.save_cursor(),
            (None, b'8') => self.restore_cursor(),
            (None, b'D') => self.linefeed(),
            (None, b'E') => {
                self.x = 0;
                self.linefeed();
            }
            (None, b'H') => self.tabs[self.x] = true,
            (None, b'M') => self.reverse_index(),
            (None, b'c') => self.reset(),
            (Some(b'('), c) => self.g[0] = c == b'0',
            (Some(b')'), c) => self.g[1] = c == b'0',
            (Some(b'#'), b'8') => {
                let fill = Cell { c: 'E', ..Cell::default() };
                for row in &mut self.screen {
                    *row = Row::new(self.cols, fill);
                }
            }
            _ => {}
        }
    }
}

/// A command line as it is kept: no control characters but the line
/// breaks inside it, and of bounded length.
fn clean_command(command: &str) -> String {
    let clean: String = command.trim().chars().filter(|c| *c == '\n' || !c.is_control()).take(MAX_COMMAND).collect();
    clean.trim().to_string()
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 3 <= bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(t: &Terminal, y: usize) -> String {
        let id = t.total_pushed + y as i64;
        t.selection_text((id, 0), (id, usize::MAX - 1))
    }

    #[test]
    fn prints_and_wraps() {
        let mut t = Terminal::new(5, 3);
        t.feed(b"abcdefg");
        assert_eq!(row(&t, 0), "abcde");
        assert_eq!(row(&t, 1), "fg");
        assert_eq!((t.x, t.y), (2, 1));
        // Soft-wrapped lines copy as one line.
        assert_eq!(t.selection_text((0, 0), (1, 4)), "abcdefg");
    }

    #[test]
    fn cursor_movement_and_erase() {
        let mut t = Terminal::new(10, 4);
        t.feed(b"hello\r\nworld\x1b[1;3HX\x1b[2;1H\x1b[K");
        assert_eq!(row(&t, 0), "heXlo");
        assert_eq!(row(&t, 1), "");
        t.feed(b"\x1b[2J\x1b[H");
        assert_eq!(row(&t, 0), "");
        assert_eq!((t.x, t.y), (0, 0));
    }

    #[test]
    fn sgr_colours() {
        let mut t = Terminal::new(10, 2);
        t.feed(b"\x1b[1;31;48;5;200mA\x1b[38;2;1;2;3mB\x1b[38:2::4:5:6mC\x1b[0mD");
        let cells = &t.line(0).unwrap().cells;
        assert_eq!(cells[0].fg, Color::Indexed(1));
        assert_eq!(cells[0].bg, Color::Indexed(200));
        assert!(cells[0].flags & BOLD != 0);
        assert_eq!(cells[1].fg, Color::Rgb(1, 2, 3));
        assert_eq!(cells[2].fg, Color::Rgb(4, 5, 6));
        assert_eq!(cells[3], Cell { c: 'D', ..Cell::default() });
    }

    #[test]
    fn scrollback_and_view() {
        let mut t = Terminal::new(10, 3);
        for i in 0..6 {
            t.feed(format!("line{i}\r\n").as_bytes());
        }
        assert_eq!(t.scrollback.len(), 4);
        assert_eq!(row(&t, 0), "line4");
        t.scroll_view(100);
        assert_eq!(t.display_offset, 4);
        assert_eq!(t.selection_text((t.top_id(), 0), (t.top_id(), 20)), "line0");
        // New output keeps the scrolled view anchored on the same line.
        t.feed(b"more\r\n");
        assert_eq!(t.selection_text((t.top_id(), 0), (t.top_id(), 20)), "line0");
    }

    #[test]
    fn search_finds_matches_across_wraps_and_history() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"Hello foo\r\nxx FOO yy\r\n0123456789abcdef\r\nfoo");
        assert_eq!(t.scrollback.len(), 2);
        let find = |t: &Terminal, query: &str, regex: bool| {
            t.search(&crate::findbar::compile(query, regex).unwrap().unwrap())
        };
        // Smart case: lowercase matches anything, uppercase is exact.
        assert_eq!(find(&t, "foo", false), vec![((0, 6), (0, 8)), ((1, 3), (1, 5)), ((4, 0), (4, 2))]);
        assert_eq!(find(&t, "FOO", false), vec![((1, 3), (1, 5))]);
        // A match that runs over a soft wrap.
        assert_eq!(find(&t, "89ab", false), vec![((2, 8), (3, 1))]);
        assert!(find(&t, "nope", false).is_empty());
        // Literal searches do not treat punctuation as a pattern.
        assert!(find(&t, "fo.", false).is_empty());
        // Regular expressions; `$` is the end of the text, not of the grid,
        // and classes like `\S` do not make the search case-sensitive.
        assert_eq!(find(&t, "fo.$", true), vec![((0, 6), (0, 8)), ((4, 0), (4, 2))]);
        assert_eq!(find(&t, r"^\S+ foo", true), vec![((0, 0), (0, 8)), ((1, 0), (1, 5))]);
        assert_eq!(find(&t, r"\d+[a-f]+", true), vec![((2, 0), (3, 5))]);
        assert!(find(&t, "x*", true).len() == 1);
        assert!(crate::findbar::compile("(", true).unwrap().is_err());
        assert!(crate::findbar::compile("(", false).unwrap().is_ok());
        assert!(crate::findbar::compile("", true).is_none());
        // Wide characters cover both of their cells.
        let mut t = Terminal::new(10, 3);
        t.feed("a日本b".as_bytes());
        assert_eq!(find(&t, "日本", false), vec![((0, 1), (0, 4))]);
        assert_eq!(find(&t, "本.", true), vec![((0, 3), (0, 5))]);

        t.display_offset = 0;
        t.reveal_line(0);
        assert_eq!(t.display_offset, 0);
    }

    #[test]
    fn finds_links_under_a_cell() {
        let mut t = Terminal::new(30, 6);
        t.feed(b"see https://example.com/a_(b)?q=1, ok\r\n");
        t.feed(b"(http://x.org/long/path/that/wraps/around/the/edge.html).\r\n");
        t.feed(b"mail mailto:me@example.com now\r\n");
        let target = |t: &Terminal, id, col| t.link_at(id, col).map(|l| l.target);
        assert_eq!(target(&t, 0, 3), None);
        assert_eq!(target(&t, 0, 4).as_deref(), Some("https://example.com/a_(b)?q=1"));
        let link = t.link_at(0, 20).unwrap();
        assert_eq!((link.start, link.end), ((0, 4), (1, 2)));
        // The first line wrapped: the URL's tail is on the next row.
        assert_eq!(t.link_at(1, 1).unwrap().start, (0, 4));
        assert_eq!(t.link_at(1, 2).unwrap().end, (1, 2));
        assert_eq!(target(&t, 1, 3), None);
        // Wrapped URL in brackets, clicked on its second row.
        let link = t.link_at(3, 5).unwrap();
        assert_eq!(link.target, "http://x.org/long/path/that/wraps/around/the/edge.html");
        assert_eq!((link.start, link.end), ((2, 1), (3, 24)));
        assert_eq!(target(&t, 4, 8).as_deref(), Some("mailto:me@example.com"));
        assert_eq!(target(&t, 4, 2), None);

        // Explicit hyperlinks survive colour changes and end when told to.
        let mut t = Terminal::new(30, 3);
        t.feed(b"a \x1b]8;;https://one.example/x;y\x1b\\li\x1b[31mnk\x1b[0m!\x1b]8;;\x1b\\ b https://two.example");
        let link = t.link_at(0, 4).unwrap();
        assert_eq!(link.target, "https://one.example/x;y");
        assert_eq!((link.start, link.end), ((0, 2), (0, 6)));
        assert_eq!(target(&t, 0, 7), None);
        assert_eq!(target(&t, 0, 12).as_deref(), Some("https://two.example"));
        assert_eq!(t.links.len(), 1);

        // Words, for file paths: whole, over a wrap, and nothing on a blank.
        let mut t = Terminal::new(12, 3);
        t.feed("ls src/main.rs:12 日本.txt".as_bytes());
        let word = |col| t.word_at(0, col).map(|w| w.0);
        assert_eq!(word(0).as_deref(), Some("ls"));
        assert_eq!(word(2), None);
        let (text, at) = t.word_at(1, 1).unwrap();
        assert_eq!(text, "src/main.rs:12");
        assert_eq!((at[0], at[13]), ((0, 3), (1, 4)));
        assert_eq!(t.word_at(1, 7).unwrap().0, "日本.txt");
    }

    #[test]
    fn reports_finished_lines_and_paints() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"one\r\ntwo is a long line\r\npartial");
        // Row ids: "one" 0, the wrapped line 1-2, the cursor's line 3.
        assert_eq!(t.take_finished(), vec![0, 2]);
        assert!(t.take_finished().is_empty());
        assert_eq!(t.cursor_line(), 3);
        assert_eq!(t.line_text_at(0).unwrap().0, "one");
        let (text, at) = t.line_text_at(2).unwrap();
        assert_eq!(text, "two is a long line");
        assert_eq!((at[0], at[17]), ((1, 0), (2, 7)));
        assert_eq!(t.line_text_at(3).unwrap().0, "partial");

        // Painting works in scrollback and across the wrap.
        assert_eq!(t.scrollback.len(), 1);
        t.paint((0, 1), (0, 2), Some(Color::Rgb(1, 2, 3)), None);
        t.paint((1, 9), (2, 1), None, Some(Color::Rgb(9, 9, 9)));
        let cell = |id: i64, x: usize| t.line(id).unwrap().cells[x];
        assert_eq!((cell(0, 0).fg, cell(0, 1).fg, cell(0, 3).fg), (Color::Default, Color::Rgb(1, 2, 3), Color::Default));
        assert_eq!((cell(1, 8).bg, cell(1, 9).bg, cell(2, 1).bg, cell(2, 2).bg),
            (Color::Default, Color::Rgb(9, 9, 9), Color::Rgb(9, 9, 9), Color::Default));

        // The alternate screen reports nothing.
        t.feed(b"\x1b[?1049hfull\r\nscreen\r\n\x1b[?1049l");
        assert!(t.take_finished().is_empty());
    }

    #[test]
    fn tracks_shell_integration_marks() {
        let mut t = Terminal::new(20, 4);
        let prompt = "\x1b]133;D;%s\x07\x1b]133;A\x07$ \x1b]133;B\x07";
        let run = |t: &mut Terminal, last_status: &str, command: &str, output: &str| {
            t.feed(prompt.replace("%s", last_status).as_bytes());
            t.feed(format!("{command}\r\n\x1b]133;C\x07{output}").as_bytes());
        };
        // A "D" before any command is ignored.
        run(&mut t, "0", "ls", "a\r\nb\r\n");
        run(&mut t, "0", "false", "");
        run(&mut t, "1", "printf x", "x");
        t.feed(prompt.replace("%s", "0").as_bytes());

        let marks: Vec<_> = t.marks.iter().map(|m| (m.prompt, m.output, m.end, m.exit)).collect();
        assert_eq!(
            marks,
            vec![
                (0, Some(1), Some(3), Some(0)),
                (3, Some(4), Some(4), Some(1)),
                // Output without a final newline still counts as a line.
                (4, Some(5), Some(6), Some(0)),
                (5, None, None, None),
            ]
        );
        assert_eq!(t.completed.len(), 3);
        // The last command that printed something: "x" on line 5.
        assert_eq!(t.last_output(), Some((5, 5)));
        assert_eq!(t.selection_text((5, 0), (5, usize::MAX)), "x$");
        assert_eq!((t.mark_before(4), t.mark_before(0), t.mark_after(3), t.mark_after(5)), (Some(3), None, Some(4), None));

        // A redrawn prompt is the same prompt; a repeated C or D changes nothing.
        t.feed(b"\r\x1b[K\x1b]133;A\x07$ \x1b]133;D;9\x07");
        assert_eq!(t.marks.len(), 4);
        // Lines keep their ids as they scroll into history.
        assert!(t.scrollback.len() >= 2);
        t.scroll_to_top_line(1);
        assert_eq!(t.top_id(), 1);
        t.scroll_to_top_line(4);
        assert_eq!(t.display_offset, 0);
        // Marks whose lines are gone are dropped at the next prompt.
        t.set_scrollback_limit(0);
        t.feed(b"true\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07$ ");
        assert!(t.marks.iter().all(|m| t.line(m.prompt).is_some()));
        t.clear_buffer();
        assert!(t.marks.is_empty());
    }

    #[test]
    fn alternate_screen_restores_primary() {
        let mut t = Terminal::new(10, 3);
        t.feed(b"primary\x1b[?1049h\x1b[Halt");
        assert!(t.alt);
        assert_eq!(row(&t, 0), "alt");
        t.feed(b"\x1b[?1049l");
        assert!(!t.alt);
        assert_eq!(row(&t, 0), "primary");
        assert_eq!((t.x, t.y), (7, 0));
        assert_eq!(t.scrollback.len(), 0);
    }

    #[test]
    fn scroll_region() {
        let mut t = Terminal::new(10, 4);
        t.feed(b"a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\n");
        assert_eq!(row(&t, 0), "a");
        assert_eq!(row(&t, 1), "c");
        assert_eq!(row(&t, 2), "");
        assert_eq!(row(&t, 3), "d");
        t.feed(b"\x1b[2;1H\x1bM");
        assert_eq!(row(&t, 1), "");
        assert_eq!(row(&t, 2), "c");
    }

    #[test]
    fn wide_chars_and_line_drawing() {
        let mut t = Terminal::new(6, 2);
        t.feed("日本".as_bytes());
        let cells = &t.line(0).unwrap().cells;
        assert!(cells[0].flags & WIDE != 0 && cells[1].flags & WIDE_CONT != 0);
        assert_eq!(t.x, 4);
        assert_eq!(row(&t, 0), "日本");
        t.feed(b"\r\n\x1b(0lqk\x1b(Bq");
        assert_eq!(row(&t, 1), "┌─┐q");
    }

    #[test]
    fn joins_combining_marks_and_emoji_sequences() {
        let mut t = Terminal::new(20, 3);
        // e + combining acute, a ZWJ family, a skin-toned wave, a flag, a
        // keycap and a heart with emoji presentation.
        let text = "e\u{301}x 👨\u{200d}👩\u{200d}👧 👋🏽 🇯🇵 1\u{fe0f}\u{20e3} ❤\u{fe0f}!";
        t.feed(text.as_bytes());
        assert_eq!(row(&t, 0), text);
        let cells = &t.line(0).unwrap().cells;
        let cluster = |x: usize| t.cluster(&cells[x]);
        assert_eq!(cluster(0), Some("e\u{301}"));
        assert_eq!((cells[1].c, cluster(1)), ('x', None));
        // Each emoji sequence is one wide character: two columns.
        assert_eq!(cluster(3), Some("👨\u{200d}👩\u{200d}👧"));
        assert!(cells[3].flags & WIDE != 0 && cells[4].flags & WIDE_CONT != 0);
        assert_eq!((cells[5].c, cluster(6)), (' ', Some("👋🏽")));
        assert_eq!((cells[8].c, cluster(9)), (' ', Some("🇯🇵")));
        assert!(cells[9].flags & WIDE != 0 && cells[10].flags & WIDE_CONT != 0);
        // Emoji made by a variation selector are wide too.
        assert_eq!((cells[11].c, cluster(12)), (' ', Some("1\u{fe0f}\u{20e3}")));
        assert!(cells[12].flags & WIDE != 0 && cells[13].flags & WIDE_CONT != 0);
        assert_eq!((cells[14].c, cluster(15)), (' ', Some("❤\u{fe0f}")));
        assert_eq!(cells[17].c, '!');
        assert_eq!(t.x, 18);

        // Search, links and reflow see whole clusters.
        let find = |t: &Terminal, q: &str| t.search(&crate::findbar::compile(q, false).unwrap().unwrap());
        assert_eq!(find(&t, "e\u{301}x"), vec![((0, 0), (0, 1))]);
        assert_eq!(find(&t, "🇯🇵"), vec![((0, 9), (0, 10))]);
        t.resize(6, 6);
        t.resize(20, 3);
        assert_eq!(t.selection_text((0, 0), (0, usize::MAX)), text);

        // A mark only joins the character right before it; the same
        // sequence is stored once however often it is printed.
        let mut t = Terminal::new(10, 2);
        t.feed("a\x1b[C\u{301}b\u{301}b\u{301}\u{301}\r\n\u{301}c".as_bytes());
        assert_eq!(row(&t, 0), "a b\u{301}b\u{301}\u{301}");
        assert_eq!(row(&t, 1), "c");
        assert_eq!(t.clusters.len(), 2);
        // Regional indicators pair up two at a time.
        let mut t = Terminal::new(10, 2);
        t.feed("🇯🇵🇫🇷🇩".as_bytes());
        let cells = &t.line(0).unwrap().cells;
        assert_eq!((t.cluster(&cells[0]), t.cluster(&cells[2]), cells[4].c), (Some("🇯🇵"), Some("🇫🇷"), '🇩'));
        // Overwriting or erasing a cell forgets its cluster.
        t.feed(b"\rxy\x1b[K");
        assert_eq!(row(&t, 0), "xy");
        assert!(t.line(0).unwrap().cells.iter().all(|c| c.cluster == 0));
    }

    #[test]
    fn places_inline_images() {
        use base64::Engine;
        // A 40x40 PNG.
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 40, 40);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header().unwrap().write_image_data(&[200u8; 40 * 40 * 4]).unwrap();
        }
        let data = base64::engine::general_purpose::STANDARD.encode(&png);
        let image = |args: &str| format!("\x1b]1337;File={args}:{data}\x07");
        let covered = |t: &Terminal, id: i64| -> Vec<usize> {
            let cells = &t.line(id).unwrap().cells;
            (0..cells.len()).filter(|x| cells[*x].flags & IMAGE != 0).collect()
        };

        let mut t = Terminal::new(20, 6);
        (t.cell_px, t.px_scale) = ((10.0, 20.0), 1.0);
        // 40x40 pixels at 10x20 per cell: four columns, two rows.
        t.feed(format!("ab{}cd", image("inline=1")).as_bytes());
        let p = &t.placements[0];
        assert_eq!((p.line, p.col, p.cols, p.rows, p.extent), (0, 2, 4, 2, (4.0, 2.0)));
        assert_eq!((covered(&t, 0), covered(&t, 1)), (vec![2, 3, 4, 5], vec![2, 3, 4, 5]));
        // Text carries on after the bottom-right corner.
        assert_eq!((t.x, t.y, row(&t, 1).trim()), (8, 1, "cd"));

        // Not marked inline (a download): ignored. So is junk.
        t.feed(image("name=eA==").as_bytes());
        t.feed(b"\x1b]1337;File=inline=1:AAAA\x07");
        assert_eq!(t.placements.len(), 1);

        // Sizes in cells, and sent in parts.
        t.feed(b"\r\n");
        let half = data.len() / 2;
        t.feed(
            format!(
                "\x1b]1337;MultipartFile=inline=1;width=6;height=3;preserveAspectRatio=0\x07\
                 \x1b]1337;FilePart={}\x07\x1b]1337;FilePart={}\x07\x1b]1337;FileEnd\x07",
                &data[..half],
                &data[half..]
            )
            .as_bytes(),
        );
        let p = &t.placements[1];
        assert_eq!((p.line, p.col, p.cols, p.rows, p.extent), (2, 0, 6, 3, (6.0, 3.0)));
        // Writing over part of an image uncovers those cells; erasing too.
        t.feed(b"\x1b[3;2Hxy\x1b[4;1H\x1b[K");
        assert_eq!((covered(&t, 2), covered(&t, 3), covered(&t, 4)), (vec![0, 3, 4, 5], vec![], vec![0, 1, 2, 3, 4, 5]));

        // A tall image scrolls the screen and stays attached to its lines;
        // resizing keeps it stacked rather than rewrapping it.
        t.feed(format!("\x1b[6;1H{}", image("inline=1;height=8")).as_bytes());
        let p = &t.placements[2];
        assert_eq!((p.line, p.cols, p.rows), (5, 16, 8));
        assert_eq!(t.scrollback.len(), 7);
        t.resize(10, 6);
        let p = &t.placements[2];
        assert!((p.line..p.line + 8).all(|id| covered(&t, id) == (0..10).collect::<Vec<_>>()));
        assert_eq!(t.line_text_at(t.placements[0].line + 1).unwrap().0.trim(), "cd");
        // Cmd+K forgets them.
        t.clear_buffer();
        assert!(t.placements.is_empty());
    }

    #[test]
    fn shows_sixel_images() {
        let mut t = Terminal::new(20, 6);
        (t.cell_px, t.px_scale) = ((10.0, 20.0), 2.0);
        // 25 pixels wide and 24 tall (four bands): three columns, two rows,
        // one image pixel per screen pixel whatever the display's scale.
        t.feed(b"ab\x1bPq#1;2;100;0;0!25~-!25~-!25~-!25~\x1b\\cd");
        let p = &t.placements[0];
        assert_eq!((p.line, p.col, p.cols, p.rows, p.extent), (0, 2, 3, 2, (2.5, 1.2)));
        assert_eq!((p.image.width, p.image.height), (25, 24));
        assert_eq!(&p.image.rgba[..4], &[255, 0, 0, 255]);
        // Text continues at the start of the line below the image.
        assert_eq!((row(&t, 2), t.x, t.y), ("cd".to_string(), 2, 2));
        // A sequence split across reads, and one ended early by another
        // escape sequence, are both handled.
        t.feed(b"\r\n\x1bPq#2;2;0;0;100!10");
        t.feed(b"~\x1b");
        t.feed(b"\\");
        assert_eq!((t.placements.len(), t.placements[1].image.width), (2, 10));
        t.feed(b"\x1bP1$r0m\x1b\\\x1bPq\x1b\\");
        assert_eq!(t.placements.len(), 2);

        // Programs can ask how big cells and the window are, and whether
        // sixel is supported.
        t.responses.clear();
        t.feed(b"\x1b[16t\x1b[14t\x1b[18t\x1b[c\x1b[?1;1;0S");
        assert_eq!(
            String::from_utf8_lossy(&t.responses),
            "\x1b[6;20;10t\x1b[4;120;200t\x1b[8;6;20t\x1b[?62;4;22c\x1b[?1;0;256S"
        );
    }

    #[test]
    fn speaks_the_kitty_graphics_protocol() {
        use base64::Engine;
        let b64 = |data: &[u8]| base64::engine::general_purpose::STANDARD.encode(data);
        let replies = |t: &mut Terminal| String::from_utf8_lossy(&std::mem::take(&mut t.responses)).into_owned();
        let mut t = Terminal::new(20, 6);
        (t.cell_px, t.px_scale) = ((10.0, 20.0), 1.0);

        // A query is answered without showing anything; file-based media
        // are refused.
        t.feed(format!("\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;{}\x1b\\", b64(&[1, 2, 3])).as_bytes());
        assert_eq!(replies(&mut t), "\x1b_Gi=31;OK\x1b\\");
        t.feed(format!("\x1b_Gi=32,a=q,t=f,f=100;{}\x1b\\", b64(b"/etc/passwd")).as_bytes());
        assert!(replies(&mut t).starts_with("\x1b_Gi=32;ENOTSUP"));
        assert!(t.placements.is_empty());

        // Transmit and display raw RGB, 30x40 pixels: three columns, two
        // rows; the cursor ends just past the bottom-right corner.
        let rgb = b64(&[9u8; 30 * 40 * 3]);
        t.feed(format!("xy\x1b_Ga=T,f=24,s=30,v=40;{rgb}\x1b\\z").as_bytes());
        let p = &t.placements[0];
        assert_eq!((p.line, p.col, p.cols, p.rows, p.extent), (0, 2, 3, 2, (3.0, 2.0)));
        assert_eq!((t.x, t.y, row(&t, 1).trim()), (6, 1, "z"));
        // No id was given, so there is nothing to reply to.
        assert_eq!(replies(&mut t), "");

        // Transmit in chunks with an id, then display it twice: once scaled
        // to a size in cells, once cropped and without moving the cursor.
        let (first, second) = rgb.split_at(rgb.len() / 2);
        t.feed(format!("\r\n\x1b_Ga=t,f=24,s=30,v=40,i=5,m=1;{first}\x1b\\\x1b_Gm=0;{second}\x1b\\").as_bytes());
        assert_eq!(replies(&mut t), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(t.placements.len(), 1);
        t.feed(b"\x1b_Ga=p,i=5,p=1,c=8,q=1\x1b\\");
        let p = &t.placements[1];
        assert_eq!((p.line, p.col, p.cols, p.rows), (2, 0, 8, 6));
        assert_eq!(replies(&mut t), "");
        t.feed(b"\x1b[1;15H\x1b_Ga=p,i=5,p=2,x=10,y=20,w=10,h=20,C=1\x1b\\");
        let p = &t.placements[2];
        assert_eq!((p.col, p.cols, p.rows, p.image.width, p.image.height), (14, 1, 1, 10, 20));
        assert_eq!((t.x, t.y), (14, 0));
        assert_eq!(replies(&mut t), "\x1b_Gi=5,p=2;OK\x1b\\");
        t.feed(b"\x1b_Ga=p,i=99\x1b\\");
        assert!(replies(&mut t).starts_with("\x1b_Gi=99;ENOENT"));

        // Delete one placement, then everything; cells are uncovered.
        let covered = |t: &Terminal| -> usize {
            let first = t.total_pushed - t.scrollback.len() as i64;
            (first..t.total_pushed + 6)
                .map(|id| t.line(id).unwrap().cells.iter().filter(|c| c.flags & IMAGE != 0).count())
                .sum()
        };
        let before = covered(&t);
        t.feed(b"\x1b_Ga=d,d=i,i=5,p=2\x1b\\");
        assert_eq!((t.placements.len(), covered(&t)), (2, before - 1));
        t.feed(b"\x1b_Ga=d,d=A\x1b\\");
        assert!(t.placements.iter().all(|p| p.line + (p.rows as i64) <= t.total_pushed));
        t.feed(b"\x1b_Ga=p,i=5\x1b\\");
        assert!(replies(&mut t).contains("ENOENT"));

        // Other application program commands are ignored, and text around
        // them is undisturbed.
        t.feed(b"\x1b[2J\x1b[Hone\x1b_not graphics\x1b\\two\x1b[1mthree");
        assert_eq!(row(&t, 0), "onetwothree");
    }

    #[test]
    fn hands_tmux_control_mode_to_the_ui() {
        let mut t = Terminal::new(40, 4);
        // Text, then tmux takes over mid-read; its lines are not printed.
        t.feed("$ tmux -CC\r\n\x1bP1000p%begin 1 2 0\r\n%end 1 2 0\r\n%output %0 h\u{e9}".as_bytes());
        assert!(t.tmux_mode && !t.tmux_ended);
        assert_eq!(row(&t, 0), "$ tmux -CC");
        assert_eq!(row(&t, 1), "");
        t.feed(b"llo\\033[1m\r\n%exit\r\n\x1b");
        // The terminator may be split across reads; what follows is
        // ordinary output again.
        t.feed(b"\\back to the shell");
        assert!(!t.tmux_mode && t.tmux_ended);
        assert_eq!(
            String::from_utf8_lossy(&t.tmux_bytes),
            "%begin 1 2 0\r\n%end 1 2 0\r\n%output %0 h\u{e9}llo\\033[1m\r\n%exit\r\n"
        );
        assert_eq!(row(&t, 1), "back to the shell");
        // Our own notices can be shown while tmux has the stream.
        let mut t = Terminal::new(40, 4);
        t.feed(b"abc\x1bP1000p%begin");
        t.notice("tmux mode\nsecond line");
        assert_eq!((row(&t, 0), row(&t, 1), row(&t, 2)), ("abc".into(), "tmux mode".into(), "second line".into()));
        assert_eq!(t.tmux_bytes, b"%begin");
        // The title strings shells send inside tmux are not printed.
        let mut t = Terminal::new(40, 4);
        t.feed(b"a\x1bkvim file\x1b\\b\x1bkunfinished\r\nc");
        assert_eq!((row(&t, 0), row(&t, 1), t.title.as_str()), ("ab".into(), "c".into(), "vim file"));
        // Other device-control strings are not tmux.
        let mut t = Terminal::new(40, 4);
        t.feed(b"\x1bP1$r0m\x1b\\ok");
        assert!(!t.tmux_mode && !t.tmux_ended);
        assert_eq!(row(&t, 0), "ok");
    }

    #[test]
    fn insert_delete_and_reports() {
        let mut t = Terminal::new(10, 2);
        t.feed(b"abcdef\x1b[1;3H\x1b[2P");
        assert_eq!(row(&t, 0), "abef");
        t.feed(b"\x1b[2@");
        assert_eq!(row(&t, 0), "ab  ef");
        t.feed(b"\x1b[6n");
        assert_eq!(t.responses, b"\x1b[1;3R");
    }

    #[test]
    fn resize_moves_lines_through_scrollback() {
        let mut t = Terminal::new(10, 4);
        t.feed(b"1\r\n2\r\n3\r\n4");
        t.resize(10, 2);
        assert_eq!(t.scrollback.len(), 2);
        assert_eq!(row(&t, 0), "3");
        assert_eq!((t.x, t.y), (1, 1));
        t.resize(8, 4);
        assert_eq!(t.scrollback.len(), 0);
        assert_eq!(row(&t, 0), "1");
        assert_eq!(t.y, 3);
    }

    #[test]
    fn records_commands_and_when_lines_were_written() {
        let mut t = Terminal::new(40, 6);
        t.feed(b"\x1b]7;file://host/tmp/work\x07");
        // The shell says what ran; `;` and line breaks arrive encoded.
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07echo a; ls\r\n\x1b]133;C;cmdline_url=echo a%3B ls%0A  -l%1B\x07a\r\n\x1b]133;D;0\x07");
        // No word from the shell: what is on the screen after the prompt.
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07make  test \r\n\x1b]133;C\x07boom\r\n\x1b]133;D;2\x07");
        // Typed after a space: kept out of histories, by custom.
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07 secret\r\n\x1b]133;C;cmdline_url= secret\x07\x1b]133;D;0\x07");
        // Nothing typed: nothing to remember.
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;C\x07\x1b]133;D;0\x07");
        t.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07");
        let ran: Vec<(&str, Option<i32>, Option<&str>)> = t.ran.iter().map(|r| (r.command.as_str(), r.exit, r.dir.as_deref())).collect();
        assert_eq!(ran, [("echo a; ls\n  -l", Some(0), Some("/tmp/work")), ("make  test", Some(2), Some("/tmp/work"))]);
        let now = crate::clock::now();
        assert!(t.ran.iter().all(|r| now - r.at < 60));
        assert_eq!(t.marks[1].command.as_deref(), Some("make  test"));

        // Rows carry the time they were written; untouched ones none, and
        // rewrapping keeps it.
        let stamps = |t: &Terminal| -> Vec<bool> { (0..8).filter_map(|id| t.line(id)).map(|r| r.stamp != 0).collect() };
        assert_eq!(stamps(&t)[..7], [true, true, true, true, true, true, true]);
        let mut t = Terminal::new(20, 4);
        t.feed(b"the quick brown fox jumps over\r\n\r\nend");
        t.screen[0].stamp = 1_000;
        t.screen[1].stamp = 2_000;
        assert_eq!(stamps(&t), [true, true, false, true]);
        t.resize(12, 4);
        let all: Vec<u32> = (0..3).filter_map(|id| t.line(id)).map(|r| r.stamp).collect();
        assert_eq!(all, [2_000, 2_000, 2_000]);
    }

    #[test]
    fn smart_selection_picks_what_was_meant() {
        let mut t = Terminal::new(30, 6);
        t.feed("see https://example.com/a,b?q=(1) and src/main.rs:12. ok\r\n".as_bytes());
        t.feed("say \"two words\" or 'don't' x\r\nfn f(a, [b, c]) -> <T> \u{4f60}\u{597d} =>".as_bytes());
        let text = |t: &Terminal, id: i64, col: usize| {
            let (start, end) = t.smart_range(id, col);
            t.selection_text(start, end)
        };
        // A URL, though it wraps and holds punctuation; not the comma after.
        assert_eq!(text(&t, 0, 10), "https://example.com/a,b?q=(1)");
        assert_eq!(text(&t, 1, 1), "https://example.com/a,b?q=(1)");
        // A word across the wrap, without the full stop that follows it.
        assert_eq!(text(&t, 1, 9), "src/main.rs:12");
        assert_eq!(text(&t, 1, 22), "src/main.rs:12.");
        assert_eq!(text(&t, 0, 0), "see");
        assert_eq!(t.smart_range(0, 3), ((0, 3), (0, 3)));
        // Quotes and brackets select through their partners; inside them,
        // a click is on a word.
        assert_eq!(text(&t, 2, 4), "\"two words\"");
        assert_eq!(text(&t, 2, 14), "\"two words\"");
        assert_eq!(text(&t, 2, 6), "two");
        assert_eq!(text(&t, 2, 23), "'");
        assert_eq!(text(&t, 3, 4), "(a, [b, c])");
        assert_eq!(text(&t, 3, 14), "(a, [b, c])");
        assert_eq!(text(&t, 3, 8), "[b, c]");
        assert_eq!(text(&t, 3, 19), "<T>");
        // An arrow's `>` pairs with nothing.
        assert_eq!(text(&t, 3, 17), ">");
        // A wide character is selected with both its cells.
        assert_eq!(t.smart_range(3, 24), ((3, 23), (3, 26)));
        assert_eq!(text(&t, 3, 24), "\u{4f60}\u{597d}");
    }

    #[test]
    fn restores_a_transcript() {
        let mut t = Terminal::new(20, 4);
        t.feed("one\r\n\x1b[1;31mred\x1b[0m and \x1b[48;5;22;38;2;1;2;3mgreen\x1b[0m\r\nthe quick brown fox jumps over\r\n".as_bytes());
        t.feed("\x1b]8;;https://example.com/a\x1b\\link\x1b]8;;\x1b\\ e\u{301} \u{4f60}\u{597d}\r\n\r\n$ typing".as_bytes());
        let before = t.selection_text((0, 0), (99, usize::MAX));
        assert!(before.starts_with("one\nred and green\nthe quick brown fox jumps over\nlink e\u{301} \u{4f60}\u{597d}\n\n$ typing"), "{before:?}");
        let saved = t.transcript(1000);
        assert!(!saved.contains(&7) && saved.ends_with(b"$ typing\r\n"));

        // At the same width, and at another: the same text, wrapped to fit.
        for cols in [20, 33] {
            let mut r = Terminal::new(cols, 6);
            r.restore(&saved);
            let after = r.selection_text((0, 0), (99, usize::MAX));
            assert_eq!(after.trim_end(), format!("{}\n\u{2500}\u{2500} Session restored \u{2500}\u{2500}", before.trim_end()), "{cols}");
            // The cursor waits on the line below, for the new shell.
            assert_eq!(r.x, 0);
            let first = r.total_pushed - r.scrollback.len() as i64;
            let red = r.line(first + 1).unwrap().cells[0];
            assert_eq!((red.c, red.fg, red.flags & BOLD), ('r', Color::Indexed(1), BOLD));
            let green = r.line(first + 1).unwrap().cells[8];
            assert_eq!((green.c, green.fg, green.bg), ('g', Color::Rgb(1, 2, 3), Color::Indexed(22)));
            let link = (first..r.total_pushed + 6).find_map(|id| r.link_at(id, 1).filter(|l| !l.path && l.target.contains("example")));
            assert_eq!(link.map(|l| l.target), Some("https://example.com/a".to_string()), "{cols}");
            assert!(r.take_finished().is_empty() && r.responses.is_empty());
        }

        // Only the last rows, from the start of a line; and the main
        // screen, when a full-screen program is showing.
        t.feed(b"\x1b[?1049h\x1b[2Jvim");
        let tail = String::from_utf8(t.transcript(2)).unwrap();
        assert_eq!(tail, "\r\n$ typing\r\n");
        let tail = String::from_utf8(t.transcript(4)).unwrap();
        assert!(tail.starts_with("\x1b]8;;https://example.com/a\x1b\\link"), "{tail:?}");

        // Nothing saved, nothing shown; and a file that is more than text
        // is not replayed.
        let mut r = Terminal::new(20, 4);
        r.restore(b"");
        assert_eq!(r.selection_text((0, 0), (9, usize::MAX)).trim(), "");
        r.set_scrollback_limit(77);
        r.restore(b"hello\x1b]0;title\x07\x1b[6n\r\n");
        assert_eq!(r.selection_text((0, 0), (9, usize::MAX)).trim(), "");
        assert!(r.title.is_empty() && r.responses.is_empty());
        assert_eq!(r.scrollback_limit, 77);
    }

    #[test]
    fn rewraps_text_when_the_width_changes() {
        let all = |t: &Terminal| -> Vec<(String, bool)> {
            let first = t.total_pushed - t.scrollback.len() as i64;
            (first..t.total_pushed + t.rows as i64)
                .map(|id| t.line(id).unwrap())
                .map(|r| (r.cells.iter().map(|c| c.c).collect::<String>().trim_end().to_string(), r.wrapped))
                .collect()
        };
        let mut t = Terminal::new(20, 4);
        t.feed(b"one\r\nthe quick brown fox jumps over\r\n\r\n$ typing");
        assert_eq!(all(&t)[1..3], [("the quick brown fox".into(), true), ("jumps over".into(), false)]);
        let text = t.selection_text((0, 0), (4, usize::MAX));
        assert_eq!(text, "one\nthe quick brown fox jumps over\n\n$ typing");

        // Narrower: long lines take more rows, the oldest scroll away, and
        // the cursor stays after the text it followed.
        t.resize(8, 4);
        assert_eq!(
            all(&t),
            [
                ("one".into(), false),
                ("the quic".into(), true),
                ("k brown".into(), true),
                ("fox jump".into(), true),
                ("s over".into(), false),
                ("".into(), false),
                ("$ typing".into(), false),
            ]
        );
        assert_eq!((t.scrollback.len(), t.x, t.y, t.wrap_pending), (3, 7, 3, true));
        let first = t.total_pushed - 3;
        assert_eq!(t.selection_text((first, 0), (first + 6, usize::MAX)), text);
        // Typing carries on where it left off.
        t.feed(b"!");
        assert_eq!(all(&t)[6..], [("$ typing".into(), true), ("!".into(), false)]);

        // Wider again: everything is back on its own line.
        t.resize(40, 4);
        assert_eq!(
            all(&t),
            [
                ("one".into(), false),
                ("the quick brown fox jumps over".into(), false),
                ("".into(), false),
                ("$ typing!".into(), false),
            ]
        );
        assert_eq!((t.scrollback.len(), t.x, t.y, t.wrap_pending), (0, 9, 3, false));
        t.resize(20, 4);
        t.resize(20, 3);
        assert_eq!(t.selection_text((t.top_id() - 2, 0), (t.top_id() + 2, usize::MAX)), "one\nthe quick brown fox jumps over\n\n$ typing!");

        // Wide characters are never split, and the gap they leave at the
        // edge does not become a space.
        let mut t = Terminal::new(6, 3);
        t.feed("abcde日本語x".as_bytes());
        assert_eq!(all(&t)[0], ("abcde".into(), true));
        t.resize(7, 3);
        assert_eq!(t.selection_text((0, 0), (1, usize::MAX)), "abcde日本語x");
        assert_eq!(all(&t)[0].0.replace(' ', ""), "abcde日");
        t.resize(3, 4);
        for id in t.total_pushed - t.scrollback.len() as i64..t.total_pushed + 4 {
            let row = t.line(id).unwrap();
            assert!(row.cells[0].flags & WIDE_CONT == 0);
            assert!(row.cells.last().unwrap().flags & WIDE == 0);
        }
        t.resize(12, 4);
        assert_eq!(t.selection_text((0, 0), (0, usize::MAX)), "abcde日本語x");
        assert_eq!(t.scrollback.len(), 0);

        // Coloured cells and erased-to-colour backgrounds survive.
        let mut t = Terminal::new(10, 2);
        t.feed(b"\x1b[31mred\x1b[0m \x1b[44m\x1b[K");
        t.resize(4, 2);
        t.resize(12, 2);
        assert_eq!(t.line(0).unwrap().cells[1].fg, Color::Indexed(1));
        assert_eq!(t.line(0).unwrap().cells[9].bg, Color::Indexed(4));
    }

    #[test]
    fn annotations_follow_their_text() {
        let mut t = Terminal::new(10, 4);
        t.feed(b"hello world wide text\r\n");
        // "world wide" runs from the first row onto the second.
        assert!(t.annotate((0, 6), (1, 5), "  a\nnote\x07 "));
        assert_eq!(t.notes, vec![Note { line: 0, offset: 6, len: 10, text: "a note".into() }]);
        assert_eq!(t.note_spans(), vec![((0, 6), (1, 5))]);
        assert_eq!(t.note_at((1, 2)).map(|n| n.text.as_str()), Some("a note"));
        assert_eq!(t.note_at((0, 5)), None);
        assert_eq!(t.note_at((1, 6)), None);

        // Rewrapped wider, it is still on "world wide".
        t.resize(20, 4);
        assert_eq!(t.note_spans(), vec![((0, 6), (0, 15))]);
        assert_eq!(t.selection_text((0, 6), (0, 15)), "world wide");

        // Saved with the session and shown again, at another width.
        let saved = t.transcript(100);
        let mut back = Terminal::new(8, 4);
        back.restore(&saved);
        assert_eq!(back.notes.len(), 1, "{:?}", String::from_utf8_lossy(&saved));
        let (a, b) = back.note_spans()[0];
        assert_eq!(back.selection_text(a, b), "world wide");
        assert_eq!(back.note_at(a).unwrap().text, "a note");

        // A note over part of it replaces it; an empty one removes notes.
        t.annotate((0, 12), (0, 15), "wide");
        assert_eq!(t.notes.iter().map(|n| n.text.as_str()).collect::<Vec<_>>(), ["wide"]);
        t.annotate((0, 0), (0, 19), "");
        assert!(t.notes.is_empty());

        // Programs can add them, as in iTerm2.
        let mut p = Terminal::new(20, 4);
        p.feed(b"ab\x1b]1337;AddAnnotation=3|from a | program\x07cdefg\r\n");
        assert_eq!(p.notes, vec![Note { line: 0, offset: 2, len: 3, text: "from a | program".into() }]);
        p.feed(b"\x1b]1337;AddAnnotation=elsewhere|2|5|0\x07");
        assert_eq!(p.notes[1], Note { line: 0, offset: 5, len: 2, text: "elsewhere".into() });
        // Not on the alternate screen; and Cmd+K clears them.
        p.feed(b"\x1b[?1049h\x1b]1337;AddAnnotation=2|alt\x07");
        assert_eq!(p.notes.len(), 2);
        assert!(p.note_spans().is_empty());
        p.feed(b"\x1b[?1049l");
        p.clear_buffer();
        assert!(p.notes.is_empty());
    }

    #[test]
    fn reflow_keeps_the_view_and_prompt_marks() {
        let mut t = Terminal::new(20, 4);
        for i in 0..6 {
            t.feed(format!("\x1b]133;A\x07$ cmd{i}\r\n\x1b]133;C\x07output number {i} is long\r\n\x1b]133;D;0\x07").as_bytes());
        }
        t.feed(b"\x1b]133;A\x07$ ");
        let prompts = |t: &Terminal| -> Vec<String> {
            t.marks.iter().map(|m| t.line_text_at(m.prompt).unwrap().0).collect()
        };
        // The prompt being typed at is left for the shell to redraw, so only
        // the finished ones are compared.
        let before = prompts(&t)[..6].to_vec();
        assert_eq!(before[2], "$ cmd2");
        // Scroll back so that "$ cmd2" is the first line shown.
        t.scroll_to_top_line(t.marks[2].prompt);
        let shown = |t: &Terminal| t.line_text_at(t.top_id()).unwrap().0;
        assert_eq!(shown(&t), "$ cmd2");

        for cols in [9, 33, 5, 20] {
            t.resize(cols, 4);
            assert_eq!(prompts(&t)[..6], before[..], "{cols} columns");
            assert_eq!(t.marks[6].prompt, t.cursor_line(), "{cols} columns");
            assert_eq!(shown(&t), "$ cmd2", "{cols} columns");
            // Each command's output is still exactly its output.
            let m = &t.marks[3];
            let output = t.selection_text((m.output.unwrap(), 0), (m.end.unwrap() - 1, usize::MAX));
            assert_eq!(output, "output number 3 is long", "{cols} columns");
        }
        assert_eq!(t.last_output().map(|(a, b)| t.selection_text((a, 0), (b, usize::MAX))).as_deref(), Some("output number 5 is long"));

        {
            // At a prompt, the prompt's rows are blanked rather than rewrapped,
            // so the shell's own redraw lands where it expects to.
            let mut t = Terminal::new(20, 6);
            let two_line = "\x1b]133;D;0\x07\x1b]133;A\x07a first prompt line\r\n> ";
            t.feed(format!("{two_line}ls\r\n\x1b]133;C\x07some output here\r\n{two_line}typed").as_bytes());
            assert_eq!((t.marks[1].prompt, t.cursor_line()), (3, 4));
            t.resize(10, 6);
            // "some output here" now takes two rows; the prompt is still two
            // rows, the last one under the cursor, and both are empty.
            let prompt = t.marks[1].prompt;
            assert_eq!((t.cursor_line() - prompt, t.x), (1, 0));
            assert_eq!(t.line_text_at(prompt - 1).unwrap().0, "some output here");
            assert!((prompt..=t.cursor_line()).all(|id| t.line(id).unwrap().is_blank()));
            // A shell that redraws only its last line (bash) keeps its prompt.
            let mut t = Terminal::new(20, 6);
            let bash = two_line.replace("133;A", "133;A;redraw=0");
            t.feed(format!("{bash}ls\r\n\x1b]133;C\x07out\r\n{bash}typed").as_bytes());
            t.resize(10, 6);
            assert_eq!(t.line_text_at(t.cursor_line()).unwrap().0, "> typed");
            // Marks without command reports might be a program's output: kept.
            let mut t = Terminal::new(20, 6);
            t.feed(b"\x1b]133;A\x07$ long running output follows the prompt");
            t.resize(10, 6);
            assert!(t.line_text_at(t.cursor_line()).unwrap().0.ends_with("the prompt"));
        }

        // While a full-screen program runs, the normal screen still reflows
        // underneath it and comes back intact.
        t.scroll_to_bottom();
        t.feed(b"\x1b[?1049h\x1b[Hfull screen");
        t.resize(11, 6);
        assert_eq!(t.selection_text((t.total_pushed, 0), (t.total_pushed, usize::MAX)), "full screen");
        t.feed(b"\x1b[?1049l");
        assert_eq!(prompts(&t)[..6], before[..]);
        assert_eq!((t.x, t.marks[6].prompt), (0, t.cursor_line()));
    }

    #[test]
    fn badge_format_and_user_variables() {
        use base64::Engine;
        let b64 = |text: &str| base64::engine::general_purpose::STANDARD.encode(text);
        let mut t = Terminal::new(20, 4);
        assert_eq!(t.badge, None);
        t.feed(format!("\x1b]1337;SetBadgeFormat={}\x07", b64("\\(user.gitBranch) on \\(session.hostname)")).as_bytes());
        assert_eq!(t.badge.as_deref(), Some("\\(user.gitBranch) on \\(session.hostname)"));
        t.feed(format!("\x1b]1337;SetUserVar=gitBranch={}\x1b\\", b64("main\n\x1b[31m")).as_bytes());
        assert_eq!(t.user_vars["gitBranch"], "main[31m", "control characters are dropped");
        // Junk is ignored: bad base64, odd names, oversized values.
        t.feed(b"\x1b]1337;SetBadgeFormat=!!!\x07");
        t.feed(format!("\x1b]1337;SetUserVar=a b={}\x07", b64("x")).as_bytes());
        t.feed(format!("\x1b]1337;SetUserVar=big={}\x07", b64(&"x".repeat(5000))).as_bytes());
        assert_eq!(t.badge.as_deref(), Some("\\(user.gitBranch) on \\(session.hostname)"));
        assert_eq!(t.user_vars.len(), 1);
        // An empty format takes the badge away.
        t.feed(b"\x1b]1337;SetBadgeFormat=\x07");
        assert_eq!(t.badge.as_deref(), Some(""));
        // Nothing was printed.
        assert_eq!(t.line_text_at(0).map(|l| l.0.trim().to_string()).unwrap_or_default(), "");
    }

    #[test]
    fn modes_and_title() {
        let mut t = Terminal::new(10, 2);
        t.feed(b"\x1b[?1h\x1b[?2004h\x1b[?1002;1006h\x1b]0;hello;world\x07\x1b[5 q");
        assert!(t.app_cursor && t.bracketed_paste && t.mouse_sgr);
        assert_eq!(t.mouse_mode, 2);
        assert_eq!(t.title, "hello;world");
        assert_eq!(t.cursor_shape, 5);
        t.feed(b"\x1b]7;file://host/tmp/a%20b\x1b\\");
        assert_eq!(t.cwd.as_deref(), Some("/tmp/a b"));
    }
}
