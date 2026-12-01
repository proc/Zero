//! What the scripting API's requests do: see `api.rs` for the protocol.

use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Map, Value};
use winit::event_loop::ActiveEventLoop;

use crate::api::{self, flag, number, required, text};
use crate::{arrange, keys, App, Io, Origin, Pane, State, UserEvent};

type Params = Map<String, Value>;

/// What subscribers were last told about a pane.
struct Seen {
    title: String,
    cwd: Option<String>,
    /// How many commands have finished, and the last one's exit status.
    finished: (u64, Option<i32>),
}

/// What subscribers have been told so far.
#[derive(Default)]
pub struct Told {
    panes: HashMap<String, Seen>,
    focus: Option<String>,
    primed: bool,
}

pub(crate) fn pane_cwd(pane: &Pane) -> Option<String> {
    pane.term.cwd.clone().or_else(|| pane.os_cwd().map(|dir| dir.display().to_string()))
}

impl State {
    /// Bring a pane of this window to the front of it.
    pub(crate) fn api_focus(&mut self, pane: usize) -> Result<(), String> {
        let tab = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == pane)).ok_or("no such pane")?;
        self.select_tab(tab);
        self.tabs[tab].focus = pane;
        self.after_focus_change();
        Ok(())
    }

    fn api_focused(&self) -> Option<usize> {
        self.tabs.get(self.active).map(|tab| tab.focus)
    }

    fn api_describe(&self, profiles: &crate::config::Store) -> Value {
        let position = self.window.outer_position().map(|p| (p.x, p.y)).unwrap_or_default();
        let size = self.window.inner_size();
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let panes: Vec<Value> = tab
                    .panes
                    .iter()
                    .map(|pane| {
                        json!({
                            "id": api::pane_id(self.serial, pane.id),
                            "title": pane.title(),
                            "directory": pane_cwd(pane),
                            "job": match &pane.io {
                                Io::Pty(pty) => pty.foreground(),
                                Io::Tmux { .. } => None,
                            },
                            "columns": pane.term.cols,
                            "rows": pane.term.rows,
                            "profile": profiles.get(pane.profile).name,
                            "tmux": pane.tmux_pane().is_some(),
                            "focused": pane.id == tab.focus,
                        })
                    })
                    .collect();
                json!({"index": index, "active": index == self.active, "panes": panes})
            })
            .collect();
        json!({
            "id": self.serial,
            "focused": self.focused,
            "hotkey": self.hotkey,
            "position": [position.0, position.1],
            "size": [size.width, size.height],
            "tabs": tabs,
        })
    }
}

impl App {
    /// Open or close the API's socket, to match the settings.
    pub fn sync_api(&mut self) {
        let wanted = self.store.default_profile().scripting_api;
        if !wanted {
            self.api = None;
            self.subscribers.clear();
            return;
        }
        if self.api.is_some() {
            return;
        }
        let Some(path) = api::socket_path() else { return };
        let proxy = self.proxy.clone();
        let deliver = move |call: api::Call| {
            let _ = proxy.send_event(UserEvent::Api(call));
        };
        match api::Server::start(&path, deliver) {
            Ok(server) => self.api = Some(server),
            Err(e) => eprintln!("zero: the scripting API is not available at {}: {e}", path.display()),
        }
    }

    pub fn api_call(&mut self, event_loop: &ActiveEventLoop, call: api::Call) {
        let outcome = match self.api {
            Some(_) => self.api_run(event_loop, &call),
            None => Err("the scripting API is switched off".to_string()),
        };
        let _ = call.reply.send(outcome);
        // Whatever it asked for: closing, opening, redrawing.
        for index in (0..self.windows.len()).rev() {
            if let Some(state) = self.windows.get(index) {
                state.window.request_redraw();
                self.serve(event_loop, index);
            }
        }
    }

    /// The window scripts mean when they name none: the one in front.
    fn api_front(&self) -> Result<usize, String> {
        let focused = self.windows.iter().position(|s| s.focused);
        focused.or_else(|| self.windows.iter().rposition(|s| !s.hotkey)).ok_or_else(|| "no window is open".to_string())
    }

