//! Shell integration: scripts that make the shell report its prompts,
//! commands, exit statuses and working directory (OSC 133 and OSC 7).
//!
//! The scripts are written to `~/.config/zero/shell/`. zsh loads its script
//! automatically (Zero points `ZDOTDIR` at a stub that restores it); bash and
//! fish users source theirs from their startup file.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const FILES: &[(&str, &str)] = &[
    ("zsh/.zshenv", include_str!("../shell/zsh/.zshenv")),
    ("zero.zsh", include_str!("../shell/zero.zsh")),
    ("zero.bash", include_str!("../shell/zero.bash")),
    ("zero.fish", include_str!("../shell/zero.fish")),
];

/// Where the scripts are, writing them out first if they are missing or
/// from another version.
pub fn dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("HOME")?).join(".config/zero/shell");
        for (name, contents) in FILES {
            let path = dir.join(name);
            if std::fs::read_to_string(&path).is_ok_and(|old| old == *contents) {
                continue;
            }
            std::fs::create_dir_all(path.parent()?).ok()?;
            std::fs::write(&path, contents).ok()?;
        }
        Some(dir)
    })
    .as_deref()
}

/// Environment for a session running `program` (a path or name) so that it
/// loads the integration.
pub fn env(program: &str) -> Vec<(String, String)> {
    let Some(dir) = dir() else { return Vec::new() };
    let mut env = vec![("ZERO_SHELL_INTEGRATION".to_string(), dir.to_string_lossy().into_owned())];
    if program.rsplit('/').next() == Some("zsh") {
        // zsh reads $ZDOTDIR/.zshenv first; ours puts ZDOTDIR back.
        if let Ok(original) = std::env::var("ZDOTDIR") {
            env.push(("ZERO_ORIG_ZDOTDIR".into(), original));
        }
        env.push(("ZDOTDIR".into(), dir.join("zsh").to_string_lossy().into_owned()));
    }
    env
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    use crate::pty::{Pty, PtyMsg};
    use crate::term::Terminal;

    /// Run commands in a real interactive shell and return what the
    /// terminal learned: (exit status, output line count) per command.
    fn session(argv: &[&str], env: Vec<(String, String)>, input: &str) -> (Terminal, Vec<(Option<i32>, i64)>) {
        let argv = argv.iter().map(|s| s.to_string()).collect();
        let pty = Pty::spawn(80, 24, Some(std::env::temp_dir()), Some(argv), "xterm-256color", &env, || {}).unwrap();
        pty.write(input);
        let mut term = Terminal::new(80, 24);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match pty.rx.recv_timeout(Duration::from_secs(10)) {
                Ok(PtyMsg::Data(data)) => term.feed(&data),
                _ => break,
            }
            assert!(Instant::now() < deadline, "the shell did not exit");
        }
        let commands = term
            .marks
            .iter()
            .filter_map(|m| Some((m.exit, m.end? - m.output?)))
            .collect();
        (term, commands)
    }

    const INPUT: &str = "true\nfalse\nprintf 'a\\nb\\n'\ncd /usr/bin\n: 'a;b' 100%\nexit\n";

    #[test]
    fn zsh_reports_commands() {
        if !std::path::Path::new("/bin/zsh").exists() {
            return;
        }
        // An empty ZDOTDIR for the shell to return to keeps the user's own
        // startup files out of the test.
        let home = std::env::temp_dir().join(format!("zero-zsh-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let mut env = super::env("/bin/zsh");
        env.retain(|(key, _)| key != "ZERO_ORIG_ZDOTDIR");
        env.push(("ZERO_ORIG_ZDOTDIR".into(), home.to_string_lossy().into_owned()));
        let (term, commands) = session(&["/bin/zsh", "-i"], env, INPUT);
        assert_eq!(commands, vec![(Some(0), 0), (Some(1), 0), (Some(0), 2), (Some(0), 0), (Some(0), 0)]);
        // Six prompts: the last command (exit) never finished.
        assert_eq!(term.marks.len(), 6);
        assert_eq!(term.cwd.as_deref(), Some("/usr/bin"));
        // What ran, for the command history; the shell is in /usr/bin
        // only after its last command.
        let ran: Vec<&str> = term.ran.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(ran, ["true", "false", "printf 'a\\nb\\n'", "cd /usr/bin", ": 'a;b' 100%"]);
        assert_ne!(term.ran[3].dir.as_deref(), Some("/usr/bin"));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn bash_reports_commands() {
        if !std::path::Path::new("/bin/bash").exists() {
            return;
        }
        let rc = std::env::temp_dir().join(format!("zero-bashrc-{}", std::process::id()));
        let script = super::dir().unwrap().join("zero.bash");
        std::fs::write(&rc, format!("PS1='$ '\nsource '{}'\n", script.display())).unwrap();
        let argv = ["/bin/bash", "--noprofile", "--rcfile", rc.to_str().unwrap(), "-i"];
        let (term, commands) = session(&argv, Vec::new(), INPUT);
        assert_eq!(commands, vec![(Some(0), 0), (Some(1), 0), (Some(0), 2), (Some(0), 0), (Some(0), 0)]);
        assert_eq!(term.marks.len(), 6);
        assert_eq!(term.cwd.as_deref(), Some("/usr/bin"));
        // What ran, for the command history; the shell is in /usr/bin
        // only after its last command.
        let ran: Vec<&str> = term.ran.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(ran, ["true", "false", "printf 'a\\nb\\n'", "cd /usr/bin", ": 'a;b' 100%"]);
        assert_ne!(term.ran[3].dir.as_deref(), Some("/usr/bin"));
        std::fs::remove_file(&rc).unwrap();
    }
}
