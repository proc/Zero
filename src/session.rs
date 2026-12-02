//! Session restoration: the windows, tabs and splits that were open, and
//! what each pane showed, kept on disk as Zero runs so that they come back
//! the next time it is opened, whether it was quit, crashed or the machine
//! went down.
//!
//! It all lives in `session/`, beside the config file, readable only by
//! the user:
//!
//! - `layout`: the windows, in the format of a window arrangement, each
//!   pane line preceded by `content <key>`;
//! - `<key>.screen`: that pane's text and colours (see
//!   [`Terminal::transcript`](crate::term::Terminal::transcript));
//! - `lock`: held by the running Zero that owns the session. A second Zero
//!   started with the same config neither restores nor saves.
//!
//! Programs cannot be brought back: each pane starts its profile's command
//! afresh, in the directory it was in, under what it showed before.

use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};

use crate::arrange::{self, Arrangement, Tree, Window};

/// Rows of history kept per pane, and the most a pane's file may hold.
pub const MAX_ROWS: usize = 10_000;
pub const MAX_BYTES: usize = 8 << 20;
/// How often the session is written while Zero runs.
pub const INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

const NAME: &str = "session";

/// What was read back: the windows, and each pane's contents by key.
#[derive(Default, Debug)]
pub struct Saved {
    pub windows: Vec<Window>,
    pub contents: HashMap<String, Vec<u8>>,
}

impl Saved {
    /// Take the contents of `window`'s panes out, for the window to show.
    pub fn take(&mut self, window: &Window) -> HashMap<String, Vec<u8>> {
        let mut taken = HashMap::new();
        for tab in &window.tabs {
            each_key(tab, &mut |key| {
                if let Some(bytes) = self.contents.remove(key) {
                    taken.insert(key.to_string(), bytes);
                }
            });
        }
        taken
    }
}

pub struct Session {
    dir: PathBuf,
    /// Held for as long as this Zero runs.
    _lock: File,
    /// Told apart from every other run's keys.
    run: String,
    /// What is on disk: the layout, and a digest of each pane's file.
    layout: Option<String>,
    written: HashMap<String, u64>,
}

/// A key names a file, so it may be nothing but letters, digits, `.`, `-`.
fn valid_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-') && !key.starts_with('.')
}

fn digest(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// Write a file so that it is either the old one or the new one, never
/// half of either, and private to the user.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let partial = path.with_extension("partial");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&partial)?;
    file.write_all(bytes)?;
    drop(file);
    std::fs::rename(&partial, path)
}

fn each_key(tree: &Tree, visit: &mut dyn FnMut(&str)) {
    match tree {
        Tree::Pane { saved, .. } => {
            if let Some(key) = saved {
                visit(key);
            }
        }
        Tree::Split { a, b, .. } => {
            each_key(a, visit);
            each_key(b, visit);
        }
    }
}

