//! What a Cmd+click lands on: a URL or explicit hyperlink (found by the
//! terminal itself), or else the name of a file or folder that exists.

use std::path::{Path, PathBuf};

use crate::term::{Link, Pos, Terminal};

/// The link under a cell. `cwd` gives the session's working directory, which
/// relative paths are resolved against; it is only asked for when needed.
pub fn at(term: &Terminal, id: i64, col: usize, cwd: impl FnOnce() -> Option<PathBuf>) -> Option<Link> {
    if let Some(link) = term.link_at(id, col) {
        return Some(link);
    }
    let (word, cells, rest) = term.word_in_line(id, col)?;
    path_link(&word, &cells, &rest, cwd().as_deref())
}

/// Find an existing path in `word` (one cell position per byte in `cells`);
/// `rest` is the line after the word.
///
/// Wrapping punctuation is peeled off until something exists, so
/// `(src/main.rs:12:5),` and `"~/notes.txt"` both work, as do the `a/` and
/// `b/` prefixes of a diff. A line and column are kept from the forms
/// compilers and search tools print: `file:12`, `file:12:5`, `file:12:text`
/// (grep), `file(12,5)` (MSVC, TypeScript) and `"file", line 12` (Python).
fn path_link(word: &str, cells: &[Pos], rest: &str, cwd: Option<&Path>) -> Option<Link> {
    let opening = |c: char| "'\"([{<`".contains(c);
    let closing = |c: char| "'\")]}>`.,;:".contains(c);
    let start = word.len() - word.trim_start_matches(opening).len();
    let prefixes = ["", "a/", "b/"];
    prefixes.iter().find_map(|prefix| {
        let start = start + word[start..].starts_with(prefix).then_some(prefix.len())?;
        let mut name = &word[start..];
        // Numbers peeled off the end, last first.
        let mut numbers: Vec<u32> = Vec::new();
        loop {
            if let Some(target) = resolve(name, cwd) {
                let (mut line, mut column) = match numbers.as_slice() {
                    [] => (python_line(rest), 0),
                    [line] => (*line, 0),
                    [.., column, line] => (*line, *column),
                };
                if target.is_dir() {
                    (line, column) = (0, 0);
                }
                let link = Link {
                    target: target.to_string_lossy().into_owned(),
                    start: cells[start],
                    end: cells[start + name.len() - 1],
                    path: true,
                    line,
                    column,
                };
                return Some(link);
            }
            if let Some((stem, line, column)) = paren_suffix(name) {
                numbers = column.into_iter().chain([line]).collect();
                name = stem;
                continue;
            }
            // Peel one layer: closing punctuation, a `:line` suffix, or the
            // text after `file:line:` in grep's output.
            let digits = name.trim_end_matches(|c: char| c.is_ascii_digit());
            name = match name.chars().last()? {
                c if closing(c) => &name[..name.len() - c.len_utf8()],
                _ if digits.len() < name.len() && digits.ends_with(':') => {
                    numbers.push(name[digits.len()..].parse().ok()?);
                    &digits[..digits.len() - 1]
                }
                _ => {
                    let cut = name.rfind(':')?;
                    let before = &name[..cut];
                    let stem = before.trim_end_matches(|c: char| c.is_ascii_digit());
                    if stem.len() == before.len() || !stem.ends_with(':') {
                        return None;
                    }
                    numbers.clear();
                    before
                }
            };
        }
    })
}

/// `(12)` or `(12,5)` at the end of `name`: the name before it, the line and
/// the column.
fn paren_suffix(name: &str) -> Option<(&str, u32, Option<u32>)> {
    let inner = name.strip_suffix(')')?;
    let open = inner.rfind('(')?;
    let (stem, numbers) = (&inner[..open], &inner[open + 1..]);
    let number = |s: &str| {
        let s = s.trim();
        s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten()
    };
    let (line, column) = match numbers.split_once(',') {
        Some((line, column)) => (number(line)?, Some(number(column)?)),
        None => (number(numbers)?, None),
    };
    (!stem.is_empty()).then_some((stem, line, column))
}

/// The line in Python's `File "x.py", line 12, in f`: `rest` is what follows
/// the file name.
fn python_line(rest: &str) -> u32 {
    let digits = rest.trim_start().strip_prefix("line ").unwrap_or("");
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse().unwrap_or(0)
}

/// The absolute path `name` refers to, if it exists.
fn resolve(name: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    // Bare dots and slashes exist everywhere and mean nothing as a link.
    if name.chars().all(|c| c == '.' || c == '/') {
        return None;
    }
    let path = if let Some(rest) = name.strip_prefix("~/") {
        PathBuf::from(std::env::var_os("HOME")?).join(rest)
    } else if name.starts_with('/') {
        PathBuf::from(name)
    } else {
        cwd?.join(name)
    };
    path.exists().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_existing_paths() {
        let dir = std::env::temp_dir().join(format!("zero-links-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/main.rs"), "").unwrap();
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let cells: Vec<Pos> = (0..512).map(|x| (7, x)).collect();
        let find = |word: &str| path_link(word, &cells[..word.len()], "", Some(&dir));
        let expect = |word: &str, file: &str, from: usize, to: usize| {
            let link = find(word).unwrap_or_else(|| panic!("{word}"));
            assert_eq!(link.target, dir.join(file).to_string_lossy());
            assert_eq!((link.start, link.end, link.path), ((7, from), (7, to), true), "{word}");
        };
        expect("notes.txt", "notes.txt", 0, 8);
        expect("src/main.rs:12:5:", "src/main.rs", 0, 10);
        // Where in the file.
        let spot = |word: &str, rest: &str| {
            let link = path_link(word, &cells[..word.len()], rest, Some(&dir)).unwrap_or_else(|| panic!("{word}"));
            (link.line, link.column)
        };
        assert_eq!(spot("notes.txt", ""), (0, 0));
        assert_eq!(spot("src/main.rs:12", ""), (12, 0));
        assert_eq!(spot("src/main.rs:12:5:", ""), (12, 5));
        assert_eq!(spot("(src/main.rs:40),", ""), (40, 0));
        assert_eq!(spot("src/main.rs:7:fn", ""), (7, 0));
        assert_eq!(spot("src/main.rs:7:3:warning:", ""), (7, 3));
        assert_eq!(spot("src/main.rs(30,2):", ""), (30, 2));
        assert_eq!(spot("src/main.rs(30)", ""), (30, 0));
        assert_eq!(spot("\"src/main.rs\",", " line 88, in main"), (88, 0));
        assert_eq!(spot("\"src/main.rs\",", " in main"), (0, 0));
        assert_eq!(spot("src:3", ""), (0, 0), "folders have no lines");
        assert_eq!(find("src/main.rs(30,2):").unwrap().end, (7, 10));
        expect("(src/main.rs),", "src/main.rs", 1, 11);
        expect("\"notes.txt\".", "notes.txt", 1, 9);
        expect("b/src/main.rs", "src/main.rs", 2, 12);
        expect("src", "src", 0, 2);
        expect("src/", "src/", 0, 3);
        let absolute = dir.join("notes.txt");
        assert_eq!(find(absolute.to_str().unwrap()).unwrap().target, absolute.to_string_lossy());
        for missing in ["missing.txt", "notes", ".", "..", "/", "12", ":", "src/main.rs:x", "src/main.rs:x:fn", "src/main.rs(x)", "notes.txt()"] {
            assert_eq!(find(missing), None, "{missing}");
        }
        // Without a working directory only absolute paths resolve.
        assert_eq!(path_link("notes.txt", &cells[..9], "", None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
