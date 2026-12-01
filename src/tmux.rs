//! tmux integration (`tmux -CC`, control mode).
//!
//! In control mode tmux stops drawing a screen and instead speaks a line
//! protocol: it reports each pane's output and every change to its windows,
//! and accepts ordinary tmux commands. Zero then shows tmux windows as tabs
//! and tmux panes as splits, all native, while the sessions live in tmux.
//!
//! This module is the protocol: it turns the bytes tmux sends into
//! [`Event`]s and matches replies to the commands that asked for them.

use std::collections::VecDeque;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// A command whose reply we are waiting for. tmux answers in order.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Request {
    /// `list-windows`: every window's id, layout and name.
    Windows,
    /// `capture-pane`: what a pane showed before we attached.
    Capture(u32),
    /// Where a pane's cursor is.
    Cursor(u32),
    /// Nothing to do with the reply.
    Other,
}

/// A window's arrangement of panes, as tmux describes it. Sizes and
/// positions are in cells.
#[derive(Clone, PartialEq, Debug)]
pub enum Layout {
    Pane { id: u32, w: usize, h: usize },
    /// `side`: children are left to right; otherwise top to bottom.
    Split { side: bool, w: usize, h: usize, children: Vec<Layout> },
}

impl Layout {
    pub fn size(&self) -> (usize, usize) {
        match self {
            Layout::Pane { w, h, .. } | Layout::Split { w, h, .. } => (*w, *h),
        }
    }

    /// Every pane: id, columns, rows.
    pub fn panes(&self) -> Vec<(u32, usize, usize)> {
        match self {
            Layout::Pane { id, w, h } => vec![(*id, *w, *h)],
            Layout::Split { children, .. } => children.iter().flat_map(Layout::panes).collect(),
        }
    }

    /// Parse a layout string such as
    /// `8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}`.
    pub fn parse(text: &str) -> Option<Layout> {
        // The leading field is a checksum.
        let (_, body) = text.split_once(',')?;
        let mut rest = body.as_bytes();
        let layout = Layout::node(&mut rest, 0)?;
        rest.is_empty().then_some(layout)
    }

    fn node(rest: &mut &[u8], depth: usize) -> Option<Layout> {
        fn number(rest: &mut &[u8]) -> Option<usize> {
            let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
            let value = std::str::from_utf8(&rest[..digits]).ok()?.parse().ok()?;
            *rest = &rest[digits..];
            Some(value)
        }
        fn expect(rest: &mut &[u8], byte: u8) -> Option<()> {
            (rest.first() == Some(&byte)).then(|| *rest = &rest[1..])
        }
        if depth > 32 {
            return None;
        }
        // WxH,X,Y then either ,id or a bracketed list of children.
        let w = number(rest)?;
        expect(rest, b'x')?;
        let h = number(rest)?;
        expect(rest, b',')?;
        number(rest)?;
        expect(rest, b',')?;
        number(rest)?;
        let (open, close, side) = match rest.first()? {
            b',' => {
                *rest = &rest[1..];
                return Some(Layout::Pane { id: number(rest)? as u32, w, h });
            }
            b'{' => (b'{', b'}', true),
            b'[' => (b'[', b']', false),
            _ => return None,
        };
        expect(rest, open)?;
        let mut children = vec![Layout::node(rest, depth + 1)?];
        while rest.first() == Some(&b',') {
            *rest = &rest[1..];
            children.push(Layout::node(rest, depth + 1)?);
        }
        expect(rest, close)?;
        Some(Layout::Split { side, w, h, children })
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Window {
    pub id: u32,
    pub layout: Layout,
    pub name: String,
}

/// Something tmux told us.
#[derive(Clone, PartialEq, Debug)]
pub enum Event {
    /// A pane printed something.
    Output(u32, Vec<u8>),
    /// The complete list of windows (reply to [`Request::Windows`]).
    Windows(Vec<Window>),
    /// A window's panes were added, removed or resized.
    LayoutChanged(u32, Layout),
    /// A window appeared: ask for the list again.
    WindowAdded,
    WindowClosed(u32),
    WindowRenamed(u32, String),
    /// A pane's earlier contents, line by line.
    Captured(u32, Vec<String>),
    /// A pane's cursor: column and row.
    Cursor(u32, usize, usize),
    /// tmux is done with us (detached, or the session ended).
    Exit,
}

/// The format asked of `list-windows`.
pub const WINDOW_FORMAT: &str = "#{window_id} #{window_layout} #{window_name}";

/// The way to send tmux commands. Every pane shown from a tmux session has
/// a copy, so typing in any of them goes down the one connection, and the
/// replies can still be matched to their commands.
#[derive(Clone)]
pub struct Link {
    /// Writes to the terminal `tmux -CC` is running in.
    tx: Sender<Vec<u8>>,
    waiting: Arc<Mutex<VecDeque<Request>>>,
}

impl Link {
    pub fn send(&self, request: Request, command: &str) {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.push_back(request);
        let _ = self.tx.send(format!("{command}\n").into_bytes());
    }

    /// Type `bytes` into a pane.
    pub fn type_into(&self, pane: u32, bytes: &[u8]) {
        for command in send_keys(pane, bytes) {
            self.send(Request::Other, &command);
        }
    }
}

pub struct Client {
    pub link: Link,
    /// The unfinished last line.
    line: Vec<u8>,
    /// Lines of the reply being received, and whether it answers one of
    /// our commands (tmux also sends a block of its own at startup).
    block: Option<(Vec<Vec<u8>>, bool)>,
    /// The size tmux was last told the window is, in cells.
    pub size: (usize, usize),
    /// The windows that existed when we attached have been shown.
    pub attached: bool,
}

impl Client {
    /// `tx` writes to the terminal tmux is running in.
    pub fn new(tx: Sender<Vec<u8>>) -> Client {
        let link = Link { tx, waiting: Arc::new(Mutex::new(VecDeque::new())) };
        Client { link, line: Vec::new(), block: None, size: (0, 0), attached: false }
    }

    /// Take in bytes from tmux.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        for &byte in bytes {
            if byte != b'\n' {
                self.line.push(byte);
                continue;
            }
            let mut line = std::mem::take(&mut self.line);
            // The terminal line discipline turns tmux's "\n" into "\r\n".
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.handle(line, &mut events);
        }
        events
    }

