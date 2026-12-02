//! The app's side of AI chat: the conversation with the provider, and the
//! tools run in the session the chat is about, each as its permission and
//! the user allow. See `chat.rs` for the window and the tools themselves.

use std::path::PathBuf;

use serde_json::Value;
use winit::event_loop::ActiveEventLoop;

use crate::ai::{self, Permission};
use crate::chat::{self, Action, ChatUi, Entry, Out, Status};
use crate::settings::EguiWindow;
use crate::{platform, scripting, screen_text, App, Io, UserEvent};

/// Most rounds of tool use for one message, before the chat stops to ask.
const MAX_ROUNDS: usize = 25;

#[derive(Debug)]
pub enum ChatEvent {
    Reply(u64, Result<ai::Reply, String>),
    /// The safety check's answer about a call.
    Safety(u64, String, Result<String, String>),
    /// A tool that ran in the background finished: its call, output, and
    /// whether it failed.
    Done(u64, String, String, bool),
}

struct Pending {
    call: ai::Call,
    action: Result<Action, String>,
    result: Option<(String, bool)>,
}

pub struct ChatSession {
    pub window: EguiWindow<ChatUi>,
    /// The session it is about: its window's serial and pane id.
    link: (u64, usize),
    kind: ai::Kind,
    system: String,
    /// The conversation, in the provider's own form.
    native: Vec<Value>,
    /// Answers to requests made before this one are ignored.
    serial: u64,
    pending: Vec<Pending>,
    rounds: usize,
}

impl App {
    /// Open the chat about the focused session of window `from`, or bring
    /// it forward.
    pub fn open_chat(&mut self, event_loop: &ActiveEventLoop, from: usize) {
        if let Some(chat) = &self.chat {
            chat.window.window.focus_window();
            return;
        }
        let Some(state) = self.windows.get(from) else { return };
        let Some(pane) = state.tabs.get(state.active).and_then(|tab| tab.panes.iter().find(|p| p.id == tab.focus)) else { return };
        let settings = self.store.default_profile().ai();
        let about = pane.title().to_string();
        let link = (state.serial, pane.id);
        let context = state.ai_context(pane.id, settings.share);
        let provider = match settings.provider {
            ai::Provider::Off => "no provider".to_string(),
            p => format!("{} \u{b7} {}", p.short(), settings.model()),
        };
        let mut form = ChatUi::new(about.clone(), provider, settings.permissions);
        if let Some(why) = settings.unavailable() {
            form.push(Entry::Note(why.to_string()));
        }
        let (device, queue) = (state.gpu.device.clone(), state.gpu.queue.clone());
        match EguiWindow::new(event_loop, &state.instance, &state.adapter, device, queue, &format!("AI Chat \u{2014} {about}"), (620.0, 640.0), form) {
            Ok(window) => {
                self.chat = Some(ChatSession {
                    window,
                    link,
                    kind: ai::kind(&settings),
                    system: ai::chat_system(&settings, &context),
                    native: Vec::new(),
                    serial: 0,
                    pending: Vec::new(),
                    rounds: 0,
                })
            }
            Err(e) => eprintln!("zero: could not open the chat: {e:#}"),
        }
    }

    /// Act on what the chat window asked for.
    pub fn sync_chat(&mut self) {
        let Some(chat) = &mut self.chat else { return };
        let outbox = std::mem::take(&mut chat.window.ui.outbox);
        for out in outbox {
            match out {
                Out::Send(text) => self.chat_send(text),
                Out::Decide { id, allow, always } => self.chat_decide(&id, allow, always),
                Out::Stop => self.chat_stop("Stopped."),
                Out::NewChat => {
                    let settings = self.store.default_profile().ai();
                    if let Some(chat) = &mut self.chat {
                        chat.serial += 1;
                        chat.native.clear();
                        chat.pending.clear();
                        chat.rounds = 0;
                        chat.kind = ai::kind(&settings);
                        let ui = &mut chat.window.ui;
                        ui.entries.clear();
                        ui.busy = None;
                        ui.permissions = settings.permissions;
                    }
                }
            }
        }
        if let Some(chat) = &self.chat {
            chat.window.window.request_redraw();
        }
    }

    pub(crate) fn chat_send(&mut self, text: String) {
        let Some(chat) = &mut self.chat else { return };
        if chat.window.ui.busy.is_some() || !chat.pending.is_empty() {
            return;
        }
        chat.window.ui.push(Entry::User(text.clone()));
        chat.native.push(ai::user_turn(chat.kind, &text));
        chat.rounds = 0;
        self.chat_request();
    }

