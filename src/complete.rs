//! Autocomplete (Cmd+;): finish what is being typed from what is already
//! in the terminal.
//!
//! Suggestions come from two places: commands in the command history that
//! start with the line typed so far, and words on the screen and in the
//! scrollback that start with the word before the cursor, nearest first.
//! Choosing one types the rest of it.

use crate::term::Terminal;

/// Rows above the cursor searched for words, and how many suggestions of
/// each kind are offered.
const REACH: i64 = 2000;
const MAX_WORDS: usize = 40;
const MAX_COMMANDS: usize = 10;

#[derive(Clone, PartialEq, Debug)]
pub struct Candidate {
    /// The whole word or command, to show.
    pub text: String,
    /// What is left to type.
    pub insert: String,
    /// It is a command from the history, not a word from the screen.
    pub command: bool,
}

/// What a word is trimmed of: brackets and quotes around it, and the
/// punctuation that follows it in prose.
fn bare(token: &str) -> &str {
    let token = token.trim_start_matches(|c| "\"'`([{<".contains(c));
    token.trim_end_matches(|c| "\"'`)]}>.,;:!?".contains(c))
}

fn small(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

/// The word being typed: all of it back to the last blank, and the last
/// piece of that (after a `/`, `=`, `.` and so on).
pub fn prefixes(before: &str) -> (&str, &str) {
    let word = before.rsplit(char::is_whitespace).next().unwrap_or("");
    let tail = word.rfind(|c| !small(c)).map_or(word, |at| &word[at + word[at..].chars().next().map_or(1, char::len_utf8)..]);
    (word, tail)
}

/// Suggestions for the terminal as it stands. `history` is the command
/// history, newest first. Also returns the word being completed.
pub fn candidates(term: &Terminal, history: &[String]) -> (String, Vec<Candidate>) {
    let before = term.before_cursor();
    let (word, tail) = prefixes(&before);
    let mut found: Vec<Candidate> = Vec::new();
    let add = |found: &mut Vec<Candidate>, text: &str, insert: &str, command: bool| {
        if !insert.is_empty() && !insert.chars().any(char::is_control) && !found.iter().any(|c| c.insert == insert) {
            found.push(Candidate { text: text.to_string(), insert: insert.to_string(), command });
        }
    };

    // Commands that start the way this line does. (One of several lines
    // would run as it was typed, so those are left out.)
    if let Some(typed) = term.typed() {
        let typed = typed.trim_start();
        for command in history.iter().filter(|c| c.starts_with(typed) && !c.contains('\n')) {
            if found.len() >= MAX_COMMANDS {
                break;
            }
            add(&mut found, command, &command[typed.len()..], true);
        }
    }

    // Words that start the way this one does: up the screen and back
    // through the history, the nearest first.
    if !word.is_empty() {
        let commands = found.len();
        let cursor = term.cursor_line();
        let first = (term.total_pushed - term.scrollback.len() as i64).max(cursor - REACH);
        let mut id = cursor;
        'lines: while id >= first {
            // A line that wraps is read whole, from its first row.
            let continues = |id: i64| id > first && term.line(id - 1).is_some_and(|row| row.wrapped);
            while continues(id) {
                id -= 1;
            }
            let text = if id <= cursor && cursor < id + 64 && term.line_text_at(id).is_some_and(|_| (id..=cursor).all(|row| row == cursor || term.line(row).is_some_and(|r| r.wrapped))) {
                // The line being typed: only what is before the word.
                before[..before.len() - word.len()].to_string()
            } else {
                term.line_text_at(id).map(|line| line.0).unwrap_or_default()
            };
            for token in text.split_whitespace().rev() {
                let token = bare(token);
                if token.len() > word.len() && token.starts_with(word) {
                    add(&mut found, token, &token[word.len()..], false);
                }
                if !tail.is_empty() {
                    for piece in token.split(|c| !small(c)).rev() {
                        if piece.len() > tail.len() && piece.starts_with(tail) {
                            add(&mut found, piece, &piece[tail.len()..], false);
                        }
                    }
                }
                if found.len() - commands >= MAX_WORDS {
                    break 'lines;
                }
            }
            id -= 1;
        }
    }
    (word.to_string(), found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggest(screen: &str, history: &[&str]) -> (String, Vec<(String, String, bool)>) {
        let mut term = Terminal::new(40, 8);
        term.feed(screen.as_bytes());
        let history: Vec<String> = history.iter().map(|c| c.to_string()).collect();
        let (word, found) = candidates(&term, &history);
        (word, found.into_iter().map(|c| (c.text, c.insert, c.command)).collect())
    }

    #[test]
    fn completes_words_from_the_screen() {
        // Nearest first; whole words and their pieces; each remainder once.
        let screen = "src/main.rs: error in \"src/render.rs\".\r\nmodified: src/settings.rs (staged)\r\nrendering done\r\n$ vim sr";
        let (word, found) = suggest(screen, &[]);
        assert_eq!(word, "sr");
        let shown: Vec<(&str, &str)> = found.iter().map(|c| (c.0.as_str(), c.1.as_str())).collect();
        assert_eq!(shown, [("src/settings.rs", "c/settings.rs"), ("src", "c"), ("src/render.rs", "c/render.rs"), ("src/main.rs", "c/main.rs")]);

        // After a slash: the piece is completed too, and the word typed
        // is not offered back.
        let (word, found) = suggest("src/render.rs src/replay.rs src/re\r\n$ cat src/re", &[]);
        assert_eq!(word, "src/re");
        let shown: Vec<(&str, &str)> = found.iter().map(|c| (c.0.as_str(), c.1.as_str())).collect();
        assert_eq!(shown, [("src/replay.rs", "play.rs"), ("replay", "play"), ("src/render.rs", "nder.rs"), ("render", "nder")]);

        // Nothing typed, nothing from the screen; nothing matching, nothing.
        assert!(suggest("alpha beta\r\n$ ", &[]).1.is_empty());
        assert!(suggest("alpha beta\r\n$ zz", &[]).1.is_empty());
        assert_eq!(prefixes("git commit --message=fix"), ("--message=fix", "fix"));
        assert_eq!(prefixes("ls "), ("", ""));
        assert_eq!(prefixes("caf\u{e9}/na\u{ef}"), ("caf\u{e9}/na\u{ef}", "na\u{ef}"));
    }

    #[test]
    fn completes_commands_from_the_history() {
        let history = ["git commit -m wip", "git checkout main", "for x in a\ndo echo $x\ndone", "make test", "git commit -m wip"];
        // At a prompt the shell marked: commands that start like the line,
        // newest first, before words from the screen.
        let screen = "checking things\r\n\x1b]133;A\x07$ \x1b]133;B\x07git c";
        let (word, found) = suggest(screen, &history);
        assert_eq!(word, "c");
        assert_eq!(found, [
            ("git commit -m wip".to_string(), "ommit -m wip".to_string(), true),
            ("git checkout main".to_string(), "heckout main".to_string(), true),
            ("checking".to_string(), "hecking".to_string(), false),
        ]);
        // An empty line: the latest commands, but never one of several lines.
        let (_, found) = suggest("\x1b]133;A\x07$ \x1b]133;B\x07", &history);
        let shown: Vec<&str> = found.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(shown, ["git commit -m wip", "git checkout main", "make test"]);
        // While a command runs, or with no marks, the line is not a
        // command line: words only.
        let (_, found) = suggest("\x1b]133;A\x07$ \x1b]133;B\x07git log\r\n\x1b]133;C\x07commit abc\r\nma", &history);
        assert!(found.iter().all(|c| !c.2), "{found:?}");
        assert!(suggest("$ ma", &history).1.is_empty());
    }
}
