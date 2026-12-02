//! Tab and window titles: the profile's title format, and taking this
//! Mac's own name out of the titles shells set (`me@mac: ~/src` → `~/src`).

use std::sync::OnceLock;

use regex::Regex;

/// The names this Mac goes by: its full host name and the part before the
/// first dot, which is what prompts usually show (`%m`, `\h`).
pub fn local_names() -> &'static [String] {
    static NAMES: OnceLock<Vec<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let mut names = Vec::new();
        if let Some(full) = crate::statusbar::host_name() {
            if let Some((short, _)) = full.split_once('.') {
                names.push(short.to_string());
            }
            names.insert(0, full);
        }
        names
    })
}

/// Whether `host` (as a shell reported it) is this Mac.
pub fn is_local(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.');
    let host = host.strip_suffix(".local").unwrap_or(host);
    host.eq_ignore_ascii_case("localhost") || local_names().iter().any(|name| name.eq_ignore_ascii_case(host))
}

fn pattern(names: &[String]) -> Option<Regex> {
    if names.is_empty() {
        return None;
    }
    // Longest first, so `mac.example.com` goes before `mac`.
    let mut names: Vec<&String> = names.iter().collect();
    names.sort_by_key(|n| std::cmp::Reverse(n.len()));
    let alternatives: Vec<String> = names.iter().map(|n| regex::escape(n)).collect();
    // An optional `user@`, the name (maybe with `.local`), and what
    // separates it from the rest: `: `, ` - `, ` | ` or a space.
    let source = format!(
        r"(?i)(^|[^\w.@-])(?:[\w.-]+@)?(?:{})(?:\.local)?(?:\s*:\s*|\s+[-–—|]\s+|\s+|$)",
        alternatives.join("|")
    );
    Regex::new(&source).ok()
}

fn strip(title: &str, pattern: Option<&Regex>) -> String {
    let Some(pattern) = pattern else { return title.to_string() };
    let out = pattern.replace_all(title, "$1");
    out.trim_matches(|c: char| c.is_whitespace() || ":-–—|".contains(c)).to_string()
}

/// `title` without the host names `names` (and the `user@` before them).
#[cfg(test)]
pub fn without_host(title: &str, names: &[String]) -> String {
    strip(title, pattern(names).as_ref())
}

/// `title` without this Mac's name.
pub fn without_local_host(title: &str) -> String {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    strip(title, PATTERN.get_or_init(|| pattern(local_names())).as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<String> {
        vec!["Peters-MacBook-Pro".into(), "mac".into()]
    }

    #[test]
    fn takes_the_host_out() {
        let strip = |t: &str| without_host(t, &names());
        // The forms prompts and shell frameworks use.
        assert_eq!(strip("proc@Peters-MacBook-Pro: ~/src/zero"), "~/src/zero");
        assert_eq!(strip("proc@Peters-MacBook-Pro:~/src/zero"), "~/src/zero");
        assert_eq!(strip("proc@peters-macbook-pro.local:~"), "~");
        assert_eq!(strip("Peters-MacBook-Pro: vim notes.txt"), "vim notes.txt");
        assert_eq!(strip("vim — proc@mac"), "vim");
        assert_eq!(strip("mac ~/src"), "~/src");
        assert_eq!(strip("[mac] ~/src"), "[mac] ~/src", "only plain forms are taken apart");
        // Other machines, and words that merely contain the name, stay.
        assert_eq!(strip("proc@server: ~/src"), "proc@server: ~/src");
        assert_eq!(strip("machine learning"), "machine learning");
        assert_eq!(strip("emacs notes"), "emacs notes");
        assert_eq!(strip("ssh mac.example.com"), "ssh mac.example.com");
        // Nothing left: the caller falls back to the program's name.
        assert_eq!(strip("proc@mac"), "");
        assert_eq!(without_host("anything", &[]), "anything");
    }
}
