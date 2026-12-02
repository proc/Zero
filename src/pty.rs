//! Child process attached to a pseudo-terminal, with reader and writer threads.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use anyhow::Result;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

pub enum PtyMsg {
    Data(Vec<u8>),
    Exit,
}

pub struct Pty {
    pub rx: Receiver<PtyMsg>,
    tx: Sender<Vec<u8>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    pid: Option<u32>,
}

impl Pty {
    /// Spawn `cmd` (or the user's login shell) on a new PTY. `wake` is called
    /// from the reader thread whenever new messages are available on `rx`.
    pub fn spawn(
        cols: usize,
        rows: usize,
        cwd: Option<PathBuf>,
        cmd: Option<Vec<String>>,
        term: &str,
        env: &[(String, String)],
        wake: impl Fn() + Send + 'static,
    ) -> Result<Pty> {
        let pair = native_pty_system().openpty(size(cols, rows))?;

        let mut builder = match cmd {
            Some(argv) => {
                let mut b = CommandBuilder::new(&argv[0]);
                b.args(&argv[1..]);
                b
            }
            None => {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
                let mut b = CommandBuilder::new(shell);
                b.arg("-l");
                b
            }
        };
        builder.env("TERM", term);
        builder.env("COLORTERM", "truecolor");
        builder.env("TERM_PROGRAM", "zero");
        for (key, value) in env {
            builder.env(key, value);
        }
        // Apps launched from Finder inherit no locale; without one the shell
        // treats UTF-8 input and output as raw bytes.
        if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
            builder.env("LANG", "en_US.UTF-8");
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(dir) = cwd.filter(|d| d.is_dir()).or(home) {
            builder.cwd(dir);
        }

        let child = pair.slave.spawn_command(builder)?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;

        // Bounded so a flood of output applies back-pressure instead of
        // queueing unboundedly ahead of the UI thread.
        let (data_tx, rx) = mpsc::sync_channel::<PtyMsg>(16);
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if data_tx.send(PtyMsg::Data(buf[..n].to_vec())).is_err() {
                            return;
                        }
                        wake();
                    }
                }
            }
            let _ = data_tx.send(PtyMsg::Exit);
            wake();
        });

        // Writes go through a thread so a child that is not reading can never
        // block the UI.
        let (tx, write_rx) = mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            while let Ok(bytes) = write_rx.recv() {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        });

        let pid = child.process_id();
        Ok(Pty { rx, tx, master: pair.master, child, pid })
    }

    /// A handle for writing to the child from elsewhere.
    pub fn sender(&self) -> Sender<Vec<u8>> {
        self.tx.clone()
    }

    pub fn write(&self, bytes: impl Into<Vec<u8>>) {
        let _ = self.tx.send(bytes.into());
    }

    pub fn resize(&self, cols: usize, rows: usize) {
        let _ = self.master.resize(size(cols, rows));
    }
}

impl Pty {
    /// Whether the program is reading a password: input is not echoed,
    /// yet still read a line at a time (`sudo`, `ssh`, `read -s`). A
    /// shell's own prompt also does not echo, but reads key by key.
    /// `None` if it cannot be told.
    pub fn reading_password(&self) -> Option<bool> {
        #[cfg(unix)]
        {
            let fd = self.master.as_raw_fd()?;
            let mut state = std::mem::MaybeUninit::<libc::termios>::uninit();
            // Safety: `fd` is our open PTY and `state` is room for a termios.
            if unsafe { libc::tcgetattr(fd, state.as_mut_ptr()) } != 0 {
                return None;
            }
            let flags = unsafe { state.assume_init() }.c_lflag;
            Some(flags & libc::ECHO == 0 && flags & libc::ICANON != 0)
        }
        #[cfg(not(unix))]
        None
    }

    /// The child's current working directory, asked from the OS so it works
    /// without any shell integration.
    pub fn cwd(&self) -> Option<PathBuf> {
        process_cwd(self.pid?)
    }

    /// The name of the program in the foreground of the terminal: the
    /// shell, or whatever it is running.
    pub fn foreground(&self) -> Option<String> {
        #[cfg(unix)]
        let pid = self.master.process_group_leader().filter(|pid| *pid > 0).map(|pid| pid as u32);
        #[cfg(not(unix))]
        let pid = None;
        process_name(pid.or(self.pid)?)
    }

