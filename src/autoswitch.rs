//! Automatic profile switching: a pane takes on the profile whose rules best
//! match where its shell is (user, host, directory) and what runs in it, and
//! goes back to its own profile when none match.
//!
//! A profile's rules are a comma-separated list, each of the form
//! `user@host:/path &job`, where every part is optional and `*` and `?` are
//! wildcards: `prod-*`, `root@`, `~/work/*`, `deploy@*.example.com`, `&vim`.
//! A bare word is a host, a word ending in `@` a user, and anything starting
//! with `/` or `~` a directory.

/// What is known about where a pane is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    pub user: Option<String>,
    pub host: Option<String>,
    pub dir: Option<String>,
    pub job: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    pub user: Option<String>,
    pub host: Option<String>,
    pub path: Option<String>,
    pub job: Option<String>,
}

/// One rule, or `None` if it says nothing.
pub fn parse(text: &str, home: &str) -> Option<Rule> {
    let text = text.trim();
    let (place, job) = match text.find('&') {
        Some(at) => (text[..at].trim(), Some(text[at + 1..].trim())),
        None => (text, None),
    };
    let mut rule = Rule { job: job.filter(|j| !j.is_empty()).map(str::to_string), ..Rule::default() };
    let mut rest = place;
    if let Some(at) = rest.find('@') {
        rule.user = Some(rest[..at].to_string()).filter(|u| !u.is_empty());
        rest = &rest[at + 1..];
    }
    let path = if rest.starts_with('/') || rest.starts_with('~') {
        Some(rest)
    } else if let Some(colon) = rest.find(':') {
        let host = &rest[..colon];
        rule.host = Some(host.to_string()).filter(|h| !h.is_empty());
        Some(&rest[colon + 1..]).filter(|p| !p.is_empty())
    } else {
        rule.host = Some(rest.to_string()).filter(|h| !h.is_empty());
        None
    };
    rule.path = path.map(|p| match p.strip_prefix('~') {
        Some(after) if !home.is_empty() && (after.is_empty() || after.starts_with('/')) => format!("{home}{after}"),
        _ => p.to_string(),
    });
    (rule != Rule::default()).then_some(rule)
}

/// All the rules in a profile's setting.
pub fn parse_list(text: &str, home: &str) -> Vec<Rule> {
    text.split(',').filter_map(|rule| parse(rule, home)).collect()
}

/// How well `rule` matches, or `None` if it does not. A part that is spelled
/// out counts more than one with wildcards, and a host more than a user,
/// a user more than a directory, a directory more than a job.
pub fn score(rule: &Rule, facts: &Facts) -> Option<u32> {
    let mut total = 0;
    let parts = [
        (&rule.host, &facts.host, 16, true),
        (&rule.user, &facts.user, 8, false),
        (&rule.path, &facts.dir, 4, false),
        (&rule.job, &facts.job, 2, false),
    ];
    for (pattern, value, weight, fold) in parts {
        let Some(pattern) = pattern else { continue };
        let value = value.as_deref()?;
        let matched = if fold { glob(&pattern.to_lowercase(), &value.to_lowercase()) } else { glob(pattern, value) };
        if !matched {
            return None;
        }
        total += if pattern.contains(['*', '?']) { weight / 2 } else { weight };
    }
    Some(total)
}

/// The profile to use: the one with the best-matching rule; on a tie, the
/// first. `profiles` is each profile's id and rules.
pub fn choose(profiles: &[(u32, Vec<Rule>)], facts: &Facts) -> Option<u32> {
    let mut best: Option<(u32, u32)> = None;
    for (id, rules) in profiles {
        if let Some(s) = rules.iter().filter_map(|rule| score(rule, facts)).max() {
            if best.is_none_or(|(top, _)| s > top) {
                best = Some((s, *id));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// `*` is any run of characters, `?` any one.
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rules() {
        let rule = |user: Option<&str>, host: Option<&str>, path: Option<&str>, job: Option<&str>| Rule {
            user: user.map(Into::into),
            host: host.map(Into::into),
            path: path.map(Into::into),
            job: job.map(Into::into),
        };
        let p = |text| parse(text, "/Users/me");
        assert_eq!(p("prod-*"), Some(rule(None, Some("prod-*"), None, None)));
        assert_eq!(p("root@"), Some(rule(Some("root"), None, None, None)));
        assert_eq!(p("deploy@web1:/srv/*"), Some(rule(Some("deploy"), Some("web1"), Some("/srv/*"), None)));
        assert_eq!(p("~/work/*"), Some(rule(None, None, Some("/Users/me/work/*"), None)));
        assert_eq!(p("~"), Some(rule(None, None, Some("/Users/me"), None)));
        assert_eq!(p("~bob/x"), Some(rule(None, None, Some("~bob/x"), None)));
        assert_eq!(p("&vim"), Some(rule(None, None, None, Some("vim"))));
        assert_eq!(p(" me@ &ssh "), Some(rule(Some("me"), None, None, Some("ssh"))));
        assert_eq!(p(" "), None);
        assert_eq!(p("@"), None);
        assert_eq!(parse_list("prod-*, root@,, ", "").len(), 2);
    }

    #[test]
    fn picks_the_best_match() {
        assert!(glob("prod-*", "prod-db1"));
        assert!(glob("*.example.com", "a.b.example.com"));
        assert!(glob("web?", "web1"));
        assert!(!glob("web?", "web12"));
        assert!(glob("/srv/*", "/srv/app/logs"));
        assert!(!glob("/srv/*", "/srv"));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));

        let facts = |user: &str, host: &str, dir: &str, job: &str| Facts {
            user: Some(user.into()),
            host: Some(host.into()),
            dir: Some(dir.into()),
            job: Some(job.into()),
        };
        let profiles = vec![
            (1, parse_list("prod-*", "")),
            (2, parse_list("root@", "")),
            (3, parse_list("root@prod-db1", "")),
            (4, parse_list("/srv/*, &vim", "")),
        ];
        assert_eq!(choose(&profiles, &facts("me", "laptop", "/tmp", "zsh")), None);
        assert_eq!(choose(&profiles, &facts("me", "PROD-web", "/tmp", "zsh")), Some(1), "hosts ignore case");
        assert_eq!(choose(&profiles, &facts("root", "laptop", "/tmp", "zsh")), Some(2));
        assert_eq!(choose(&profiles, &facts("root", "prod-db1", "/tmp", "zsh")), Some(3), "the most specific wins");
        assert_eq!(choose(&profiles, &facts("me", "laptop", "/srv/app", "zsh")), Some(4));
        assert_eq!(choose(&profiles, &facts("me", "laptop", "/tmp", "vim")), Some(4));
        assert_eq!(choose(&profiles, &facts("me", "prod-a", "/srv/app", "zsh")), Some(1), "a host outweighs a directory");
        // Nothing known about the user: a rule that needs one doesn't match.
        assert_eq!(choose(&profiles, &Facts { host: Some("laptop".into()), ..Facts::default() }), None);
    }
}