    fn handle(&mut self, line: Vec<u8>, events: &mut Vec<Event>) {
        let text = String::from_utf8_lossy(&line);
        let mut words = text.split(' ');
        let first = words.next().unwrap_or("");
        // Inside a reply, everything up to %end or %error is its text.
        if let Some((lines, ours)) = &mut self.block {
            if first != "%end" && first != "%error" {
                lines.push(line);
                return;
            }
            let (lines, ours) = (std::mem::take(lines), *ours);
            self.block = None;
            if ours {
                let next = self.link.waiting.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
                let request = next.unwrap_or(Request::Other);
                if first == "%end" {
                    self.reply(request, lines, events);
                }
            }
            return;
        }
        let id = |word: Option<&str>, sigil: char| word?.strip_prefix(sigil)?.parse::<u32>().ok();
        match first {
            // %begin <time> <number> <flags>: flags is 1 for our commands.
            "%begin" => self.block = Some((Vec::new(), words.nth(2) == Some("1"))),
            "%output" => {
                let Some(pane) = id(words.next(), '%') else { return };
                // The data is the rest of the line, bytes and all.
                let start = line.iter().enumerate().filter(|(_, b)| **b == b' ').nth(1).map(|(i, _)| i + 1);
                events.push(Event::Output(pane, unescape(&line[start.unwrap_or(line.len())..])));
            }
            "%layout-change" => {
                let (window, layout) = (id(words.next(), '@'), words.next().and_then(Layout::parse));
                if let (Some(window), Some(layout)) = (window, layout) {
                    events.push(Event::LayoutChanged(window, layout));
                }
            }
            "%window-add" => events.push(Event::WindowAdded),
            "%window-close" | "%unlinked-window-close" => {
                if let Some(window) = id(words.next(), '@') {
                    events.push(Event::WindowClosed(window));
                }
            }
            "%window-renamed" => {
                if let Some(window) = id(words.next(), '@') {
                    events.push(Event::WindowRenamed(window, words.collect::<Vec<_>>().join(" ")));
                }
            }
            "%exit" => events.push(Event::Exit),
            _ => {}
        }
    }

    fn reply(&mut self, request: Request, lines: Vec<Vec<u8>>, events: &mut Vec<Event>) {
        let text = |line: &Vec<u8>| String::from_utf8_lossy(line).into_owned();
        match request {
            Request::Windows => {
                let windows = lines.iter().filter_map(|line| {
                    let line = text(line);
                    let mut parts = line.splitn(3, ' ');
                    let id = parts.next()?.strip_prefix('@')?.parse().ok()?;
                    let layout = Layout::parse(parts.next()?)?;
                    Some(Window { id, layout, name: parts.next().unwrap_or("").to_string() })
                });
                events.push(Event::Windows(windows.collect()));
            }
            Request::Capture(pane) => events.push(Event::Captured(pane, lines.iter().map(text).collect())),
            Request::Cursor(pane) => {
                let line = lines.first().map(text).unwrap_or_default();
                let mut numbers = line.split(' ').filter_map(|n| n.parse::<usize>().ok());
                if let (Some(x), Some(y)) = (numbers.next(), numbers.next()) {
                    events.push(Event::Cursor(pane, x, y));
                }
            }
            Request::Other => {}
        }
    }
}

