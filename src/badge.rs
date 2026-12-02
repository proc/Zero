//! Badges: a large, faint label in the top right corner of a pane, behind
//! its text — the profile's name, the host, whatever tells one pane from
//! another at a glance.
//!
//! The label is a format with iTerm2's `\(variable)` placeholders. A
//! profile has one; a program can replace it for its pane with
//! `OSC 1337 ; SetBadgeFormat=<base64>` and define its own variables with
//! `OSC 1337 ; SetUserVar=<name>=<base64>` (read as `\(user.<name>)`).

/// The longest label drawn, in characters.
pub const MAX_CHARS: usize = 120;
/// How much of a pane's width and height the label may take.
pub const MAX_WIDTH: f32 = 0.5;
pub const MAX_HEIGHT: f32 = 0.2;

/// Variable names, with what each stands for.
pub const VARIABLES: &[(&str, &str)] = &[
    ("session.name", "title"),
    ("session.path", "directory"),
    ("session.directory", "directory, with ~ for home"),
    ("session.dirName", "the directory's own name"),
    ("session.remoteHostname", "host, when not this Mac"),
    ("session.hostname", "host"),
    ("session.username", "user"),
    ("session.jobName", "running program"),
    ("session.columns", "columns"),
    ("session.rows", "rows"),
    ("session.profileName", "profile"),
    ("user.NAME", "a variable the shell set"),
];

/// Fill in a format's `\(name)` placeholders. Unknown names leave nothing,
/// as do placeholders that are never closed. The result is one line.
pub fn expand(format: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = format;
    while let Some(at) = rest.find("\\(") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        match after.find(')') {
            Some(end) => {
                out.push_str(&lookup(after[..end].trim()).unwrap_or_default());
                rest = &after[end + 1..];
            }
            None => rest = "",
        }
    }
    out.push_str(rest);
    let line: String = out.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    line.trim().chars().take(MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_placeholders() {
        let lookup = |name: &str| match name {
            "session.hostname" => Some("prod-db-1".to_string()),
            "user.gitBranch" => Some("main".to_string()),
            _ => None,
        };
        assert_eq!(expand("PROD", lookup), "PROD");
        assert_eq!(expand("\\(session.hostname)", lookup), "prod-db-1");
        assert_eq!(expand("\\( session.hostname ) · \\(user.gitBranch)!", lookup), "prod-db-1 · main!");
        // Unknown and unfinished placeholders leave nothing behind.
        assert_eq!(expand("a\\(nope)b", lookup), "ab");
        assert_eq!(expand("a \\(session.hostname", lookup), "a");
        assert_eq!(expand("  \\(nope)  ", lookup), "");
        // One line, of bounded length; parentheses alone are just text.
        assert_eq!(expand("a\nb\t(c)", lookup), "a b (c)");
        assert_eq!(expand(&"x".repeat(500), lookup).chars().count(), MAX_CHARS);
    }
}
