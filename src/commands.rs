//! Command history: the commands run in Zero's sessions, as shell
//! integration reports them, with how each ended, how long it took, when
//! and where. Cmd+Shift+; lists them; Return pastes one at the prompt.
//!
//! They are kept in `command_history`, beside the config file and readable
//! only by the user, one command per line, newest last:
//!
//! ```text
//! 1764500000	0	1250	/Users/me/src	cargo test
//! ```
//!
//! (when it started, exit status or `-`, milliseconds, directory, command;
//! tabs between them, with `%09`, `%0A` and `%25` for a tab, a line break
//! and a percent sign inside one).

use std::path::PathBuf;

use crate::term::Ran;

/// Commands kept.
pub const MAX: usize = 500;

#[derive(Clone, PartialEq, Debug)]
pub struct Entry {
    pub command: String,
    pub exit: Option<i32>,
    pub took_ms: u64,
    pub at: u64,
    pub dir: String,
}

fn encode(text: &str) -> String {
    text.replace('%', "%25").replace('\t', "%09").replace('\n', "%0A").replace('\r', "")
}

fn decode(text: &str) -> String {
    text.replace("%09", "\t").replace("%0A", "\n").replace("%25", "%")
}

pub fn serialize(list: &[Entry]) -> String {
    let mut out = String::new();
    // Oldest first, so the file reads like a shell's history.
    for entry in list.iter().rev() {
        let exit = entry.exit.map_or("-".to_string(), |code| code.to_string());
        out.push_str(&format!("{}\t{exit}\t{}\t{}\t{}\n", entry.at, entry.took_ms, encode(&entry.dir), encode(&entry.command)));
    }
    out
}

/// Parse the file: newest first. Lines that make no sense are skipped.
pub fn parse(text: &str) -> Vec<Entry> {
    let mut list: Vec<Entry> = Vec::new();
    for line in text.lines() {
        let mut fields = line.splitn(5, '\t');
        let (Some(at), Some(exit), Some(took), Some(dir), Some(command)) = (fields.next(), fields.next(), fields.next(), fields.next(), fields.next()) else { continue };
        let (Ok(at), Ok(took_ms)) = (at.parse::<u64>(), took.parse::<u64>()) else { continue };
        let command = decode(command);
        if command.trim().is_empty() || command.len() > 8192 {
            continue;
        }
        list.retain(|old| old.command != command);
        list.push(Entry { command, exit: exit.parse().ok(), took_ms, at, dir: decode(dir) });
    }
    list.reverse();
    list.truncate(MAX);
    list
}

/// The history, newest first, and the file it is kept in (if it is).
#[derive(Default)]
pub struct Log {
    pub list: Vec<Entry>,
    path: Option<PathBuf>,
    /// Whether it is written to disk at all.
    keep: bool,
}

impl Log {
    /// Load from `command_history` beside the config file at `config`.
    /// With `keep` off nothing is read, and nothing will be written.
    pub fn load(config: Option<PathBuf>, keep: bool) -> Log {
        let path = config.map(|p| p.with_file_name("command_history"));
        let text = path.as_ref().filter(|_| keep).and_then(|p| {
            let small = std::fs::metadata(p).ok()?.len() <= 16 << 20;
            small.then(|| std::fs::read_to_string(p).ok())?
        });
        Log { list: text.map(|t| parse(&t)).unwrap_or_default(), path, keep }
    }

    /// Start or stop keeping it on disk. Stopping removes the file; what
    /// is in memory stays until Zero quits.
    pub fn set_keep(&mut self, keep: bool) {
        if keep == self.keep {
            return;
        }
        self.keep = keep;
        match (&self.path, keep) {
            (Some(path), false) => {
                let _ = std::fs::remove_file(path);
            }
            _ => {
                let _ = self.save();
            }
        }
    }

    /// Remember a command that has finished. The same command run before
    /// is kept once, as it went this time.
    pub fn record(&mut self, ran: Ran) -> std::io::Result<()> {
        if ran.command.trim().is_empty() {
            return Ok(());
        }
        self.list.retain(|old| old.command != ran.command);
        let entry = Entry { command: ran.command, exit: ran.exit, took_ms: ran.took.as_millis() as u64, at: ran.at, dir: ran.dir.unwrap_or_default() };
        self.list.insert(0, entry);
        self.list.truncate(MAX);
        self.save()
    }

    pub fn forget(&mut self, command: &str) -> std::io::Result<()> {
        self.list.retain(|old| old.command != command);
        self.save()
    }