    /// Ask for the next turn of the conversation.
    fn chat_request(&mut self) {
        let settings = self.store.default_profile().ai();
        let Some(chat) = &mut self.chat else { return };
        let tools: Vec<ai::Tool> = chat::tools().into_iter().map(|(tool, _)| tool).collect();
        let request = ai::build(&settings, ai::keys::get(settings.provider).as_deref(), &chat.system, &chat.native, &tools, false);
        let request = match request {
            Ok(request) => request,
            Err(e) => {
                chat.window.ui.push(Entry::Error(e));
                chat.window.ui.busy = None;
                // What was asked stays unanswered; take it back so the next
                // message starts cleanly.
                if chat.native.last().is_some_and(|m| m["role"] == "user") && chat.pending.is_empty() {
                    chat.native.pop();
                }
                return;
            }
        };
        chat.serial += 1;
        chat.window.ui.busy = Some(format!("Asking {}\u{2026}", settings.provider.short()));
        let (serial, proxy) = (chat.serial, self.proxy.clone());
        std::thread::spawn(move || {
            let reply = ai::send_reply(&request);
            let _ = proxy.send_event(UserEvent::Chat(ChatEvent::Reply(serial, reply)));
        });
    }

    pub fn chat_event(&mut self, event: ChatEvent) {
        let Some(chat) = &mut self.chat else { return };
        match event {
            ChatEvent::Reply(serial, reply) if serial == chat.serial => self.chat_reply(reply),
            ChatEvent::Safety(serial, id, verdict) if serial == chat.serial => self.chat_safety(&id, verdict),
            ChatEvent::Done(serial, id, output, failed) if serial == chat.serial => self.chat_done(&id, output, failed),
            _ => {}
        }
        if let Some(chat) = &self.chat {
            chat.window.window.request_redraw();
        }
    }