    fn api_window(&self, params: &Params) -> Result<usize, String> {
        match number(params, "window")? {
            Some(serial) => self.windows.iter().position(|s| s.serial == serial).ok_or_else(|| format!("no window {serial}")),
            None => self.api_front(),
        }
    }

    /// The pane a request names (or the focused one): its window's index
    /// and its id there.
    fn api_pane(&self, params: &Params) -> Result<(usize, usize), String> {
        let Some(name) = text(params, "pane")? else {
            let index = self.api_front()?;
            let pane = self.windows[index].api_focused().ok_or("no pane has the focus")?;
            return Ok((index, pane));
        };
        let (serial, pane) = api::parse_pane_id(name).ok_or_else(|| format!("`{name}` is not a pane: they look like 1.2"))?;
        let index = self.windows.iter().position(|s| s.serial == serial).ok_or_else(|| format!("no pane {name}"))?;
        let exists = self.windows[index].tabs.iter().any(|t| t.panes.iter().any(|p| p.id == pane));
        if exists {
            Ok((index, pane))
        } else {
            Err(format!("no pane {name}"))
        }
    }

    fn api_profile(&self, params: &Params) -> Result<Option<u32>, String> {
        let Some(name) = text(params, "profile")? else { return Ok(None) };
        let found = self.store.profiles.iter().find(|p| p.name == name);
        found.map(|p| Some(p.id)).ok_or_else(|| format!("no profile named {name}"))
    }

    fn api_dir(params: &Params) -> Result<Option<PathBuf>, String> {
        let Some(dir) = text(params, "dir")? else { return Ok(None) };
        let path = PathBuf::from(dir);
        if path.is_dir() {
            Ok(Some(path))
        } else {
            Err(format!("{dir} is not a directory"))
        }
    }