    fn save(&self) -> std::io::Result<()> {
        use std::io::Write;
        let Some(path) = self.path.as_ref().filter(|_| self.keep) else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let partial = path.with_extension("partial");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&partial)?.write_all(serialize(&self.list).as_bytes())?;
        std::fs::rename(&partial, path)
    }

    /// The rows the panel shows: each command, and a note beside it.
    pub fn rows(&self, now: u64) -> Vec<(String, String)> {
        let home = std::env::var("HOME").unwrap_or_default();
        self.list.iter().map(|entry| (entry.command.clone(), note(entry, now, &home))).collect()
    }
}

/// "✓  3.2s  14:02  ~/src": how it ended, how long it took if that is
/// worth saying, when, and where.
pub fn note(entry: &Entry, now: u64, home: &str) -> String {
    let mut parts = vec![match entry.exit {
        Some(0) => "\u{2713}".to_string(),
        Some(code) => format!("\u{2717} {code}"),
        None => "\u{2013}".to_string(),
    }];
    let secs = entry.took_ms as f64 / 1000.0;
    if secs >= 3600.0 {
        parts.push(format!("{}h{:02}m", secs as u64 / 3600, secs as u64 % 3600 / 60));
    } else if secs >= 60.0 {
        parts.push(format!("{}m{:02}s", secs as u64 / 60, secs as u64 % 60));
    } else if secs >= 1.0 {
        parts.push(format!("{secs:.1}s"));
    }
    let when = crate::clock::label(entry.at, now, false);
    if !when.is_empty() {
        parts.push(when);
    }
    if !entry.dir.is_empty() {
        parts.push(match entry.dir.strip_prefix(home).filter(|rest| !home.is_empty() && (rest.is_empty() || rest.starts_with('/'))) {
            Some(rest) => format!("~{rest}"),
            None => entry.dir.clone(),
        });
    }
    parts.join("  ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ran(command: &str, exit: Option<i32>, ms: u64, dir: Option<&str>) -> Ran {
        Ran { command: command.into(), exit, took: Duration::from_millis(ms), at: 1_764_500_000, dir: dir.map(String::from) }
    }

    #[test]
    fn records_and_round_trips() {
        let mut log = Log::default();
        log.record(ran("cargo test", Some(0), 3_250, Some("/Users/me/src/zero"))).unwrap();
        log.record(ran("false", Some(1), 2, None)).unwrap();
        log.record(ran("for x in a b\ndo\techo 100%\ndone", None, 75_000, Some("/tmp"))).unwrap();
        log.record(ran("  ", Some(0), 1, None)).unwrap();
        // Run again: once in the list, at the top, as it went this time.
        log.record(ran("cargo test", Some(101), 7_300_000, Some("/Users/me"))).unwrap();
        let commands: Vec<&str> = log.list.iter().map(|e| e.command.as_str()).collect();
        assert_eq!(commands, ["cargo test", "for x in a b\ndo\techo 100%\ndone", "false"]);

        let text = serialize(&log.list);
        assert!(text.starts_with("1764500000\t1\t2\t\tfalse\n"), "{text}");
        assert!(text.contains("\t-\t75000\t/tmp\tfor x in a b%0Ado%09echo 100%25%0Adone\n"), "{text}");
        assert_eq!(parse(&text), log.list);
        // Damage is skipped, and a command listed twice counts once.
        let parsed = parse("junk\n1\t0\t5\t/a\tls\nx\t0\t5\t/a\tpwd\n2\t-\t9\t/b\tls\n3\t0\t1\t\t \n");
        assert_eq!(parsed.len(), 1);
        assert_eq!((parsed[0].at, parsed[0].exit, parsed[0].dir.as_str()), (2, None, "/b"));

        let now = 1_764_500_000 + 5;
        let notes: Vec<String> = log.list.iter().map(|e| note(e, now, "/Users/me")).collect();
        let time = crate::clock::label(1_764_500_000, now, false);
        assert_eq!(notes[0], format!("\u{2717} 101  2h01m  {time}  ~"));
        assert_eq!(notes[1], format!("\u{2013}  1m15s  {time}  /tmp"));
        assert_eq!(notes[2], format!("\u{2717} 1  {time}"));
        log.forget("false").unwrap();
        assert_eq!(log.list.len(), 2);
    }

    #[test]
    fn keeps_the_file_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("zero-commands-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // (Another test narrows the process's umask for a moment; a folder
        // made just then would not be one we can use.)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let config = dir.join("config");
        let file = dir.join("command_history");

        let mut log = Log::load(Some(config.clone()), false);
        log.record(ran("ls", Some(0), 1, None)).unwrap();
        assert!(!file.exists());
        log.set_keep(true);
        log.record(ran("pwd", Some(0), 1, None)).unwrap();
        assert_eq!(Log::load(Some(config.clone()), true).list.len(), 2);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        log.set_keep(false);
        assert!(!file.exists());
        assert_eq!(log.list.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