    fn chat_reply(&mut self, reply: Result<ai::Reply, String>) {
        let settings = self.store.default_profile().ai();
        let Some(chat) = &mut self.chat else { return };
        chat.window.ui.busy = None;
        let reply = match reply {
            Ok(reply) => reply,
            Err(e) => {
                chat.window.ui.push(Entry::Error(e));
                if chat.native.last().is_some_and(|m| m["role"] == "user") && chat.pending.is_empty() && chat.rounds == 0 {
                    chat.native.pop();
                }
                return;
            }
        };
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("chat: reply {:?} calls {:?}", reply.text, reply.calls);
        }
        // The answer goes back unchanged, thinking and all.
        chat.native.push(reply.turn.clone());
        if !reply.text.trim().is_empty() {
            chat.window.ui.push(Entry::Assistant(reply.text.trim().to_string()));
        }
        if reply.calls.is_empty() {
            return;
        }
        chat.rounds += 1;
        let refuse = if reply.truncated {
            Some("The answer was cut off, so these tools were not run.")
        } else if chat.rounds > MAX_ROUNDS {
            Some("Stopped: that was many steps. Ask again to go on.")
        } else {
            None
        };
        chat.pending = reply
            .calls
            .into_iter()
            .map(|call| {
                let action = chat::parse_call(&call.name, &call.input);
                Pending { call, action, result: None }
            })
            .collect();
        // Decide each call; checks and runs start once that is done.
        let mut checks = Vec::new();
        let mut runs = Vec::new();
        for i in 0..chat.pending.len() {
            let id = chat.pending[i].call.id.clone();
            let action = match (&chat.pending[i].action, refuse) {
                (_, Some(why)) => {
                    chat.pending[i].result = Some((why.to_string(), true));
                    continue;
                }
                (Err(e), None) => {
                    chat.window.ui.push(Entry::Error(format!("The AI's call to {} was not valid: {e}", chat.pending[i].call.name)));
                    chat.pending[i].result = Some((e.clone(), true));
                    continue;
                }
                (Ok(action), None) => action.clone(),
            };
            let capability = action.capability();
            let (title, detail) = action.describe();
            let permission = chat.window.ui.permissions[capability.index()];
            if permission == Permission::Never {
                let why = format!("The user does not allow this ({} is set to Never Allow).", capability.label());
                chat.window.ui.push(Entry::Tool { id: id.clone(), title, detail, status: Status::Denied, output: why.clone() });
                chat.pending[i].result = Some((why, true));
                continue;
            }
            chat.window.ui.push(Entry::Tool { id: id.clone(), title, detail, status: Status::Asking(None), output: String::new() });
            match (action.command_line(), settings.check_safety) {
                (Some(command), true) => {
                    if let Some((status, _)) = chat.window.ui.tool(&id) {
                        *status = Status::Checking;
                    }
                    checks.push((id, command.to_string()));
                }
                _ if permission == Permission::Allow => runs.push(id),
                _ => {}
            }
        }
        let (serial, link) = (chat.serial, chat.link);
        if !checks.is_empty() {
            // Is it safe? Asked before anything else happens to it.
            let context = self.windows.iter().find(|s| s.serial == link.0).map(|s| s.ai_context(link.1, settings.share)).unwrap_or_default();
            let key = ai::keys::get(settings.provider);
            for (id, command) in checks {
                let request = ai::single(&settings, key.as_deref(), "You judge whether shell commands are safe to run.", &ai::safety_message(&command, &context));
                let proxy = self.proxy.clone();
                std::thread::spawn(move || {
                    let verdict = request.and_then(|r| ai::send_text(&r));
                    let _ = proxy.send_event(UserEvent::Chat(ChatEvent::Safety(serial, id, verdict)));
                });
            }
        }
        for id in runs {
            self.chat_run(&id);
        }
        self.chat_round_done();
    }

    fn chat_safety(&mut self, id: &str, verdict: Result<String, String>) {
        let Some(chat) = &mut self.chat else { return };
        let (safe, reason) = match verdict {
            Ok(text) => ai::safety_verdict(&text),
            Err(e) => (false, format!("the check itself failed ({e})")),
        };
        let Some(pending) = chat.pending.iter().find(|p| p.call.id == id && p.result.is_none()) else { return };
        let capability = pending.action.as_ref().map(|a| a.capability()).ok();
        let allowed = capability.is_some_and(|c| chat.window.ui.permissions[c.index()] == Permission::Allow);
        if safe && allowed {
            self.chat_run(id);
            return;
        }
        if let Some((status, _)) = chat.window.ui.tool(id) {
            *status = Status::Asking((!safe).then_some(reason));
        }
    }

    pub(crate) fn chat_decide(&mut self, id: &str, allow: bool, always: bool) {
        let Some(chat) = &mut self.chat else { return };
        let Some(pending) = chat.pending.iter_mut().find(|p| p.call.id == id && p.result.is_none()) else { return };
        if !allow {
            pending.result = Some(("The user declined this.".into(), true));
            if let Some((status, _)) = chat.window.ui.tool(id) {
                *status = Status::Denied;
            }
            self.chat_round_done();
            return;
        }
        if always {
            if let Ok(action) = &pending.action {
                chat.window.ui.permissions[action.capability().index()] = Permission::Allow;
            }
        }
        self.chat_run(id);
        self.chat_round_done();
    }

    /// Run an allowed call, here or in the background.
    fn chat_run(&mut self, id: &str) {
        let Some(chat) = &mut self.chat else { return };
        let Some(pending) = chat.pending.iter().find(|p| p.call.id == id) else { return };
        let Ok(action) = pending.action.clone() else { return };
        let (serial, link) = (chat.serial, chat.link);
        if let Some((status, _)) = chat.window.ui.tool(id) {
            *status = Status::Running;
        }
        let state = self.windows.iter_mut().find(|s| s.serial == link.0);
        let Some(state) = state.filter(|s| s.tabs.iter().any(|t| t.panes.iter().any(|p| p.id == link.1))) else {
            self.chat_finish(id, "The session this chat is about has closed.".into(), true);
            return;
        };
        let dir = state.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == link.1).and_then(scripting::pane_cwd).map(PathBuf::from);
        let proxy = self.proxy.clone();
        let background = |work: Box<dyn FnOnce() -> (String, bool) + Send>, id: String| {
            std::thread::spawn(move || {
                let (output, failed) = work();
                let _ = proxy.send_event(UserEvent::Chat(ChatEvent::Done(serial, id, output, failed)));
            });
        };
        let (output, failed) = match action {
            Action::Run { command } => return background(Box::new(move || chat::run_command(&command, dir)), id.to_string()),
            Action::Man { page, section } => return background(Box::new(move || chat::manpage(&page, section.as_deref())), id.to_string()),
            Action::State => {
                let pane = state.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == link.1).unwrap();
                let mut out = Vec::new();
                out.push(format!("Directory: {}", dir.as_ref().map_or("unknown".into(), |d| d.display().to_string())));
                out.push(format!("Shell: {}", std::env::var("SHELL").unwrap_or_default()));
                if let Io::Pty(pty) = &pane.io {
                    out.push(format!("Running: {}", pty.foreground().unwrap_or_else(|| "unknown".into())));
                }
                if let Some(mark) = pane.term.marks.iter().rev().find(|m| m.end.is_some()) {
                    out.push(format!("Last command: {} (exit status {})", mark.command.clone().unwrap_or_default(), mark.exit.map_or("unknown".into(), |e| e.to_string())));
                }
                if let (Some(user), Some(host)) = (&pane.term.user, &pane.term.host) {
                    out.push(format!("User and host: {user}@{host}"));
                }
                out.push(format!("Size: {} columns, {} rows", pane.term.cols, pane.term.rows));
                out.push(format!("Full-screen program showing: {}", pane.term.alt));
                (out.join("\n"), false)
            }
            Action::View { lines } => {
                let pane = state.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == link.1).unwrap();
                (screen_text(&pane.term, lines as i64), false)
            }
            Action::Type { text, enter } => {
                let pane = state.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == link.1).unwrap();
                let mut bytes = text.into_bytes();
                if enter {
                    bytes.push(b'\r');
                }
                pane.write(bytes);
                state.window.request_redraw();
                ("Typed. Use view_contents to see what happened.".into(), false)
            }
            Action::Clipboard { text } => match state.clipboard.as_mut().map(|c| c.set_text(text)) {
                Some(Ok(())) => ("Copied.".into(), false),
                _ => ("The clipboard is not available.".into(), true),
            },
            Action::Write { path, contents, append } => chat::write_file(&path, &contents, append, dir.as_deref()),
            Action::Open { url } => {
                platform::open_link(&url);
                ("Opened.".into(), false)
            }
        };
        self.chat_finish(id, output, failed);
    }

    fn chat_done(&mut self, id: &str, output: String, failed: bool) {
        self.chat_finish(id, output, failed);
        self.chat_round_done();
    }

    fn chat_finish(&mut self, id: &str, output: String, failed: bool) {
        let Some(chat) = &mut self.chat else { return };
        if let Some((status, shown)) = chat.window.ui.tool(id) {
            *status = if failed { Status::Failed } else { Status::Done };
            *shown = output.clone();
        }
        if let Some(pending) = chat.pending.iter_mut().find(|p| p.call.id == id) {
            pending.result = Some((output, failed));
        }
    }

    /// Once every call of a turn has its result, send them all back and
    /// ask for the next turn.
    fn chat_round_done(&mut self) {
        let Some(chat) = &mut self.chat else { return };
        if chat.pending.is_empty() || chat.pending.iter().any(|p| p.result.is_none()) {
            return;
        }
        let results: Vec<(ai::Call, String, bool)> =
            chat.pending.drain(..).map(|p| { let (out, failed) = p.result.unwrap(); (p.call, out, failed) }).collect();
        let stop = chat.rounds > MAX_ROUNDS || results.iter().all(|(_, out, _)| out.starts_with("The answer was cut off"));
        chat.native.extend(ai::results_turns(chat.kind, &results));
        if stop {
            chat.window.ui.push(Entry::Note("Stopped before the next step. Send a message to go on.".into()));
            return;
        }
        self.chat_request();
    }

    /// Stop waiting: calls still open are answered as stopped, so the
    /// conversation can go on later.
    pub fn chat_stop(&mut self, why: &str) {
        let Some(chat) = &mut self.chat else { return };
        chat.serial += 1;
        chat.window.ui.busy = None;
        if !chat.pending.is_empty() {
            let results: Vec<(ai::Call, String, bool)> = chat
                .pending
                .drain(..)
                .map(|p| {
                    let (out, failed) = p.result.unwrap_or_else(|| ("Stopped by the user.".into(), true));
                    (p.call, out, failed)
                })
                .collect();
            for (call, _, _) in &results {
                if let Some((status, _)) = chat.window.ui.tool(&call.id) {
                    if matches!(status, Status::Asking(_) | Status::Checking | Status::Running) {
                        *status = Status::Denied;
                    }
                }
            }
            chat.native.extend(ai::results_turns(chat.kind, &results));
        } else if chat.native.last().is_some_and(|m| m["role"] == "user") {
            // A message with no answer yet: take it back.
            chat.native.pop();
        }
        chat.window.ui.push(Entry::Note(why.to_string()));
    }

    /// Diagnostic: the chat as text.
    pub fn chat_dump(&self) {
        let Some(chat) = &self.chat else {
            eprintln!("chat: closed");
            return;
        };
        let ui = &chat.window.ui;
        eprintln!("chat: busy {:?} turns {} permissions {:?}", ui.busy, chat.native.len(), ui.permissions.iter().map(|p| p.key()).collect::<Vec<_>>());
        for entry in &ui.entries {
            match entry {
                Entry::Tool { title, detail, status, output, .. } => {
                    eprintln!("  tool {title:?} {detail:?} {status:?} -> {:?}", output.chars().take(160).collect::<String>())
                }
                other => eprintln!("  {other:?}"),
            }
        }
    }
}