    fn api_run(&mut self, event_loop: &ActiveEventLoop, call: &api::Call) -> Result<Value, String> {
        let params = &call.params;
        match call.method.as_str() {
            "version" => Ok(json!({
                "api": api::VERSION,
                "zero": env!("CARGO_PKG_VERSION"),
                "methods": api::METHODS.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
                "events": api::EVENTS,
            })),
            "list" => {
                let windows: Vec<Value> = self.windows.iter().map(|s| s.api_describe(&self.store)).collect();
                Ok(json!({"windows": windows}))
            }
            "get_text" => {
                let (index, id) = self.api_pane(params)?;
                let history = number(params, "lines")?.unwrap_or(0).min(100_000) as i64;
                let state = &mut self.windows[index];
                let serial = state.serial;
                let pane = state.pane_by_id(id).ok_or("no such pane")?;
                let term = &pane.term;
                let mut out = String::new();
                for line in term.total_pushed - history..term.total_pushed + term.rows as i64 {
                    if let Some((text, _)) = term.line_text_at(line) {
                        out.push_str(&text);
                        out.push('\n');
                    }
                }
                // Blank lines below the last text say nothing.
                out.truncate(out.trim_end_matches('\n').len());
                out.push('\n');
                Ok(json!({
                    "pane": api::pane_id(serial, id),
                    "text": out,
                    "columns": term.cols,
                    "rows": term.rows,
                    "alternate_screen": term.alt,
                }))
            }
            "send_text" => {
                let (index, id) = self.api_pane(params)?;
                let mut bytes = required(params, "text")?.as_bytes().to_vec();
                if flag(params, "enter")? {
                    bytes.push(b'\r');
                }
                let state = &mut self.windows[index];
                let serial = state.serial;
                let pane = state.pane_by_id(id).ok_or("no such pane")?;
                pane.write(bytes);
                pane.term.scroll_to_bottom();
                Ok(json!({"pane": api::pane_id(serial, id)}))
            }
            "new_window" => {
                let (profile, dir) = (self.api_profile(params)?, Self::api_dir(params)?);
                let before = self.windows.len();
                self.open_window(event_loop, Origin { profile, force: dir.is_some(), dir, ..Origin::default() });
                if self.windows.len() == before {
                    return Err("the window could not be opened".into());
                }
                let state = &self.windows[before];
                let pane = state.api_focused().unwrap_or(0);
                Ok(json!({"window": state.serial, "pane": api::pane_id(state.serial, pane)}))
            }
            "new_tab" => {
                let index = self.api_window(params)?;
                let profile = self.api_profile(params)?.unwrap_or(self.store.default_profile().id);
                let dir = Self::api_dir(params)?;
                let state = &mut self.windows[index];
                let before = state.tabs.len();
                state.force_dir = dir;
                state.new_tab_with(profile);
                state.force_dir = None;
                if state.tabs.len() == before {
                    return Err("the session could not be started".into());
                }
                let pane = state.api_focused().unwrap_or(0);
                Ok(json!({"window": state.serial, "tab": state.active, "pane": api::pane_id(state.serial, pane)}))
            }
            "split" => {
                let (index, id) = self.api_pane(params)?;
                let side = match text(params, "direction")?.unwrap_or("right") {
                    "right" => true,
                    "down" => false,
                    other => return Err(format!("direction is right or down, not {other}")),
                };
                let profile = self.api_profile(params)?;
                let dir = Self::api_dir(params)?;
                let state = &mut self.windows[index];
                let pane = state.pane_by_id(id).ok_or("no such pane")?;
                if pane.tmux_pane().is_some() {
                    return Err("a tmux pane is split by tmux".into());
                }
                let cfg = self.store.get(profile.unwrap_or(pane.profile)).clone();
                state.api_focus(id)?;
                state.force_dir = dir;
                state.split_with(side, &cfg);
                state.force_dir = None;
                match state.api_focused() {
                    Some(new) if new != id => Ok(json!({"pane": api::pane_id(state.serial, new)})),
                    _ => Err("the pane could not be split".into()),
                }
            }
            "close_pane" => {
                let (index, id) = self.api_pane(params)?;
                self.windows[index].close_pane(id);
                Ok(json!({}))
            }
            "focus" => {
                let (index, id) = self.api_pane(params)?;
                let state = &mut self.windows[index];
                state.api_focus(id)?;
                state.window.focus_window();
                Ok(json!({"pane": api::pane_id(state.serial, id)}))
            }
            "set_profile" => {
                let (index, id) = self.api_pane(params)?;
                let profile = self.api_profile(params)?.ok_or("\"profile\" is needed")?;
                let scrollback = self.store.get(profile).scrollback;
                let state = &mut self.windows[index];
                let pane = state.pane_by_id(id).ok_or("no such pane")?;
                pane.profile = profile;
                pane.home = None;
                pane.term.set_scrollback_limit(scrollback);
                state.relayout();
                state.after_focus_change();
                Ok(json!({}))
            }
            "set_badge" => {
                let (index, id) = self.api_pane(params)?;
                let badge = text(params, "text")?.map(|t| t.chars().filter(|c| !c.is_control()).take(256).collect::<String>());
                let pane = self.windows[index].pane_by_id(id).ok_or("no such pane")?;
                pane.term.badge = badge;
                Ok(json!({}))
            }
            "set_user_var" => {
                let (index, id) = self.api_pane(params)?;
                let name = required(params, "name")?;
                let value: String = required(params, "value")?.chars().filter(|c| !c.is_control()).take(256).collect();
                let plain = !name.is_empty() && name.len() <= 64 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                if !plain {
                    return Err("a variable's name is letters, digits and _".into());
                }
                let pane = self.windows[index].pane_by_id(id).ok_or("no such pane")?;
                if pane.term.user_vars.len() >= 64 && !pane.term.user_vars.contains_key(name) {
                    return Err("that pane has too many variables".into());
                }
                pane.term.user_vars.insert(name.to_string(), value);
                Ok(json!({}))
            }
            "action" => {
                let name = required(params, "name")?;
                let index = self.api_window(params)?;
                let info = keys::ACTIONS.iter().find(|a| a.id == name).ok_or_else(|| format!("no action called {name}"))?;
                // Passwords stay between the user and the Keychain.
                if info.action == keys::Action::Passwords {
                    return Err("the password manager cannot be scripted".into());
                }
                self.windows[index].run_action(info.action);
                Ok(json!({}))
            }
            "profiles" => {
                let default = self.store.default_profile().id;
                let names: Vec<Value> =
                    self.store.profiles.iter().map(|p| json!({"name": p.name, "default": p.id == default})).collect();
                Ok(json!({"profiles": names}))
            }
            "arrangements" => {
                let names: Vec<Value> = self.book.list.iter().map(|a| json!({"name": a.name, "summary": a.summary()})).collect();
                Ok(json!({"arrangements": names}))
            }
            "save_arrangement" => {
                let name = arrange::clean_name(required(params, "name")?);
                if name.is_empty() {
                    return Err("an arrangement needs a name".into());
                }
                let index = self.api_front()?;
                self.arrange(event_loop, index, arrange::Request::Save(name.clone()));
                Ok(json!({"name": name}))
            }
            "restore_arrangement" => {
                let name = required(params, "name")?;
                if self.book.get(name).is_none() {
                    return Err(format!("no arrangement named {name}"));
                }
                let before = self.windows.len();
                let index = self.api_front().unwrap_or(0);
                self.arrange(event_loop, index, arrange::Request::Restore(name.to_string()));
                let opened: Vec<u64> = self.windows[before.min(self.windows.len())..].iter().map(|s| s.serial).collect();
                Ok(json!({"windows": opened}))
            }
            "subscribe" => {
                if !self.subscribers.iter().any(|s| std::sync::Arc::ptr_eq(s, &call.stream)) {
                    self.subscribers.push(call.stream.clone());
                }
                Ok(json!({"events": api::EVENTS}))
            }
            other => Err(format!("no method called {other}: `zero api` lists them")),
        }
    }