impl Session {
    /// The session kept beside the config file at `config`, if this Zero
    /// is the one that may use it.
    pub fn open(config: Option<PathBuf>) -> Option<Session> {
        let dir = config?.with_file_name(NAME);
        std::fs::create_dir_all(&dir).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).ok()?;
        }
        let lock = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("lock")).ok()?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // Safety: `lock` is an open file.
            if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                return None;
            }
        }
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let run = format!("{since:x}{:x}", std::process::id());
        Some(Session { dir, _lock: lock, run, layout: None, written: HashMap::new() })
    }

    /// Whether a session has ever been kept beside the config at `config`.
    pub fn exists(config: Option<PathBuf>) -> bool {
        config.is_some_and(|c| c.with_file_name(NAME).is_dir())
    }

    /// What this run calls the pane `id` of the window numbered `window`.
    pub fn key(&self, window: u64, id: usize) -> String {
        format!("{}-{window}.{id}", self.run)
    }

    fn file(&self, key: &str) -> PathBuf {
        self.dir.join(format!("{key}.screen"))
    }

    /// Read back what an earlier run left.
    pub fn load(&self) -> Option<Saved> {
        let path = self.dir.join("layout");
        let small = std::fs::metadata(&path).ok()?.len() <= 4 << 20;
        let text = small.then(|| std::fs::read_to_string(&path).ok())??;
        let windows = arrange::parse(&text).into_iter().find(|a| a.name == NAME)?.windows;
        let mut contents = HashMap::new();
        for window in &windows {
            for tab in &window.tabs {
                each_key(tab, &mut |key| {
                    if !valid_key(key) {
                        return;
                    }
                    let path = self.file(key);
                    let fits = std::fs::metadata(&path).is_ok_and(|m| m.len() <= MAX_BYTES as u64);
                    if let Some(bytes) = fits.then(|| std::fs::read(&path).ok()).flatten() {
                        contents.insert(key.to_string(), bytes);
                    }
                });
            }
        }
        Some(Saved { windows, contents })
    }

    /// Write the session: `windows` as they are now, and the contents of
    /// the panes that have changed (`None` for one that has not). Files of
    /// panes that are gone are removed. Returns how many files it wrote.
    pub fn save(&mut self, windows: Vec<Window>, panes: Vec<(String, Option<Vec<u8>>)>) -> std::io::Result<usize> {
        let mut wrote = 0;
        for (key, bytes) in &panes {
            let Some(bytes) = bytes else { continue };
            if !valid_key(key) || bytes.len() > MAX_BYTES {
                continue;
            }
            let sum = digest(bytes);
            if self.written.get(key) != Some(&sum) {
                write_private(&self.file(key), bytes)?;
                self.written.insert(key.clone(), sum);
                wrote += 1;
            }
        }
        let layout = arrange::serialize(&[Arrangement { name: NAME.into(), windows }]);
        if self.layout.as_ref() != Some(&layout) {
            write_private(&self.dir.join("layout"), layout.as_bytes())?;
            self.layout = Some(layout);
            wrote += 1;
        }
        // Only now that the layout no longer names them.
        let live: std::collections::HashSet<&str> = panes.iter().map(|(key, _)| key.as_str()).collect();
        self.sweep(|key| !live.contains(key));
        self.written.retain(|key, _| live.contains(key.as_str()));
        Ok(wrote)
    }

    /// Forget the session: nothing is restored next time.
    pub fn clear(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("layout"));
        self.sweep(|_| true);
        self.layout = None;
        self.written.clear();
    }

    /// Remove the pane files whose keys are `doomed`, and anything half
    /// written.
    fn sweep(&self, doomed: impl Fn(&str) -> bool) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let gone = match name.strip_suffix(".screen") {
                Some(key) => doomed(key),
                None => name.ends_with(".partial"),
            };
            if gone {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(key: &str, focus: bool) -> Tree {
        Tree::Pane { profile: "Default".into(), dir: Some("/tmp".into()), focus, saved: Some(key.into()) }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zero-session-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // (Another test narrows the process's umask for a moment; a folder
        // made just then would not be one we can use.)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir.join("config")
    }

    #[test]
    fn saves_and_loads() {
        let config = scratch("round");
        let mut session = Session::open(Some(config.clone())).unwrap();
        assert!(session.load().is_none());
        let (a, b) = (session.key(1, 0), session.key(1, 1));
        assert!(valid_key(&a) && a != b);
        let split = Tree::Split { side: true, ratio: 0.5, a: Box::new(pane(&a, true)), b: Box::new(pane(&b, false)) };
        let windows = vec![Window { position: (10, 20), size: (800, 600), fullscreen: false, tabs: vec![split], active: 0 }];
        let panes = vec![(a.clone(), Some(b"first\r\n".to_vec())), (b.clone(), Some(b"second\r\n".to_vec()))];
        assert_eq!(session.save(windows.clone(), panes).unwrap(), 3);
        // Nothing changed: nothing is written again.
        assert_eq!(session.save(windows.clone(), vec![(a.clone(), None), (b.clone(), Some(b"second\r\n".to_vec()))]).unwrap(), 0);

        let saved = session.load().unwrap();
        assert_eq!(saved.windows, windows);
        assert_eq!(saved.contents[&a], b"first\r\n");
        assert_eq!(saved.contents[&b], b"second\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let dir = config.with_file_name(NAME);
            let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(dir.clone()), 0o700);
            assert_eq!(mode(dir.join("layout")), 0o600);
            assert_eq!(mode(session.file(&a)), 0o600);
            // While one Zero has the session, another may not.
            assert!(Session::open(Some(config.clone())).is_none());
        }

        // A pane that closed takes its file with it.
        let windows = vec![Window { tabs: vec![pane(&a, true)], ..windows[0].clone() }];
        assert_eq!(session.save(windows, vec![(a.clone(), None)]).unwrap(), 1);
        assert!(session.file(&a).exists() && !session.file(&b).exists());
        let saved = session.load().unwrap();
        assert_eq!(saved.contents.len(), 1);

        session.clear();
        assert!(session.load().is_none() && !session.file(&a).exists());
        drop(session);
        // (A process another test is starting may hold a copy of the lock
        // until it execs, so give it a moment.)
        let reopened = (0..100).any(|_| {
            Session::open(Some(config.clone())).is_some() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(reopened);
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }

    #[test]
    fn reads_nothing_outside_its_folder() {
        let config = scratch("keys");
        let session = Session::open(Some(config.clone())).unwrap();
        std::fs::write(config.with_file_name("secret.screen"), b"no").unwrap();
        let layout = "[arrangement session]\nwindow 0 0 100 100\ntab\ncontent ../secret\npane focus - Default\n";
        std::fs::write(config.with_file_name(NAME).join("layout"), layout).unwrap();
        let saved = session.load().unwrap();
        assert_eq!(saved.windows.len(), 1);
        assert!(saved.contents.is_empty());
        assert!(!valid_key("") && !valid_key("a/b") && !valid_key("..") && !valid_key(".hidden") && valid_key("6a1f-2.10"));
        let _ = std::fs::remove_dir_all(config.parent().unwrap());
    }
}