/// Undo tmux's escaping of pane output: `\ooo` is a byte in octal.
fn unescape(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let octal = |b: u8| (b'0'..=b'7').contains(&b);
        if data[i] == b'\\' && i + 3 < data.len() && data[i + 1..i + 4].iter().all(|b| octal(*b)) {
            let value = data[i + 1..i + 4].iter().fold(0u32, |n, b| n * 8 + (b - b'0') as u32);
            out.push(value as u8);
            i += 4;
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

/// The command that types `bytes` into a pane. Long input is split so no
/// single command grows too large.
pub fn send_keys(pane: u32, bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(200)
        .map(|chunk| {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            format!("send-keys -t %{pane} -H {}", hex.join(" "))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_layouts() {
        let one = Layout::parse("b25d,80x24,0,0,0").unwrap();
        assert_eq!(one, Layout::Pane { id: 0, w: 80, h: 24 });
        let two = Layout::parse("8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}").unwrap();
        assert_eq!(two.size(), (80, 24));
        assert_eq!(two.panes(), vec![(0, 40, 24), (1, 39, 24)]);
        // Nested: a column whose bottom half is split in two.
        let nested = Layout::parse("c1f2,100x30,0,0[100x15,0,0,3,100x14,0,16{50x14,0,16,4,49x14,51,16,12}]").unwrap();
        let Layout::Split { side: false, children, .. } = &nested else { panic!("{nested:?}") };
        assert!(matches!(children[1], Layout::Split { side: true, .. }));
        assert_eq!(nested.panes(), vec![(3, 100, 15), (4, 50, 14), (12, 49, 14)]);
        for bad in ["", "80x24,0,0,0", "x,80x24,0,0{", "x,80x24,0,0{40x24,0,0,0", "x,80x24,0,0,1junk"] {
            assert_eq!(Layout::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn follows_a_session() {
        let (tx, sent) = std::sync::mpsc::channel();
        let mut client = Client::new(tx);
        // What tmux 3.3a really sends on attach (line endings as they
        // arrive through a terminal), split awkwardly across reads.
        let events = client.feed(b"%begin 1796006351 260 0\r\n%end 1796006351 260 0\r\n%window-add @0\r\n%sessi");
        assert_eq!(events, vec![Event::WindowAdded]);
        assert!(client.feed(b"ons-changed\r\n%session-changed $0 0\r\n").is_empty());

        client.link.send(Request::Windows, &format!("list-windows -F \"{WINDOW_FORMAT}\""));
        assert!(sent.recv().unwrap().ends_with(b"#{window_name}\"\n"));
        // Typing in a pane goes through the same queue as other commands.
        client.link.clone().type_into(0, b"x");
        assert_eq!(sent.recv().unwrap(), b"send-keys -t %0 -H 78\n");
        client.link.send(Request::Cursor(0), "display-message …");
        let events = client.feed(
            b"%begin 1796006352 266 1\r\n@0 b25d,80x24,0,0,0 my shell\r\n%end 1796006352 266 1\r\n\
              %begin 1 267 1\r\n%end 1 267 1\r\n\
              %layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *\r\n\
              %window-renamed @0 new name\r\n\
              %begin 1 268 1\r\n7 3 40 24\r\n%end 1 268 1\r\n",
        );
        let Event::Windows(windows) = &events[0] else { panic!("{events:?}") };
        assert_eq!((windows[0].id, windows[0].name.as_str()), (0, "my shell"));
        assert!(matches!(&events[1], Event::LayoutChanged(0, Layout::Split { side: true, .. })));
        assert_eq!(events[2..], [Event::WindowRenamed(0, "new name".into()), Event::Cursor(0, 7, 3)]);

        // Output: control characters and backslashes arrive in octal,
        // everything else (including UTF-8) as it is.
        let events = client.feed("%output %12 hi\\033[1m \\134 ✔\\015\\012\r\n".as_bytes());
        assert_eq!(events, vec![Event::Output(12, "hi\x1b[1m \\ ✔\r\n".as_bytes().to_vec())]);
        // A reply that looks like a notification is still reply text, and
        // a failed command produces nothing.
        client.link.send(Request::Capture(3), "capture-pane");
        client.link.send(Request::Windows, "list-windows");
        let events = client.feed(b"%begin 1 300 1\n%output %1 x\nplain\n%end 1 300 1\n%begin 1 301 1\nno such\n%error 1 301 1\n%exit\n");
        assert_eq!(events, vec![Event::Captured(3, vec!["%output %1 x".into(), "plain".into()]), Event::Exit]);
    }

    #[test]
    fn encodes_typing() {
        assert_eq!(send_keys(3, b"ls\r"), vec!["send-keys -t %3 -H 6c 73 0d"]);
        let long = send_keys(1, &[b'a'; 450]);
        assert_eq!(long.len(), 3);
        assert!(long[2].ends_with("61") && long[2].matches("61").count() == 50);
    }
}