    /// Tell subscribers what has changed since they were last told.
    pub fn api_events(&mut self) {
        if self.subscribers.is_empty() {
            self.told = Told::default();
            return;
        }
        let mut now: HashMap<String, Seen> = HashMap::new();
        let mut focus = None;
        for state in &self.windows {
            for (index, tab) in state.tabs.iter().enumerate() {
                for pane in &tab.panes {
                    let id = api::pane_id(state.serial, pane.id);
                    if state.focused && index == state.active && pane.id == tab.focus {
                        focus = Some(id.clone());
                    }
                    let seen = Seen { title: pane.title().to_string(), cwd: pane_cwd(pane), finished: pane.term.commands_done };
                    now.insert(id, seen);
                }
            }
        }
        let mut events = Vec::new();
        if self.told.primed {
            for (id, seen) in &now {
                let Some(old) = self.told.panes.get(id) else {
                    events.push(json!({"event": "pane_opened", "pane": id, "title": seen.title, "directory": seen.cwd}));
                    continue;
                };
                if old.title != seen.title {
                    events.push(json!({"event": "title_changed", "pane": id, "title": seen.title}));
                }
                if old.cwd != seen.cwd {
                    events.push(json!({"event": "directory_changed", "pane": id, "directory": seen.cwd}));
                }
                if old.finished.0 != seen.finished.0 {
                    events.push(json!({"event": "command_finished", "pane": id, "exit": seen.finished.1}));
                }
            }
            for id in self.told.panes.keys().filter(|id| !now.contains_key(*id)) {
                events.push(json!({"event": "pane_closed", "pane": id}));
            }
            if focus.is_some() && focus != self.told.focus {
                events.push(json!({"event": "focus_changed", "pane": focus}));
            }
        }
        // Keep the focus last known while no window of ours is in front.
        let focus = focus.or(self.told.focus.take());
        self.told = Told { panes: now, focus, primed: true };
        for event in events {
            self.subscribers.retain(|stream| api::send(stream, &event));
        }
    }

}
