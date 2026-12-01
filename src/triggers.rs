//! Triggers: regular expressions watched for in a session's output, each
//! with something to do when it matches (highlight, bell, notification,
//! typed text, shell command).
//!
//! Lines are checked when the program finishes them; triggers marked
//! "instant" are also checked against the line still being written, so they
//! can answer prompts.

use std::collections::HashMap;

use regex::{Captures, Regex};

use crate::config::{Store, Trigger, TriggerAction};
use crate::term::{Color, Terminal};

pub struct Compiled {
    regex: Regex,
    trigger: Trigger,
}

/// Each profile's usable triggers, by profile id.
pub fn compile(store: &Store) -> HashMap<u32, Vec<Compiled>> {
    store
        .profiles
        .iter()
        .map(|profile| {
            let compiled = profile
                .triggers
                .iter()
                .filter(|t| !t.regex.is_empty())
                .filter_map(|t| Some(Compiled { regex: Regex::new(&t.regex).ok()?, trigger: t.clone() }))
                .collect();
            (profile.id, compiled)
        })
        .collect()
}

/// Something a trigger asks the application to do.
#[derive(Debug, PartialEq)]
pub enum Effect {
    Bell,
    Notify(String),
    /// Text to type into the session.
    Send(String),
    /// A shell command, and the match and its groups as `$0`, `$1`, ….
    Run { command: String, args: Vec<String> },
}

/// Per-session memory of which instant triggers have already fired on the
/// line being written, so they fire once per line.
#[derive(Default)]
pub struct Fired {
    recent: Vec<(i64, usize)>,
}

/// Check the session's new output against its profile's triggers.
/// Highlights are applied directly; everything else is returned.
pub fn run(term: &mut Terminal, triggers: &[Compiled], fired: &mut Fired) -> Vec<Effect> {
    let mut effects = Vec::new();
    let finished = term.take_finished();
    if triggers.is_empty() {
        return effects;
    }
    for id in finished {
        check(term, id, triggers, false, fired, &mut effects);
    }
    let cursor = term.cursor_line();
    if !term.alt && triggers.iter().any(|t| t.trigger.instant) {
        check(term, cursor, triggers, true, fired, &mut effects);
    }
    // Only the line still being written can fire again.
    let current = term.line_text_at(cursor).and_then(|(_, at)| at.first().map(|p| p.0));
    fired.recent.retain(|(line, _)| Some(*line) == current);
    effects
}

fn check(
    term: &mut Terminal,
    id: i64,
    triggers: &[Compiled],
    instant_only: bool,
    fired: &mut Fired,
    effects: &mut Vec<Effect>,
) {
    let Some((text, at)) = term.line_text_at(id) else { return };
    let Some(line) = at.first().map(|p| p.0) else { return };
    for (index, compiled) in triggers.iter().enumerate() {
        let trigger = &compiled.trigger;
        if instant_only && !trigger.instant {
            continue;
        }
        if trigger.action == TriggerAction::Highlight {
            // Repainting is harmless, so highlights are simply redone.
            let colour = |c: Option<[u8; 3]>| c.map(|c| Color::Rgb(c[0], c[1], c[2]));
            for m in compiled.regex.find_iter(&text).filter(|m| !m.is_empty()) {
                term.paint(at[m.start()], at[m.end() - 1], colour(trigger.fg), colour(trigger.bg));
            }
            continue;
        }
        if fired.recent.contains(&(line, index)) {
            continue;
        }
        let Some(caps) = compiled.regex.captures(&text) else { continue };
        fired.recent.push((line, index));
        effects.push(match trigger.action {
            TriggerAction::Bell => Effect::Bell,
            TriggerAction::Notify => Effect::Notify(expand(&trigger.text, &caps)),
            TriggerAction::SendText => Effect::Send(expand(&trigger.text, &caps)),
            // The match is handed over as arguments, never pasted into the
            // command, so output cannot smuggle shell syntax into it.
            _ => Effect::Run {
                command: trigger.text.clone(),
                args: (0..caps.len().min(10))
                    .map(|i| caps.get(i).map_or("", |m| m.as_str()).to_string())
                    .collect(),
            },
        });
    }
}