    /// The processes the shell has started, and theirs, by id and name:
    /// at most `most`, nearest first.
    pub fn jobs(&self, most: usize) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        let mut parents: Vec<u32> = self.pid.into_iter().collect();
        for _ in 0..6 {
            let mut next = Vec::new();
            for parent in parents {
                for child in child_pids(parent) {
                    if out.len() < most {
                        if let Some(name) = process_name(child) {
                            out.push((child, name));
                        }
                    }
                    next.push(child);
                }
            }
            if next.is_empty() || out.len() >= most {
                break;
            }
            parents = next;
        }
        out
    }
}

#[cfg(target_os = "macos")]
fn child_pids(parent: u32) -> Vec<u32> {
    use std::ffi::{c_int, c_void};
    extern "C" {
        fn proc_listchildpids(ppid: c_int, buffer: *mut c_void, size: c_int) -> c_int;
    }
    let mut buf = [0 as c_int; 256];
    let size = std::mem::size_of_val(&buf) as c_int;
    // Safety: the buffer is as big as we say. Depending on the macOS
    // version the answer counts pids or bytes; either way the unused
    // entries stay zero.
    let n = unsafe { proc_listchildpids(parent as c_int, buf.as_mut_ptr().cast(), size) };
    let n = (n.max(0) as usize).min(buf.len());
    buf[..n].iter().filter(|pid| **pid > 0).map(|pid| *pid as u32).collect()
}

#[cfg(not(target_os = "macos"))]
fn child_pids(_parent: u32) -> Vec<u32> {
    Vec::new()
}

#[cfg(target_os = "macos")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    use std::ffi::{c_int, c_void, CStr};
    extern "C" {
        fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, size: c_int) -> c_int;
    }
    // struct proc_vnodepathinfo: two vnode_info_path records (current and
    // root directory), each a 152-byte vnode_info followed by a 1024-byte path.
    const PROC_PIDVNODEPATHINFO: c_int = 9;
    const SIZE: usize = 2 * (152 + 1024);
    const PATH_OFFSET: usize = 152;
    let mut buf = [0u8; SIZE];
    let written = unsafe {
        proc_pidinfo(pid as c_int, PROC_PIDVNODEPATHINFO, 0, buf.as_mut_ptr().cast(), SIZE as c_int)
    };
    if written as usize != SIZE {
        return None;
    }
    let path = CStr::from_bytes_until_nul(&buf[PATH_OFFSET..PATH_OFFSET + 1024]).ok()?;
    let path = PathBuf::from(path.to_str().ok()?);
    path.is_dir().then_some(path)
}

#[cfg(target_os = "macos")]
fn process_name(pid: u32) -> Option<String> {
    use std::ffi::{c_int, c_void, CStr};
    extern "C" {
        fn proc_name(pid: c_int, buffer: *mut c_void, size: u32) -> c_int;
    }
    let mut buf = [0u8; 256];
    let written = unsafe { proc_name(pid as c_int, buf.as_mut_ptr().cast(), buf.len() as u32 - 1) };
    if written <= 0 {
        return None;
    }
    let name = CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
    // A login shell is named `-zsh`.
    let name = name.trim_start_matches('-');
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(target_os = "linux")]
fn process_name(pid: u32) -> Option<String> {
    let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let name = name.trim().trim_start_matches('-');
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_name(_pid: u32) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn process_cwd(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_cwd(_pid: u32) -> Option<PathBuf> {
    None
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

fn size(cols: usize, rows: usize) -> PtySize {
    PtySize { rows: rows as u16, cols: cols as u16, pixel_width: 0, pixel_height: 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn reports_child_working_directory() {
        let argv = vec!["/bin/sh".to_string(), "-c".to_string(), "cd /usr/bin && exec sleep 5".to_string()];
        let pty = Pty::spawn(80, 24, None, Some(argv), "xterm-256color", &[], || {}).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        loop {
            if pty.cwd().as_deref() == Some(std::path::Path::new("/usr/bin")) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "cwd was {:?}", pty.cwd());
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // The status bar's job: what the terminal is running right now.
        assert_eq!(pty.foreground().as_deref(), Some("sleep"));
    }

    #[test]
    fn tells_when_a_password_is_being_read() {
        let script = "sleep 0.4; stty -echo; sleep 0.6; stty -icanon; exec sleep 5";
        let argv = vec!["/bin/sh".to_string(), "-c".to_string(), script.to_string()];
        let pty = Pty::spawn(80, 24, None, Some(argv), "xterm-256color", &[], || {}).unwrap();
        assert_eq!(pty.reading_password(), Some(false));
        let wait = |wanted: bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while pty.reading_password() != Some(wanted) {
                assert!(std::time::Instant::now() < deadline, "never became {wanted}");
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        wait(true);
        // Like a shell's line editor: no echo, but key by key.
        wait(false);
    }
}
