//! Coprocesses: a program the user starts on a session (Cmd+Alt+R). It
//! reads everything the session prints on its standard input, and what it
//! writes is typed into the session, as if from the keyboard. One per
//! session; it ends when it exits, when the user stops it or the session
//! closes.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};

pub enum Msg {
    /// What the coprocess wrote, to type into the session.
    Data(Vec<u8>),
    /// It has exited, with this status if it had one.
    Exit(Option<i32>),
}

pub struct Coprocess {
    pub command: String,
    pid: u32,
    input: Option<SyncSender<Vec<u8>>>,
    pub output: Receiver<Msg>,
    /// Output it was too slow to take, in bytes.
    pub dropped: usize,
}

/// The PATH it runs with: Zero's own, after the usual places programs are
/// installed, since an app opened from the Finder gets only the system's.
pub fn path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut parts: Vec<String> = vec!["/opt/homebrew/bin".into(), "/usr/local/bin".into(), format!("{home}/.local/bin"), format!("{home}/bin")];
    let own = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin:/usr/sbin:/sbin".into());
    parts.extend(own.split(':').map(str::to_string));
    let mut seen = Vec::new();
    parts.retain(|p| !p.is_empty() && !seen.contains(p) && {
        seen.push(p.clone());
        true
    });
    parts.join(":")
}

impl Coprocess {
    /// Run `command` with `/bin/sh` in `dir`. `wake` is called from its
    /// reader thread whenever there is something on `output`.
    pub fn start(command: &str, dir: Option<PathBuf>, env: &[(String, String)], wake: impl Fn() + Send + 'static) -> std::io::Result<Coprocess> {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(command).env("PATH", path()).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        for (key, value) in env {
            cmd.env(key, value);
        }
        if let Some(dir) = dir.filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped");
        let mut stdout = child.stdout.take().expect("piped");

        // The session's output goes to it on a thread of its own, so a
        // coprocess that does not read never holds up the terminal.
        let (input, queued) = mpsc::sync_channel::<Vec<u8>>(256);
        std::thread::spawn(move || {
            while let Ok(bytes) = queued.recv() {
                if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        let (tx, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match stdout.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(Msg::Data(buf[..n].to_vec())).is_err() {
                            break;
                        }
                        wake();
                    }
                }
            }
            let status = child.wait().ok().and_then(|s| s.code());
            let _ = tx.send(Msg::Exit(status));
            wake();
        });
        Ok(Coprocess { command: command.to_string(), pid, input: Some(input), output, dropped: 0 })
    }

    /// Pass on what the session printed.
    pub fn feed(&mut self, bytes: &[u8]) {
        let Some(input) = &self.input else { return };
        match input.try_send(bytes.to_vec()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => self.dropped += bytes.len(),
            Err(TrySendError::Disconnected(_)) => self.input = None,
        }
    }

    /// End it.
    pub fn stop(&mut self) {
        // Closing its input is the polite way; the signal makes sure.
        self.input = None;
        #[cfg(unix)]
        unsafe {
            libc::kill(self.pid as libc::pid_t, libc::SIGTERM);
        }
    }
}

impl Drop for Coprocess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn collect(c: &Coprocess, until: impl Fn(&[u8]) -> bool) -> (Vec<u8>, Option<Option<i32>>) {
        let mut got = Vec::new();
        let mut exit = None;
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end && exit.is_none() && !until(&got) {
            match c.output.recv_timeout(Duration::from_millis(50)) {
                Ok(Msg::Data(bytes)) => got.extend(bytes),
                Ok(Msg::Exit(status)) => exit = Some(status),
                Err(_) => {}
            }
        }
        (got, exit)
    }

    #[test]
    fn reads_output_and_answers() {
        // Answers "yes" whenever the session asks to continue.
        let script = r#"while IFS= read -r line; do case "$line" in *Continue*) printf 'yes\n';; esac; done"#;
        let mut c = Coprocess::start(script, None, &[], || {}).unwrap();
        c.feed(b"Building...\r\n");
        c.feed(b"Continue? [y/n]\n");
        let (got, _) = collect(&c, |got| got.ends_with(b"\n"));
        assert_eq!(got, b"yes\n");
        c.stop();
        let (_, exit) = collect(&c, |_| false);
        assert!(exit.is_some(), "stopping ends it");
    }

    #[test]
    fn reports_its_exit() {
        let dir = std::env::temp_dir();
        let c = Coprocess::start("pwd; exit 3", Some(dir.clone()), &[("ZERO_PANE".into(), "1.2".into())], || {}).unwrap();
        let (got, exit) = collect(&c, |_| false);
        let printed = String::from_utf8(got).unwrap();
        assert_eq!(std::fs::canonicalize(printed.trim()).unwrap(), std::fs::canonicalize(dir).unwrap());
        assert_eq!(exit, Some(Some(3)));
        let env = Coprocess::start("printf %s \"$ZERO_PANE\"", None, &[("ZERO_PANE".into(), "1.2".into())], || {}).unwrap();
        assert_eq!(collect(&env, |_| false).0, b"1.2");
    }
}