/// Fill in a trigger's text: `\0` is the match, `\1`–`\9` its groups, and
/// `\n \r \t \e \a \\` are the usual control characters.
pub fn expand(template: &str, caps: &Captures) -> String {
    let mut out = String::new();
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some(d @ '0'..='9') => {
                let group = caps.get(d as usize - '0' as usize);
                out.push_str(group.map_or("", |m| m.as_str()));
            }
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('e') => out.push('\x1b'),
            Some('a') => out.push('\x07'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn compiled(triggers: Vec<Trigger>) -> Vec<Compiled> {
        let store = Store { profiles: vec![Config { triggers, ..Config::default() }], default: 0 };
        compile(&store).remove(&0).unwrap()
    }

    fn trigger(regex: &str, action: TriggerAction, text: &str, instant: bool) -> Trigger {
        Trigger { regex: regex.into(), action, text: text.into(), instant, ..Trigger::default() }
    }

    #[test]
    fn fires_on_finished_lines() {
        let triggers = compiled(vec![
            trigger(r"error: (\w+)", TriggerAction::Notify, r"Failed: \1 (\0)", false),
            trigger("warn", TriggerAction::Highlight, "", false),
            trigger("(", TriggerAction::Bell, "", false), // invalid: skipped
            trigger(r"deploy (\S+) (\S+)", TriggerAction::Run, "notify-send \"$1\"", false),
            trigger("done$", TriggerAction::Bell, "", false),
        ]);
        assert_eq!(triggers.len(), 4);
        let mut term = Terminal::new(60, 5);
        let mut fired = Fired::default();

        term.feed(b"a warning, then error: disk and more warn\r\nerror: par");
        let effects = run(&mut term, &triggers, &mut fired);
        // The unfinished line has not fired yet.
        assert_eq!(effects, vec![Effect::Notify("Failed: disk (error: disk)".into())]);
        let cell = |term: &Terminal, x: usize| term.line(0).unwrap().cells[x];
        assert_eq!(cell(&term, 2).bg, Color::Rgb(255, 225, 60));
        assert_eq!(cell(&term, 2).fg, Color::Rgb(0, 0, 0));
        assert_eq!(cell(&term, 6).bg, Color::Default);
        assert_eq!(cell(&term, 37).bg, Color::Rgb(255, 225, 60));

        term.feed(b"tial\r\ndeploy api; rm -rf\r\nall done\r\n");
        let effects = run(&mut term, &triggers, &mut fired);
        assert_eq!(
            effects,
            vec![
                Effect::Notify("Failed: partial (error: partial)".into()),
                Effect::Run {
                    command: "notify-send \"$1\"".into(),
                    args: vec!["deploy api; rm".into(), "api;".into(), "rm".into()],
                },
                Effect::Bell,
            ]
        );
        assert!(run(&mut term, &triggers, &mut fired).is_empty());
    }

    #[test]
    fn instant_triggers_answer_prompts_once() {
        let triggers = compiled(vec![
            trigger(r"^Continue\? \[y/n\]", TriggerAction::SendText, r"y\n", true),
            trigger("Continue", TriggerAction::Bell, "", false),
        ]);
        let mut term = Terminal::new(40, 5);
        let mut fired = Fired::default();
        term.feed(b"Continue? [y/");
        assert!(run(&mut term, &triggers, &mut fired).is_empty());
        term.feed(b"n] ");
        assert_eq!(run(&mut term, &triggers, &mut fired), vec![Effect::Send("y\n".into())]);
        // More output on the same line, and finishing it, does not resend.
        term.feed(b"y");
        assert!(run(&mut term, &triggers, &mut fired).is_empty());
        term.feed(b"\r\n");
        assert_eq!(run(&mut term, &triggers, &mut fired), vec![Effect::Bell]);
        // The next prompt is a new line and fires again.
        term.feed(b"Continue? [y/n] ");
        assert_eq!(run(&mut term, &triggers, &mut fired), vec![Effect::Send("y\n".into())]);

        // Nothing fires inside full-screen programs.
        term.feed(b"\x1b[?1049h\x1b[HContinue? [y/n] \r\n");
        assert!(run(&mut term, &triggers, &mut fired).is_empty());
    }

    #[test]
    fn expands_templates() {
        let regex = Regex::new(r"(\w+)@(\w+)").unwrap();
        let caps = regex.captures("mail bob@example now").unwrap();
        assert_eq!(expand(r"\1 at \2: \0\t\\1\e[0m\q\9\", &caps), "bob at example: bob@example\t\\1\x1b[0m\\q\\");
    }
}
