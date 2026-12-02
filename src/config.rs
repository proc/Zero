//! Settings: built-in defaults, then iTerm2's profiles (if iTerm2 is
//! installed and `import_iterm2` is on), then `~/.config/zero/config.json`.
//!
//! The config file is one JSON object: `default_profile` (a name),
//! `shared` (the settings every profile shares, with the key bindings in
//! `keys`) and `profiles`, a list of objects with a `name`, settings, `ansi`
//! (the 16 colours) and `triggers`. The first profile is the base: a later
//! one starts from it and changes what it lists. Each setting is a key of
//! [`Config::entries`], read through [`Config::apply`], so the settings
//! window (Cmd+,), which writes this file, and a hand-written file agree.
//!
//! Before it was JSON, the file was `~/.config/zero/config`, of `key = value`
//! lines and `[profile Name]` sections. That form is still read when there
//! is no JSON file yet (it is never written), and the next save writes JSON.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::ai;
use crate::editor::Editor;
use crate::keys;
use crate::theme::{parse_hex, to_hex, Rgb, Theme};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CursorShape {
    Block,
    Bar,
    Underline,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum WorkingDir {
    Home,
    /// Start new tabs and splits in the focused pane's directory.
    Reuse,
    Custom,
}

/// Which Option keys act as Meta (send Esc+key) instead of typing symbols.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum OptionMeta {
    Neither,
    Left,
    Right,
    Both,
}

/// What a trigger does when its pattern matches a line of output.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TriggerAction {
    /// Recolour the matched text.
    Highlight,
    /// Play the alert sound and mark the tab.
    Bell,
    /// Post a notification with `text`.
    Notify,
    /// Type `text` into the session.
    SendText,
    /// Run `text` as a shell command.
    Run,
}

pub const TRIGGER_ACTIONS: &[(TriggerAction, &str, &str)] = &[
    (TriggerAction::Highlight, "highlight", "Highlight Text"),
    (TriggerAction::Bell, "bell", "Ring Bell"),
    (TriggerAction::Notify, "notify", "Post Notification"),
    (TriggerAction::SendText, "send", "Send Text"),
    (TriggerAction::Run, "run", "Run Command"),
];

/// A regular expression watched for in a profile's output.
#[derive(Clone, PartialEq, Debug)]
pub struct Trigger {
    pub regex: String,
    pub action: TriggerAction,
    /// The notification, the text to send or the command to run.
    pub text: String,
    /// Highlight colours; `None` leaves that colour alone.
    pub fg: Option<Rgb>,
    pub bg: Option<Rgb>,
    /// Also check the line being written, before it is finished (for
    /// prompts, which do not end with a newline).
    pub instant: bool,
}

impl Default for Trigger {
    fn default() -> Trigger {
        Trigger {
            regex: String::new(),
            action: TriggerAction::Highlight,
            text: String::new(),
            fg: Some([0, 0, 0]),
            bg: Some([255, 225, 60]),
            instant: false,
        }
    }
}

/// Most triggers a profile may have.
pub const MAX_TRIGGERS: usize = 100;

/// One profile's settings, together with the settings all profiles share
/// (see [`is_shared`]), which a [`Store`] keeps identical across profiles.
#[derive(Clone, PartialEq, Debug)]
pub struct Config {
    /// The profile's name, and an id that stays the same while the app runs
    /// even if the profile is renamed.
    pub name: String,
    pub id: u32,

    // Text
    pub font: Option<String>,
    pub font_size: f32,
    pub h_spacing: f32,
    pub v_spacing: f32,
    pub bold_font: bool,
    pub italic_font: bool,
    pub antialias: bool,
    /// macOS stroke thickening ("font smoothing"); off gives thin strokes.
    pub font_smoothing: bool,
    /// Draw powerline separators ourselves instead of using the font's.
    pub builtin_powerline: bool,
    /// Join character sequences like `->` and `!=` into the font's
    /// ligatures, if it has any.
    pub ligatures: bool,
    pub cursor_shape: CursorShape,
    pub cursor_blink: bool,

    // Window
    pub opacity: f32,
    pub blur: bool,
    pub blur_radius: f32,
    pub padding: f32,
    pub columns: usize,
    pub rows: usize,
    /// Draw the tabs inside the window's title bar (iTerm2's Minimal theme).
    pub tabs_in_titlebar: bool,
    pub tab_bar_always: bool,
    pub tab_bar_bottom: bool,
    /// A strip showing the directory, git branch, clock and so on.
    pub status_bar: bool,
    pub status_bar_top: bool,
    /// What it shows: see `statusbar::parse`.
    pub status_bar_components: String,
    pub dim_inactive: bool,
    pub dim_amount: f32,
    /// System-wide shortcut that shows and hides the hotkey window, like
    /// `alt+space`; empty for none.
    pub hotkey: String,
    /// Hide the hotkey window when another window or app takes the focus.
    pub hotkey_autohide: bool,
    /// Slide the hotkey window in and out instead of switching it.
    pub hotkey_animate: bool,
    /// Its height, as a percentage of the screen's.
    pub hotkey_height: f32,
    /// Name of the profile it uses; empty for the default profile.
    pub hotkey_profile: String,
    /// The window arrangement opened at launch; empty for a new window.
    pub startup_arrangement: String,
    /// Ask macOS to authenticate the user before the password manager opens.
    pub password_manager_auth: bool,
    /// Let other programs drive Zero over a socket: see `api.rs`.
    pub scripting_api: bool,
    /// Reopen the windows, tabs and splits of the last run, with what they
    /// showed: see `session.rs`.
    pub restore_session: bool,
    /// Keep the command history in a file, so it outlives Zero.
    pub save_command_history: bool,
    /// Memory each session may use to record its screen for instant
    /// replay, in megabytes; 0 records nothing.
    pub instant_replay_mb: usize,
    /// How long a closed pane or tab can be brought back, in seconds; 0
    /// closes at once.
    pub undo_close_seconds: usize,
    /// Ask AI (see `ai`): who is asked, which model, at what address, in
    /// which format (a custom endpoint), and what is sent along.
    pub ai_provider: ai::Provider,
    pub ai_model: String,
    pub ai_endpoint: String,
    pub ai_format: ai::Format,
    pub ai_share: ai::Share,
    /// Consent for anything to be sent, how long to wait, the prompts
    /// (empty for the built-in ones), suggestions while typing, the safety
    /// check, each chat capability's default permission, and saved models.
    pub ai_enabled: bool,
    pub ai_timeout: usize,
    pub ai_prompt_command: String,
    pub ai_prompt_suggest: String,
    pub ai_prompt_chat: String,
    pub ai_suggest: bool,
    pub ai_check_safety: bool,
    pub ai_allow: [ai::Permission; 8],
    pub ai_saved: Vec<ai::Saved>,

    // Terminal
    /// Command to run; empty means the login shell.
    pub command: String,
    pub working_dir: WorkingDir,
    pub custom_dir: String,
    pub term: String,
    pub scrollback: usize,
    pub mouse_reporting: bool,
    /// Wheel sends arrow keys in the alternate screen (pagers, editors).
    pub alternate_scroll: bool,
    pub copy_on_select: bool,
    /// A double-click selects URLs, quoted strings and bracketed groups
    /// whole, and words without the punctuation after them.
    pub smart_selection: bool,
    /// What opens a Cmd+clicked file, and the command for the
    /// command-running choices (see `editor`).
    pub open_files_with: Editor,
    pub open_files_command: String,
    /// Automatic profile switching: where a pane takes on this profile
    /// (see `autoswitch`).
    pub switch_rules: String,
    pub option_meta: OptionMeta,
    pub visual_bell: bool,
    pub audible_bell: bool,
    /// Make the shell report prompts and commands (loaded automatically
    /// into zsh).
    pub shell_integration: bool,
    /// Show a mark beside each prompt, coloured by how its command ended.
    pub show_marks: bool,
    /// The tab and window title: a format like the badge's; empty for the
    /// title the program set.
    pub title_format: String,
    /// Take this Mac's own name out of titles programs set.
    pub title_hide_local_host: bool,
    /// A large faint label in each pane's corner: see `badge::expand`.
    pub badge: String,
    pub badge_color: Rgb,
    pub badge_opacity: f32,
    /// Post a notification when a command that ran for a while finishes
    /// and its session is not in front.
    pub notify_finished: bool,

    pub triggers: Vec<Trigger>,

    pub import_iterm2: bool,
    pub theme: Theme,
    /// Shortcuts, parallel to [`keys::ACTIONS`].
    pub bindings: Vec<String>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            name: "Default".into(),
            id: 0,
            font: None,
            font_size: 13.0,
            h_spacing: 1.0,
            v_spacing: 1.0,
            bold_font: true,
            italic_font: true,
            antialias: true,
            font_smoothing: false,
            builtin_powerline: true,
            ligatures: true,
            cursor_shape: CursorShape::Block,
            cursor_blink: true,
            opacity: 1.0,
            blur: false,
            blur_radius: 10.0,
            padding: 5.0,
            columns: 100,
            rows: 30,
            tabs_in_titlebar: cfg!(target_os = "macos"),
            tab_bar_always: false,
            tab_bar_bottom: false,
            status_bar: false,
            status_bar_top: false,
            status_bar_components: crate::statusbar::DEFAULT.to_string(),
            dim_inactive: true,
            dim_amount: 0.4,
            hotkey: String::new(),
            hotkey_autohide: true,
            hotkey_animate: true,
            hotkey_height: 45.0,
            hotkey_profile: String::new(),
            startup_arrangement: String::new(),
            password_manager_auth: true,
            scripting_api: false,
            restore_session: true,
            save_command_history: true,
            instant_replay_mb: 4,
            undo_close_seconds: 5,
            ai_provider: ai::Provider::Off,
            ai_model: String::new(),
            ai_endpoint: String::new(),
            ai_format: ai::Format::OpenAi,
            ai_share: ai::Share::Nothing,
            ai_enabled: false,
            ai_timeout: 120,
            ai_prompt_command: String::new(),
            ai_prompt_suggest: String::new(),
            ai_prompt_chat: String::new(),
            ai_suggest: false,
            ai_check_safety: false,
            ai_allow: [ai::Permission::Ask; 8],
            ai_saved: Vec::new(),
            command: String::new(),
            working_dir: WorkingDir::Reuse,
            custom_dir: String::new(),
            term: "xterm-256color".into(),
            scrollback: 10_000,
            mouse_reporting: true,
            alternate_scroll: true,
            copy_on_select: false,
            smart_selection: true,
            open_files_with: Editor::Default,
            open_files_command: String::new(),
            switch_rules: String::new(),
            option_meta: OptionMeta::Both,
            visual_bell: false,
            audible_bell: false,
            shell_integration: true,
            show_marks: true,
            title_format: String::new(),
            title_hide_local_host: true,
            badge: String::new(),
            badge_color: [255, 0, 0],
            badge_opacity: 0.5,
            notify_finished: false,
            triggers: Vec::new(),
            import_iterm2: true,
            theme: Theme::default(),
            bindings: keys::default_bindings(),
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

pub fn config_path() -> Option<PathBuf> {
    // ZERO_CONFIG points at another file, e.g. to try settings out.
    if let Some(path) = std::env::var_os("ZERO_CONFIG") {
        return Some(PathBuf::from(path));
    }
    home().map(|h| h.join(".config/zero/config.json"))
}

/// The `key = value` file Zero used before its config was JSON, read when
/// there is no JSON file yet. It is never written to.
fn legacy_path() -> Option<PathBuf> {
    match std::env::var_os("ZERO_CONFIG") {
        Some(_) => None,
        None => home().map(|h| h.join(".config/zero/config")),
    }
}

/// Settings shared by every profile rather than belonging to one.
pub fn is_shared(key: &str) -> bool {
    const SHARED: &[&str] = &[
        "import_iterm2",
        "tabs_in_titlebar",
        "tab_bar_always",
        "tab_bar_bottom",
        "status_bar",
        "status_bar_top",
        "status_bar_components",
        "dim_inactive",
        "dim_amount",
        "hotkey",
        "hotkey_autohide",
        "hotkey_animate",
        "hotkey_height",
        "hotkey_profile",
        "startup_arrangement",
        "password_manager_auth",
        "scripting_api",
        "restore_session",
        "save_command_history",
        "instant_replay_mb",
        "undo_close_seconds",
        "ai_provider",
        "ai_model",
        "ai_endpoint",
        "ai_format",
        "ai_share",
        "ai_enabled",
        "ai_timeout",
        "ai_prompt_command",
        "ai_prompt_suggest",
        "ai_prompt_chat",
        "ai_suggest",
        "ai_check_safety",
        "ai_saved",
    ];
    SHARED.contains(&key) || key.starts_with("key.") || key.starts_with("ai_allow_") || key.starts_with("ai_saved.")
}

/// All profiles. There is always at least one.
#[derive(Clone, PartialEq, Debug)]
pub struct Store {
    pub profiles: Vec<Config>,
    /// Index of the profile new windows and tabs use.
    pub default: usize,
}

impl Default for Store {
    fn default() -> Store {
        Store { profiles: vec![Config::default()], default: 0 }
    }
}

/// What went wrong reading the config file, to tell the user.
static PROBLEM: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn problem() -> Option<&'static str> {
    PROBLEM.get().map(String::as_str)
}

pub fn load() -> Store {
    let path = config_path();
    let file = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
    let mut store = match file {
        Some(text) if looks_like_json(&text) => match Store::parse_json(&text, true) {
            Ok(store) => store,
            Err(e) => {
                // Keep what was there: the next save would replace it.
                let path = path.unwrap_or_default();
                let mut kept = path.clone().into_os_string();
                kept.push(".broken");
                let saved = std::fs::copy(&path, &kept).is_ok();
                let problem = format!(
                    "{} is not valid JSON ({e}), so Zero started with its default settings{}",
                    path.display(),
                    if saved { format!(". A copy is in {}.", PathBuf::from(&kept).display()) } else { ".".to_string() }
                );
                eprintln!("zero: {problem}");
                let _ = PROBLEM.set(problem);
                Store::parse("", true)
            }
        },
        // A file in the old `key = value` form (ZERO_CONFIG may name one).
        Some(text) => Store::parse(&text, true),
        None => {
            let old = legacy_path().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default();
            Store::parse(&old, true)
        }
    };
    if let Ok(font) = std::env::var("ZERO_FONT") {
        for profile in &mut store.profiles {
            profile.font = Some(font.clone());
        }
    }
    store
}

impl Store {
    pub fn default_profile(&self) -> &Config {
        &self.profiles[self.default.min(self.profiles.len() - 1)]
    }

    /// The profile with this id, or the default one if it is gone.
    pub fn get(&self, id: u32) -> &Config {
        self.profiles.iter().find(|p| p.id == id).unwrap_or(self.default_profile())
    }

    /// An id no profile uses yet.
    pub fn fresh_id(&self) -> u32 {
        self.profiles.iter().map(|p| p.id + 1).max().unwrap_or(0)
    }

    /// A name no profile uses yet, based on `wanted`.
    pub fn fresh_name(&self, wanted: &str) -> String {
        let wanted = if wanted.trim().is_empty() { "Profile" } else { wanted.trim() };
        let taken = |name: &str| self.profiles.iter().any(|p| p.name.eq_ignore_ascii_case(name));
        if !taken(wanted) {
            return wanted.to_string();
        }
        (2..).map(|n| format!("{wanted} {n}")).find(|name| !taken(name)).unwrap()
    }

    /// Make the store consistent: values in range, distinct names and ids,
    /// and the shared settings of profile `shared_from` copied to the rest.
    pub fn sanitize(&mut self, shared_from: usize) {
        if self.profiles.is_empty() {
            self.profiles.push(Config::default());
        }
        self.default = self.default.min(self.profiles.len() - 1);
        let shared = self.profiles[shared_from.min(self.profiles.len() - 1)].clone();
        for i in 0..self.profiles.len() {
            let mut profile = std::mem::take(&mut self.profiles[i]);
            profile.copy_shared(&shared);
            profile.sanitize();
            // Section headers cannot hold brackets or line breaks.
            profile.name = profile.name.replace(['[', ']', '\n', '\r'], " ").trim().to_string();
            profile.name = Store { profiles: self.profiles[..i].to_vec(), default: 0 }.fresh_name(&profile.name);
            if self.profiles[..i].iter().any(|p| p.id == profile.id) {
                profile.id = self.fresh_id().max(profile.id + 1);
            }
            self.profiles[i] = profile;
        }
    }

    /// Read a config file in the old `key = value` form. `import` allows
    /// adopting iTerm2's profiles when the file does not turn that off.
    pub fn parse(text: &str, import: bool) -> Store {
        let mut sections = parse_sections(text).into_iter();
        let (_, top) = sections.next().unwrap_or_default();
        let sections: Vec<(String, Vec<(String, String)>)> = sections.map(|(name, entries)| (name.unwrap_or_default(), entries)).collect();
        Store::from_entries(top, sections, import)
    }

    /// Read a JSON config file.
    pub fn parse_json(text: &str, import: bool) -> Result<Store, String> {
        let root: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let root = root.as_object().ok_or("the file must hold one JSON object")?;
        let mut top = Vec::new();
        if let Some(name) = root.get("default_profile").and_then(Value::as_str) {
            top.push(("default_profile".to_string(), name.to_string()));
        }
        for (key, value) in root.get("shared").and_then(Value::as_object).into_iter().flatten() {
            match (key.as_str(), value) {
                ("keys", Value::Object(keys)) => {
                    for (id, binding) in keys {
                        if let Some(binding) = scalar(binding) {
                            top.push((format!("key.{id}"), binding));
                        }
                    }
                }
                ("ai_saved", Value::Array(list)) => {
                    top.push(("ai_saved".to_string(), list.len().to_string()));
                    for (i, item) in list.iter().enumerate() {
                        for (field, value) in item.as_object().into_iter().flatten() {
                            if let Some(value) = scalar(value) {
                                top.push((format!("ai_saved.{}.{field}", i + 1), value));
                            }
                        }
                    }
                }
                _ => match scalar(value) {
                    Some(value) => top.push((key.clone(), value)),
                    None => eprintln!("zero: ignoring config setting `{key}`: not a plain value"),
                },
            }
        }
        for key in root.keys().filter(|k| !["default_profile", "shared", "profiles"].contains(&k.as_str())) {
            eprintln!("zero: ignoring config setting `{key}`");
        }
        let profiles = root.get("profiles").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut sections = Vec::new();
        for (i, profile) in profiles.iter().enumerate() {
            let Some(profile) = profile.as_object() else { continue };
            let name = profile.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let entries = profile_entries(profile);
            if i == 0 {
                if !name.is_empty() {
                    top.push(("profile_name".to_string(), name));
                }
                top.extend(entries);
            } else {
                sections.push((name, entries));
            }
        }
        Ok(Store::from_entries(top, sections, import))
    }

    /// Build the profiles from settings: `top` for the first profile and
    /// the shared ones, then each further profile by name.
    fn from_entries(top: Vec<(String, String)>, sections: Vec<(String, Vec<(String, String)>)>, import: bool) -> Store {
        let wants_import = top
            .iter()
            .find(|(k, _)| k == "import_iterm2")
            .map(|(_, v)| parse_bool(v).unwrap_or(true))
            .unwrap_or(true);

        let mut store = Store::default();
        if import && wants_import {
            if let Some(imported) = iterm2_store() {
                store = imported;
            }
        }
        // The top of the file is the first profile (and the shared settings).
        let mut default_name = None;
        let base = &mut store.profiles[0];
        for (key, value) in &top {
            let known = match key.as_str() {
                "default_profile" => {
                    default_name = Some(value.clone());
                    true
                }
                "profile_name" => {
                    base.name = value.clone();
                    true
                }
                _ => base.apply(key, value),
            };
            if !known {
                eprintln!("zero: ignoring config entry `{key} = {value}`");
            }
        }
        // A section changes the profile of that name, or starts a new one
        // from the first profile.
        for (name, entries) in sections {
            let index = match store.profiles.iter().position(|p| p.name.eq_ignore_ascii_case(&name)) {
                Some(index) => index,
                None => {
                    let id = store.fresh_id();
                    store.profiles.push(Config { name: name.clone(), id, ..store.profiles[0].clone() });
                    store.profiles.len() - 1
                }
            };
            for (key, value) in &entries {
                if is_shared(key) || !store.profiles[index].apply(key, value) {
                    eprintln!("zero: ignoring config entry `{key} = {value}` in profile {name}");
                }
            }
        }
        if let Some(name) = default_name {
            if let Some(index) = store.profiles.iter().position(|p| p.name.eq_ignore_ascii_case(&name)) {
                store.default = index;
            }
        }
        store.sanitize(0);
        store
    }

    /// The config file holding every profile, as JSON: the default
    /// profile's name, the settings every profile shares (key bindings
    /// among them), then each profile.
    pub fn to_json(&self) -> String {
        let mut shared = Map::new();
        let mut keys = Map::new();
        let mut saved: Vec<Map<String, Value>> = Vec::new();
        let mut profiles = Vec::new();
        for (i, profile) in self.profiles.iter().enumerate() {
            let mut out = Map::new();
            out.insert("name".into(), Value::String(profile.name.clone()));
            let mut ansi = Vec::new();
            let mut triggers: Vec<Map<String, Value>> = Vec::new();
            for (key, value) in profile.entries() {
                if let Some(id) = key.strip_prefix("key.") {
                    if i == 0 {
                        keys.insert(id.to_string(), Value::String(value));
                    }
                } else if let Some((n, field)) = key.strip_prefix("ai_saved.").and_then(|k| k.split_once('.')) {
                    if i == 0 {
                        let Ok(n) = n.parse::<usize>() else { continue };
                        if saved.len() < n {
                            saved.resize(n, Map::new());
                        }
                        saved[n - 1].insert(field.to_string(), Value::String(value));
                    }
                } else if key == "ai_saved" {
                } else if is_shared(&key) {
                    if i == 0 {
                        // The file is now the source of truth; importing again
                        // at the next launch would be overridden anyway.
                        let value = if key == "import_iterm2" { "false".to_string() } else { value };
                        shared.insert(key, typed(&value));
                    }
                } else if key.strip_prefix("color").is_some_and(|n| n.parse::<usize>().is_ok()) {
                    ansi.push(Value::String(value));
                } else if let Some((n, field)) = key.strip_prefix("trigger.").and_then(|k| k.split_once('.')) {
                    let Ok(n) = n.parse::<usize>() else { continue };
                    if triggers.len() < n {
                        triggers.resize(n, Map::new());
                    }
                    let value = match field {
                        // Written quoted for the old form, to keep spaces.
                        "regex" | "text" => Value::String(value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).unwrap_or(&value).to_string()),
                        "fg" | "bg" if value == "none" => Value::Null,
                        _ => typed(&value),
                    };
                    triggers[n - 1].insert(field.to_string(), value);
                } else if key != "triggers" {
                    out.insert(key, typed(&value));
                }
            }
            out.insert("ansi".into(), Value::Array(ansi));
            out.insert("triggers".into(), Value::Array(triggers.into_iter().map(Value::Object).collect()));
            profiles.push(Value::Object(out));
        }
        shared.insert("ai_saved".into(), Value::Array(saved.into_iter().map(Value::Object).collect()));
        shared.insert("keys".into(), Value::Object(keys));
        let mut root = Map::new();
        root.insert("default_profile".into(), Value::String(self.default_profile().name.clone()));
        root.insert("shared".into(), Value::Object(shared));
        root.insert("profiles".into(), Value::Array(profiles));
        let mut text = serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_default();
        text.push('\n');
        text
    }

    /// The config in the old `key = value` form (Zero now only reads it).
    #[cfg(test)]
    pub fn to_text(&self) -> String {
        let mut text = String::from("# zero settings. Written by the settings window (Cmd+,).\n");
        text.push_str(&format!("default_profile = {}\n", self.default_profile().name));
        for (i, profile) in self.profiles.iter().enumerate() {
            if i == 0 {
                text.push_str(&format!("profile_name = {}\n", profile.name));
            } else {
                text.push_str(&format!("\n[profile {}]\n", profile.name));
            }
            for (key, value) in profile.entries() {
                if i > 0 && is_shared(&key) {
                    continue;
                }
                // The file is now the source of truth; importing again at the
                // next launch would be overridden line by line anyway.
                let value = if key == "import_iterm2" { "false".to_string() } else { value };
                text.push_str(&format!("{key} = {value}\n"));
            }
        }
        text
    }

    /// Write every profile to `~/.config/zero/config.json`.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = config_path() else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Whole or not at all: written beside it, then moved into place.
        let mut partial = path.clone().into_os_string();
        partial.push(".partial");
        std::fs::write(&partial, self.to_json())?;
        std::fs::rename(&partial, &path)
    }

    /// Add iTerm2's profiles that are not here yet (by name). Returns how
    /// many were added.
    pub fn import_iterm2(&mut self) -> usize {
        let Some(theirs) = iterm2_store() else { return 0 };
        let shared = self.profiles[0].clone();
        let mut added = 0;
        for mut profile in theirs.profiles {
            if self.profiles.iter().any(|p| p.name.eq_ignore_ascii_case(&profile.name)) {
                continue;
            }
            profile.id = self.fresh_id();
            profile.copy_shared(&shared);
            self.profiles.push(profile);
            added += 1;
        }
        added
    }
}

/// Split a config file into the lines before any `[profile Name]` header and
/// one named section per header.
fn parse_sections(text: &str) -> Vec<(Option<String>, Vec<(String, String)>)> {
    let mut sections = vec![(None, String::new())];
    for line in text.lines() {
        let trimmed = line.trim();
        let header = trimmed.strip_prefix('[').and_then(|l| l.strip_suffix(']'));
        match header.map(str::trim) {
            Some(header) if header.to_lowercase().starts_with("profile ") => {
                sections.push((Some(header[8..].trim().to_string()), String::new()));
            }
            _ => {
                let body = &mut sections.last_mut().unwrap().1;
                body.push_str(line);
                body.push('\n');
            }
        }
    }
    sections.into_iter().map(|(name, body)| (name, parse_entries(&body))).collect()
}

fn parse_entries(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            // `#` starts a comment unless it begins a colour value.
            // Trigger patterns and text are taken whole, quotes and all.
            let raw = line.trim_start().to_lowercase().starts_with("trigger.");
            let line = match line.find(" #") {
                Some(i) if !raw && !line[..i].trim_end().ends_with('=') => &line[..i],
                _ => line,
            };
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            // A value may be wrapped in one pair of quotes; quotes that are
            // part of it (a command ending in a quoted argument) are kept.
            let value = value.trim();
            let unquoted = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')).filter(|v| !v.contains('"'));
            let value = if raw { value } else { unquoted.unwrap_or(value) };
            Some((key.trim().to_lowercase(), value.to_string()))
        })
        .collect()
}

/// Whether a config file is JSON rather than the old `key = value` form.
pub fn looks_like_json(text: &str) -> bool {
    text.trim_start().starts_with('{')
}

/// A setting's value as JSON: true and false, numbers, else text.
fn typed(value: &str) -> Value {
    match value {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    // Only where it reads back the same, so nothing is reformatted.
    if let Ok(n) = value.parse::<i64>() {
        if n.to_string() == value {
            return Value::from(n);
        }
    }
    if let Ok(x) = value.parse::<f64>() {
        if let Some(n) = serde_json::Number::from_f64(x).filter(|n| n.to_string() == value) {
            return Value::Number(n);
        }
    }
    Value::String(value.to_string())
}

/// A JSON value as a setting's value; `None` for lists and objects.
fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null => Some("none".to_string()),
        _ => None,
    }
}

/// One profile's settings from its JSON object.
fn profile_entries(profile: &Map<String, Value>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (key, value) in profile {
        match (key.as_str(), value) {
            ("name", _) => {}
            ("ansi", Value::Array(colors)) => {
                for (i, color) in colors.iter().enumerate() {
                    if let Some(color) = scalar(color) {
                        out.push((format!("color{i}"), color));
                    }
                }
            }
            ("triggers", Value::Array(triggers)) => {
                out.push(("triggers".to_string(), triggers.len().to_string()));
                for (i, trigger) in triggers.iter().enumerate() {
                    for (field, value) in trigger.as_object().into_iter().flatten() {
                        let Some(value) = scalar(value) else { continue };
                        // Quoted, as the old form keeps leading and trailing spaces.
                        let value = if field == "regex" || field == "text" { format!("\"{value}\"") } else { value };
                        out.push((format!("trigger.{}.{field}", i + 1), value));
                    }
                }
            }
            _ => match scalar(value) {
                Some(value) => out.push((key.clone(), value)),
                None => eprintln!("zero: ignoring config setting `{key}`: not a plain value"),
            },
        }
    }
    out
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.to_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" => Some(false),
        _ => None,
    }
}

fn opt_hex(c: Option<Rgb>) -> String {
    c.map(to_hex).unwrap_or_else(|| "none".into())
}

impl Config {
    /// Ask AI's settings.
    pub fn ai(&self) -> ai::Settings {
        ai::Settings {
            enabled: self.ai_enabled,
            provider: self.ai_provider,
            model: self.ai_model.clone(),
            endpoint: self.ai_endpoint.clone(),
            format: self.ai_format,
            share: self.ai_share,
            timeout: std::time::Duration::from_secs(self.ai_timeout as u64),
            command_prompt: self.ai_prompt_command.clone(),
            suggest_prompt: self.ai_prompt_suggest.clone(),
            chat_prompt: self.ai_prompt_chat.clone(),
            suggest: self.ai_suggest,
            check_safety: self.ai_check_safety,
            permissions: self.ai_allow,
        }
    }

    /// Take the settings every profile shares from `other`.
    pub fn copy_shared(&mut self, other: &Config) {
        self.import_iterm2 = other.import_iterm2;
        self.tabs_in_titlebar = other.tabs_in_titlebar;
        self.tab_bar_always = other.tab_bar_always;
        self.tab_bar_bottom = other.tab_bar_bottom;
        self.status_bar = other.status_bar;
        self.status_bar_top = other.status_bar_top;
        self.status_bar_components = other.status_bar_components.clone();
        self.dim_inactive = other.dim_inactive;
        self.dim_amount = other.dim_amount;
        self.hotkey = other.hotkey.clone();
        self.hotkey_autohide = other.hotkey_autohide;
        self.hotkey_animate = other.hotkey_animate;
        self.hotkey_height = other.hotkey_height;
        self.hotkey_profile = other.hotkey_profile.clone();
        self.startup_arrangement = other.startup_arrangement.clone();
        self.password_manager_auth = other.password_manager_auth;
        self.scripting_api = other.scripting_api;
        self.restore_session = other.restore_session;
        self.save_command_history = other.save_command_history;
        self.instant_replay_mb = other.instant_replay_mb;
        self.undo_close_seconds = other.undo_close_seconds;
        self.ai_provider = other.ai_provider;
        self.ai_model = other.ai_model.clone();
        self.ai_endpoint = other.ai_endpoint.clone();
        self.ai_format = other.ai_format;
        self.ai_share = other.ai_share;
        self.ai_enabled = other.ai_enabled;
        self.ai_timeout = other.ai_timeout;
        self.ai_prompt_command = other.ai_prompt_command.clone();
        self.ai_prompt_suggest = other.ai_prompt_suggest.clone();
        self.ai_prompt_chat = other.ai_prompt_chat.clone();
        self.ai_suggest = other.ai_suggest;
        self.ai_check_safety = other.ai_check_safety;
        self.ai_allow = other.ai_allow;
        self.ai_saved = other.ai_saved.clone();
        self.bindings = other.bindings.clone();
    }

    /// Clamp values to ranges the rest of the app can rely on.
    pub fn sanitize(&mut self) {
        self.font_size = self.font_size.clamp(6.0, 72.0);
        self.h_spacing = self.h_spacing.clamp(0.5, 2.0);
        self.v_spacing = self.v_spacing.clamp(0.5, 2.0);
        self.opacity = self.opacity.clamp(0.1, 1.0);
        self.blur_radius = self.blur_radius.clamp(0.0, 64.0);
        self.padding = self.padding.clamp(0.0, 64.0);
        self.columns = self.columns.clamp(20, 500);
        self.rows = self.rows.clamp(5, 200);
        self.dim_amount = self.dim_amount.clamp(0.0, 0.9);
        self.hotkey_height = self.hotkey_height.clamp(10.0, 100.0);
        self.scrollback = self.scrollback.min(1_000_000);
        self.instant_replay_mb = self.instant_replay_mb.min(256);
        self.undo_close_seconds = self.undo_close_seconds.min(60);
        self.ai_timeout = self.ai_timeout.clamp(5, 3600);
        self.theme.minimum_contrast = self.theme.minimum_contrast.clamp(0.0, 1.0);
        self.bindings.resize(keys::ACTIONS.len(), String::new());
        self.triggers.truncate(MAX_TRIGGERS);
        if self.term.trim().is_empty() {
            self.term = "xterm-256color".into();
        }
    }

    /// Every setting as config-file `(key, value)` pairs.
    pub fn entries(&self) -> Vec<(String, String)> {
        let t = &self.theme;
        let mut out: Vec<(String, String)> = Vec::new();
        let mut put = |k: &str, v: String| out.push((k.to_string(), v));

        put("import_iterm2", self.import_iterm2.to_string());
        put("font", self.font.clone().unwrap_or_default());
        put("font_size", self.font_size.to_string());
        put("horizontal_spacing", self.h_spacing.to_string());
        put("vertical_spacing", self.v_spacing.to_string());
        put("bold_font", self.bold_font.to_string());
        put("italic_font", self.italic_font.to_string());
        put("antialias", self.antialias.to_string());
        put("font_smoothing", self.font_smoothing.to_string());
        put("builtin_powerline", self.builtin_powerline.to_string());
        put("ligatures", self.ligatures.to_string());
        let shape = match self.cursor_shape {
            CursorShape::Block => "block",
            CursorShape::Bar => "bar",
            CursorShape::Underline => "underline",
        };
        put("cursor_shape", shape.into());
        put("cursor_blink", self.cursor_blink.to_string());

        put("opacity", self.opacity.to_string());
        put("blur", self.blur.to_string());
        put("blur_radius", self.blur_radius.to_string());
        put("padding", self.padding.to_string());
        put("columns", self.columns.to_string());
        put("rows", self.rows.to_string());
        put("tabs_in_titlebar", self.tabs_in_titlebar.to_string());
        put("tab_bar_always", self.tab_bar_always.to_string());
        put("tab_bar_bottom", self.tab_bar_bottom.to_string());
        put("status_bar", self.status_bar.to_string());
        put("status_bar_top", self.status_bar_top.to_string());
        put("status_bar_components", self.status_bar_components.clone());
        put("dim_inactive", self.dim_inactive.to_string());
        put("dim_amount", self.dim_amount.to_string());
        put("hotkey", self.hotkey.clone());
        put("hotkey_autohide", self.hotkey_autohide.to_string());
        put("hotkey_animate", self.hotkey_animate.to_string());
        put("hotkey_height", self.hotkey_height.to_string());
        put("hotkey_profile", self.hotkey_profile.clone());
        put("startup_arrangement", self.startup_arrangement.clone());
        put("password_manager_auth", self.password_manager_auth.to_string());
        put("scripting_api", self.scripting_api.to_string());
        put("restore_session", self.restore_session.to_string());
        put("save_command_history", self.save_command_history.to_string());
        put("instant_replay_mb", self.instant_replay_mb.to_string());
        put("undo_close_seconds", self.undo_close_seconds.to_string());
        put("ai_provider", self.ai_provider.key().to_string());
        put("ai_model", self.ai_model.clone());
        put("ai_endpoint", self.ai_endpoint.clone());
        put("ai_format", self.ai_format.key().to_string());
        put("ai_share", self.ai_share.key().to_string());
        put("ai_enabled", self.ai_enabled.to_string());
        put("ai_timeout", self.ai_timeout.to_string());
        put("ai_prompt_command", self.ai_prompt_command.clone());
        put("ai_prompt_suggest", self.ai_prompt_suggest.clone());
        put("ai_prompt_chat", self.ai_prompt_chat.clone());
        put("ai_suggest", self.ai_suggest.to_string());
        put("ai_check_safety", self.ai_check_safety.to_string());
        for (capability, permission) in ai::CAPABILITIES.iter().zip(self.ai_allow) {
            put(&format!("ai_allow_{}", capability.key()), permission.key().to_string());
        }
        put("ai_saved", self.ai_saved.len().to_string());
        for (i, saved) in self.ai_saved.iter().enumerate() {
            let n = i + 1;
            put(&format!("ai_saved.{n}.name"), saved.name.clone());
            put(&format!("ai_saved.{n}.provider"), saved.provider.key().to_string());
            put(&format!("ai_saved.{n}.model"), saved.model.clone());
            put(&format!("ai_saved.{n}.endpoint"), saved.endpoint.clone());
            put(&format!("ai_saved.{n}.format"), saved.format.key().to_string());
        }

        put("command", self.command.clone());
        let dir = match self.working_dir {
            WorkingDir::Home => "home",
            WorkingDir::Reuse => "reuse",
            WorkingDir::Custom => "custom",
        };
        put("working_dir", dir.into());
        put("custom_dir", self.custom_dir.clone());
        put("term", self.term.clone());
        put("scrollback", self.scrollback.to_string());
        put("mouse_reporting", self.mouse_reporting.to_string());
        put("alternate_scroll", self.alternate_scroll.to_string());
        put("copy_on_select", self.copy_on_select.to_string());
        put("smart_selection", self.smart_selection.to_string());
        put("open_files_with", self.open_files_with.key().to_string());
        put("open_files_command", self.open_files_command.clone());
        put("switch_rules", self.switch_rules.clone());
        let meta = match self.option_meta {
            OptionMeta::Neither => "none",
            OptionMeta::Left => "left",
            OptionMeta::Right => "right",
            OptionMeta::Both => "both",
        };
        put("option_as_meta", meta.into());
        put("visual_bell", self.visual_bell.to_string());
        put("audible_bell", self.audible_bell.to_string());
        put("shell_integration", self.shell_integration.to_string());
        put("show_marks", self.show_marks.to_string());
        put("title", self.title_format.clone());
        put("title_hide_local_host", self.title_hide_local_host.to_string());
        put("badge", self.badge.clone());
        put("badge_color", to_hex(self.badge_color));
        put("badge_opacity", self.badge_opacity.to_string());
        put("notify_finished", self.notify_finished.to_string());

        put("background", to_hex(t.bg));
        put("foreground", to_hex(t.fg));
        put("cursor", to_hex(t.cursor));
        put("cursor_text", opt_hex(t.cursor_text));
        put("selection", to_hex(t.selection));
        put("selection_text", opt_hex(t.selection_text));
        put("bold", opt_hex(t.bold));
        put("brighten_bold", t.brighten_bold.to_string());
        put("minimum_contrast", t.minimum_contrast.to_string());
        for (i, c) in t.ansi.iter().enumerate() {
            put(&format!("color{i}"), to_hex(*c));
        }
        for (info, binding) in keys::ACTIONS.iter().zip(&self.bindings) {
            put(&format!("key.{}", info.id), binding.clone());
        }
        // The count comes first so a profile can have fewer triggers than
        // the one it inherits from. Patterns and text are quoted to keep
        // their spaces.
        put("triggers", self.triggers.len().to_string());
        for (i, trigger) in self.triggers.iter().enumerate() {
            let n = i + 1;
            let action = TRIGGER_ACTIONS.iter().find(|a| a.0 == trigger.action).map_or("highlight", |a| a.1);
            put(&format!("trigger.{n}.regex"), format!("\"{}\"", trigger.regex));
            put(&format!("trigger.{n}.action"), action.to_string());
            put(&format!("trigger.{n}.text"), format!("\"{}\"", trigger.text));
            put(&format!("trigger.{n}.fg"), opt_hex(trigger.fg));
            put(&format!("trigger.{n}.bg"), opt_hex(trigger.bg));
            put(&format!("trigger.{n}.instant"), trigger.instant.to_string());
        }
        out
    }

    /// Set one setting from its config-file form. False if unrecognised.
    pub fn apply(&mut self, key: &str, value: &str) -> bool {
        fn set<T>(slot: &mut T, v: Option<T>) -> bool {
            v.map(|v| *slot = v).is_some()
        }
        fn optional(slot: &mut Option<Rgb>, value: &str) -> bool {
            if value.is_empty() || value.eq_ignore_ascii_case("none") {
                *slot = None;
                return true;
            }
            parse_hex(value).map(|c| *slot = Some(c)).is_some()
        }
        let num = || value.parse::<f32>().ok().filter(|v| v.is_finite());
        let int = || value.parse::<usize>().ok();
        let flag = || parse_bool(value);
        let theme = &mut self.theme;
        match key {
            "import_iterm2" => set(&mut self.import_iterm2, flag()),
            "font" => {
                self.font = (!value.is_empty()).then(|| value.to_string());
                true
            }
            "font_size" => set(&mut self.font_size, num()),
            "horizontal_spacing" => set(&mut self.h_spacing, num()),
            "vertical_spacing" => set(&mut self.v_spacing, num()),
            "bold_font" => set(&mut self.bold_font, flag()),
            "italic_font" => set(&mut self.italic_font, flag()),
            "antialias" => set(&mut self.antialias, flag()),
            "font_smoothing" => set(&mut self.font_smoothing, flag()),
            "builtin_powerline" => set(&mut self.builtin_powerline, flag()),
            "ligatures" => set(&mut self.ligatures, flag()),
            "cursor_shape" => set(
                &mut self.cursor_shape,
                match value {
                    "block" => Some(CursorShape::Block),
                    "bar" => Some(CursorShape::Bar),
                    "underline" => Some(CursorShape::Underline),
                    _ => None,
                },
            ),
            "cursor_blink" => set(&mut self.cursor_blink, flag()),
            "opacity" => set(&mut self.opacity, num()),
            "blur" => set(&mut self.blur, flag()),
            "blur_radius" => set(&mut self.blur_radius, num()),
            "padding" => set(&mut self.padding, num()),
            "columns" => set(&mut self.columns, int()),
            "rows" => set(&mut self.rows, int()),
            "tabs_in_titlebar" => set(&mut self.tabs_in_titlebar, flag()),
            "tab_bar_always" => set(&mut self.tab_bar_always, flag()),
            "tab_bar_bottom" => set(&mut self.tab_bar_bottom, flag()),
            "status_bar" => set(&mut self.status_bar, flag()),
            "status_bar_top" => set(&mut self.status_bar_top, flag()),
            "status_bar_components" => set(&mut self.status_bar_components, Some(value.to_string())),
            "dim_inactive" => set(&mut self.dim_inactive, flag()),
            "dim_amount" => set(&mut self.dim_amount, num()),
            "hotkey" => set(&mut self.hotkey, Some(value.to_string())),
            "hotkey_autohide" => set(&mut self.hotkey_autohide, flag()),
            "hotkey_animate" => set(&mut self.hotkey_animate, flag()),
            "hotkey_height" => set(&mut self.hotkey_height, num()),
            "hotkey_profile" => set(&mut self.hotkey_profile, Some(value.to_string())),
            "startup_arrangement" => set(&mut self.startup_arrangement, Some(value.to_string())),
            "password_manager_auth" => set(&mut self.password_manager_auth, flag()),
            "scripting_api" => set(&mut self.scripting_api, flag()),
            "restore_session" => set(&mut self.restore_session, flag()),
            "save_command_history" => set(&mut self.save_command_history, flag()),
            "instant_replay_mb" => set(&mut self.instant_replay_mb, int()),
            "undo_close_seconds" => set(&mut self.undo_close_seconds, int()),
            "ai_provider" => set(&mut self.ai_provider, ai::Provider::parse(value)),
            "ai_model" => set(&mut self.ai_model, Some(value.trim().to_string())),
            "ai_endpoint" => set(&mut self.ai_endpoint, Some(value.trim().to_string())),
            "ai_format" => set(&mut self.ai_format, ai::Format::parse(value)),
            "ai_share" => set(&mut self.ai_share, ai::Share::parse(value)),
            "ai_enabled" => set(&mut self.ai_enabled, flag()),
            "ai_timeout" => set(&mut self.ai_timeout, int()),
            "ai_prompt_command" => set(&mut self.ai_prompt_command, Some(value.to_string())),
            "ai_prompt_suggest" => set(&mut self.ai_prompt_suggest, Some(value.to_string())),
            "ai_prompt_chat" => set(&mut self.ai_prompt_chat, Some(value.to_string())),
            "ai_suggest" => set(&mut self.ai_suggest, flag()),
            "ai_check_safety" => set(&mut self.ai_check_safety, flag()),
            "ai_saved" => match int() {
                Some(count) if count <= 50 => {
                    self.ai_saved.resize(count, ai::Saved { name: String::new(), provider: ai::Provider::Claude, model: String::new(), endpoint: String::new(), format: ai::Format::OpenAi });
                    true
                }
                _ => false,
            },
            "command" => set(&mut self.command, Some(value.to_string())),
            "working_dir" => set(
                &mut self.working_dir,
                match value {
                    "home" => Some(WorkingDir::Home),
                    "reuse" => Some(WorkingDir::Reuse),
                    "custom" => Some(WorkingDir::Custom),
                    _ => None,
                },
            ),
            "custom_dir" => set(&mut self.custom_dir, Some(value.to_string())),
            "term" => set(&mut self.term, Some(value.to_string())),
            "scrollback" => set(&mut self.scrollback, int()),
            "mouse_reporting" => set(&mut self.mouse_reporting, flag()),
            "alternate_scroll" => set(&mut self.alternate_scroll, flag()),
            "copy_on_select" => set(&mut self.copy_on_select, flag()),
            "smart_selection" => set(&mut self.smart_selection, flag()),
            "open_files_with" => set(&mut self.open_files_with, Editor::parse(value)),
            "open_files_command" => set(&mut self.open_files_command, Some(value.to_string())),
            "switch_rules" => set(&mut self.switch_rules, Some(value.to_string())),
            "option_as_meta" => set(
                &mut self.option_meta,
                match value {
                    "none" => Some(OptionMeta::Neither),
                    "left" => Some(OptionMeta::Left),
                    "right" => Some(OptionMeta::Right),
                    "both" => Some(OptionMeta::Both),
                    _ => None,
                },
            ),
            "visual_bell" => set(&mut self.visual_bell, flag()),
            "audible_bell" => set(&mut self.audible_bell, flag()),
            "shell_integration" => set(&mut self.shell_integration, flag()),
            "show_marks" => set(&mut self.show_marks, flag()),
            "title" => set(&mut self.title_format, Some(value.to_string())),
            "title_hide_local_host" => set(&mut self.title_hide_local_host, flag()),
            "badge" => set(&mut self.badge, Some(value.to_string())),
            "badge_color" => set(&mut self.badge_color, parse_hex(value)),
            "badge_opacity" => set(&mut self.badge_opacity, num().map(|v| v.clamp(0.0, 1.0))),
            "notify_finished" => set(&mut self.notify_finished, flag()),
            "background" => set(&mut theme.bg, parse_hex(value)),
            "foreground" => set(&mut theme.fg, parse_hex(value)),
            "cursor" => set(&mut theme.cursor, parse_hex(value)),
            "selection" => set(&mut theme.selection, parse_hex(value)),
            "cursor_text" => optional(&mut theme.cursor_text, value),
            "selection_text" => optional(&mut theme.selection_text, value),
            "bold" => optional(&mut theme.bold, value),
            "brighten_bold" => set(&mut theme.brighten_bold, flag()),
            "minimum_contrast" => set(&mut theme.minimum_contrast, num()),
            "triggers" => match int() {
                Some(count) if count <= MAX_TRIGGERS => {
                    self.triggers.resize(count, Trigger::default());
                    true
                }
                _ => false,
            },
            _ => {
                if let Some((n, field)) = key.strip_prefix("trigger.").and_then(|k| k.split_once('.')) {
                    let Some(n) = n.parse::<usize>().ok().filter(|n| (1..=MAX_TRIGGERS).contains(n)) else {
                        return false;
                    };
                    if self.triggers.len() < n {
                        self.triggers.resize(n, Trigger::default());
                    }
                    let trigger = &mut self.triggers[n - 1];
                    // One pair of quotes protects leading and trailing spaces.
                    let unquoted = value
                        .strip_prefix('"')
                        .and_then(|v| v.strip_suffix('"'))
                        .unwrap_or(value)
                        .to_string();
                    return match field {
                        "regex" => set(&mut trigger.regex, Some(unquoted)),
                        "text" => set(&mut trigger.text, Some(unquoted)),
                        "action" => set(
                            &mut trigger.action,
                            TRIGGER_ACTIONS.iter().find(|a| a.1 == value).map(|a| a.0),
                        ),
                        "fg" => optional(&mut trigger.fg, value),
                        "bg" => optional(&mut trigger.bg, value),
                        "instant" => set(&mut trigger.instant, flag()),
                        _ => false,
                    };
                }
                if let Some(n) = key.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()) {
                    return n < 16 && set(&mut theme.ansi[n], parse_hex(value));
                }
                if let Some(name) = key.strip_prefix("ai_allow_") {
                    let Some(capability) = ai::CAPABILITIES.iter().find(|c| c.key() == name) else { return false };
                    return set(&mut self.ai_allow[capability.index()], ai::Permission::parse(value));
                }
                if let Some((n, field)) = key.strip_prefix("ai_saved.").and_then(|k| k.split_once('.')) {
                    let Some(n) = n.parse::<usize>().ok().filter(|n| (1..=50).contains(n)) else { return false };
                    if self.ai_saved.len() < n {
                        self.ai_saved.resize(n, ai::Saved { name: String::new(), provider: ai::Provider::Claude, model: String::new(), endpoint: String::new(), format: ai::Format::OpenAi });
                    }
                    let saved = &mut self.ai_saved[n - 1];
                    return match field {
                        "name" => set(&mut saved.name, Some(value.trim().to_string())),
                        "provider" => set(&mut saved.provider, ai::Provider::parse(value)),
                        "model" => set(&mut saved.model, Some(value.trim().to_string())),
                        "endpoint" => set(&mut saved.endpoint, Some(value.trim().to_string())),
                        "format" => set(&mut saved.format, ai::Format::parse(value)),
                        _ => false,
                    };
                }
                if let Some(id) = key.strip_prefix("key.") {
                    if let Some(i) = keys::ACTIONS.iter().position(|a| a.id == id) {
                        self.bindings[i] = value.to_string();
                        return true;
                    }
                }
                false
            }
        }
    }

    /// Adopt font, colours and behaviour from iTerm2's default profile.
    pub fn import_iterm2(&mut self) -> bool {
        let Some((profiles, default)) = iterm2_profiles() else { return false };
        apply_iterm2(self, &profiles[default]);
        true
    }
}

/// iTerm2's profiles and the index of its default one.
fn iterm2_profiles() -> Option<(Vec<plist::Dictionary>, usize)> {
    let path = home()?.join("Library/Preferences/com.googlecode.iterm2.plist");
    let root = plist::Value::from_file(path).ok()?;
    let root = root.as_dictionary()?;
    let guid = root.get("Default Bookmark Guid").and_then(|v| v.as_string());
    let profiles: Vec<plist::Dictionary> = root
        .get("New Bookmarks")?
        .as_array()?
        .iter()
        .filter_map(|p| p.as_dictionary().cloned())
        .collect();
    let default = profiles
        .iter()
        .position(|p| p.get("Guid").and_then(|g| g.as_string()) == guid)
        .unwrap_or(0);
    (!profiles.is_empty()).then_some((profiles, default))
}

/// Every iTerm2 profile as a store, with iTerm2's default profile first.
fn iterm2_store() -> Option<Store> {
    let (mut profiles, default) = iterm2_profiles()?;
    profiles.swap(0, default);
    let mut store = Store { profiles: Vec::new(), default: 0 };
    for (id, theirs) in profiles.iter().enumerate() {
        let mut config = Config { id: id as u32, ..Config::default() };
        apply_iterm2(&mut config, theirs);
        if let Some(name) = theirs.get("Name").and_then(|v| v.as_string()) {
            config.name = name.to_string();
        }
        store.profiles.push(config);
    }
    store.sanitize(0);
    Some(store)
}

fn apply_iterm2(config: &mut Config, profile: &plist::Dictionary) {
    let number = |v: &plist::Value| -> Option<f64> {
        v.as_real()
            .or_else(|| v.as_signed_integer().map(|i| i as f64))
            .or_else(|| v.as_boolean().map(|b| b as u8 as f64))
    };
    let real = |key: &str| profile.get(key).and_then(number);
    let flag = |key: &str| real(key).map(|v| v != 0.0);
    let text = |key: &str| profile.get(key).and_then(|v| v.as_string());
    let colour = |key: &str| -> Option<Rgb> {
        let c = profile.get(key)?.as_dictionary()?;
        let part = |k: &str| -> Option<u8> {
            Some((number(c.get(k)?)?.clamp(0.0, 1.0) * 255.0).round() as u8)
        };
        Some([part("Red Component")?, part("Green Component")?, part("Blue Component")?])
    };

    // "Normal Font" is "<PostScript name> <size>".
    if let Some((name, size)) = text("Normal Font").and_then(|f| f.rsplit_once(' ')) {
        config.font = Some(name.to_string());
        if let Ok(size) = size.parse::<f32>() {
            config.font_size = size;
        }
    }
    let set_f32 = |slot: &mut f32, v: Option<f64>| {
        if let Some(v) = v {
            *slot = v as f32;
        }
    };
    let set_bool = |slot: &mut bool, v: Option<bool>| {
        if let Some(v) = v {
            *slot = v;
        }
    };
    set_f32(&mut config.h_spacing, real("Horizontal Spacing"));
    set_f32(&mut config.v_spacing, real("Vertical Spacing"));
    set_bool(&mut config.bold_font, flag("Use Bold Font"));
    set_bool(&mut config.italic_font, flag("Use Italic Font"));
    set_bool(&mut config.antialias, flag("ASCII Anti Aliased"));
    set_bool(&mut config.cursor_blink, flag("Blinking Cursor"));
    config.cursor_shape = match real("Cursor Type").map(|v| v as i64) {
        Some(0) => CursorShape::Underline,
        Some(1) => CursorShape::Bar,
        _ => CursorShape::Block,
    };

    if let Some(transparency) = real("Transparency") {
        config.opacity = 1.0 - transparency as f32;
    }
    set_bool(&mut config.blur, flag("Blur"));
    set_f32(&mut config.blur_radius, real("Blur Radius"));
    if let (Some(c), Some(r)) = (real("Columns"), real("Rows")) {
        config.columns = c as usize;
        config.rows = r as usize;
    }

    if let Some(term) = text("Terminal Type") {
        config.term = term.to_string();
    }
    if text("Custom Command") == Some("Yes") {
        if let Some(command) = text("Command") {
            config.command = command.to_string();
        }
    }
    match text("Custom Directory") {
        Some("Yes") => {
            config.working_dir = WorkingDir::Custom;
            config.custom_dir = text("Working Directory").unwrap_or_default().to_string();
        }
        Some("Recycle") => config.working_dir = WorkingDir::Reuse,
        Some("No") => config.working_dir = WorkingDir::Home,
        _ => {}
    }
    if flag("Unlimited Scrollback") == Some(true) {
        config.scrollback = 1_000_000;
    } else if let Some(lines) = real("Scrollback Lines") {
        config.scrollback = lines.max(0.0) as usize;
    }
    set_bool(&mut config.mouse_reporting, flag("Mouse Reporting"));
    set_bool(&mut config.visual_bell, flag("Visual Bell"));
    if let Some(silent) = flag("Silence Bell") {
        config.audible_bell = !silent;
    }
    // 0 = Normal, 1 = Meta, 2 = Esc+.
    let meta = |key: &str| real(key).map(|v| v != 0.0);
    if let (Some(left), Some(right)) = (meta("Option Key Sends"), meta("Right Option Key Sends")) {
        config.option_meta = match (left, right) {
            (true, true) => OptionMeta::Both,
            (true, false) => OptionMeta::Left,
            (false, true) => OptionMeta::Right,
            (false, false) => OptionMeta::Neither,
        };
    }

    let theme = &mut config.theme;
    let set = |slot: &mut Rgb, key: &str| {
        if let Some(c) = colour(key) {
            *slot = c;
        }
    };
    set(&mut theme.bg, "Background Color");
    set(&mut theme.fg, "Foreground Color");
    set(&mut theme.cursor, "Cursor Color");
    set(&mut theme.selection, "Selection Color");
    for (i, slot) in theme.ansi.iter_mut().enumerate() {
        set(slot, &format!("Ansi {i} Color"));
    }
    theme.cursor_text = colour("Cursor Text Color");
    theme.selection_text = colour("Selected Text Color");
    // Older profiles only have "Use Bright Bold", which implied both.
    let legacy = flag("Use Bright Bold").unwrap_or(false);
    theme.bold = flag("Use Bold Color").unwrap_or(legacy).then(|| colour("Bold Color")).flatten();
    theme.brighten_bold = flag("Brighten Bold Text").unwrap_or(legacy);
    set_f32(&mut theme.minimum_contrast, real("Minimum Contrast"));
    config.sanitize();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_entries() {
        let entries = parse_entries(
            "# comment\nfont = Berkeley Mono  # trailing\nbackground = #1b2031\ncolor4=7ba2f3\n\nbad line\n",
        );
        assert_eq!(entries.len(), 3);
        let mut config = Config::default();
        for (k, v) in &entries {
            assert!(config.apply(k, v), "{k}");
        }
        assert_eq!(config.font.as_deref(), Some("Berkeley Mono"));
        assert_eq!(config.theme.bg, [0x1b, 0x20, 0x31]);
        assert_eq!(config.theme.ansi[4], [0x7b, 0xa2, 0xf3]);
        // Quotes around a whole value are dropped; quotes inside one stay.
        let quoted = parse_entries("font = \"Fira Code\"\ncommand = sh -c \"echo hi; exec zsh\"\n");
        assert_eq!(quoted[0].1, "Fira Code");
        assert_eq!(quoted[1].1, "sh -c \"echo hi; exec zsh\"");
        assert!(!config.apply("color99", "#000000"));
        assert!(!config.apply("background", "nope"));
    }

    #[test]
    fn every_setting_round_trips() {
        let mut original = Config::default();
        original.font = Some("Berkeley Mono".into());
        original.font_size = 12.0;
        original.opacity = 0.9;
        original.blur = true;
        original.cursor_shape = CursorShape::Bar;
        original.working_dir = WorkingDir::Custom;
        original.custom_dir = "/tmp/some dir".into();
        original.option_meta = OptionMeta::Left;
        original.command = "/bin/zsh -l".into();
        original.shell_integration = false;
        original.hotkey = "alt+space".into();
        original.hotkey_autohide = false;
        original.hotkey_animate = false;
        original.hotkey_height = 60.0;
        original.hotkey_profile = "Quake".into();
        original.ligatures = false;
        original.show_marks = false;
        original.badge = "\\(session.hostname) # \"x\"".into();
        original.title_format = "\\(session.dirName) \\(session.jobName)".into();
        original.title_hide_local_host = false;
        original.badge_color = [1, 2, 3];
        original.badge_opacity = 0.25;
        original.notify_finished = true;
        original.theme = crate::theme::presets().remove(2).1;
        original.theme.bold = Some([1, 2, 3]);
        original.theme.minimum_contrast = 0.25;
        original.bindings[0] = "cmd+shift+t ctrl+t".into();
        original.triggers = vec![
            Trigger { regex: r#"^error: "(.*)" #\d+ $"#.into(), ..Trigger::default() },
            Trigger {
                regex: " [Pp]assword: ".into(),
                action: TriggerAction::SendText,
                text: "  hunter2\\n ".into(),
                fg: None,
                bg: None,
                instant: true,
            },
        ];

        let mut restored = Config::default();
        for (key, value) in original.entries() {
            assert!(restored.apply(&key, &value), "{key} = {value}");
        }
        assert_eq!(restored, original);
    }

    #[test]
    fn profiles_round_trip_and_inherit() {
        let text = "import_iterm2 = false\nfont_size = 15\ntab_bar_always = true\ndefault_profile = prod\n\n\
                    [profile Prod]\nbackground = #300000\ncommand = ssh prod\ntab_bar_always = false\n\n\
                    [profile Big Text]\nfont_size = 20\n";
        let store = Store::parse(text, false);
        let names: Vec<&str> = store.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Default", "Prod", "Big Text"]);
        assert_eq!(store.default, 1);
        // Sections start from the first profile and change what they list.
        let prod = &store.profiles[1];
        assert_eq!((prod.font_size, prod.theme.bg, prod.command.as_str()), (15.0, [0x30, 0, 0], "ssh prod"));
        assert_eq!(store.profiles[2].font_size, 20.0);
        assert_eq!(store.profiles[2].theme.bg, store.profiles[0].theme.bg);
        // Shared settings come from the top of the file only.
        assert!(store.profiles.iter().all(|p| p.tab_bar_always));
        // Ids are distinct, and a missing one falls back to the default.
        assert_eq!(store.get(store.profiles[2].id).name, "Big Text");
        assert_eq!(store.get(999).name, "Prod");

        assert_eq!(Store::parse(&store.to_text(), false), store);
        assert_eq!(Store::parse_json(&store.to_json(), false).unwrap(), store);

        // Duplicate and unusable names are repaired.
        let mut messy = store.clone();
        messy.profiles[2].name = "prod".into();
        messy.profiles[0].name = " [x] ".into();
        messy.default = 9;
        messy.sanitize(0);
        let names: Vec<&str> = messy.profiles.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["x", "Prod", "prod 2"]);
        assert_eq!(messy.default, 2);

        // Triggers survive the file with their spaces, quotes and hashes,
        // and a profile can drop the ones it would inherit.
        let mut with_triggers = store.clone();
        with_triggers.profiles[0].triggers = vec![
            Trigger { regex: r#" "quoted" #1 = x "#.into(), text: "\"".into(), ..Trigger::default() },
            Trigger { regex: "b".into(), action: TriggerAction::Run, text: "say # hi".into(), ..Trigger::default() },
        ];
        with_triggers.profiles[1].triggers = vec![Trigger { regex: "only".into(), ..Trigger::default() }];
        let reread = Store::parse(&with_triggers.to_text(), false);
        assert_eq!(reread, with_triggers);
        assert_eq!(Store::parse_json(&with_triggers.to_json(), false).unwrap(), with_triggers);
        assert_eq!(reread.profiles[2].triggers.len(), 0);
        // A hand-written section inherits the first profile's triggers.
        let inherited = Store::parse("trigger.1.regex = x\n[profile P]\nfont_size = 9\n", false);
        assert_eq!(inherited.profiles[1].triggers.len(), 1);

        // A file from before profiles existed is one profile.
        let old = Store::parse("font_size = 11\nkey.new_tab = cmd+y\n", false);
        assert_eq!((old.profiles.len(), old.profiles[0].font_size), (1, 11.0));
        assert_eq!(old.profiles[0].bindings[keys::ACTIONS.iter().position(|a| a.id == "new_tab").unwrap()], "cmd+y");
    }

    #[test]
    fn json_config() {
        // Every setting of a busy profile survives the JSON file.
        let mut busy = Config::default();
        busy.font = Some("Berkeley Mono".into());
        busy.font_size = 12.5;
        busy.opacity = 0.9;
        busy.badge = "\\(session.hostname) \"x\" # y".into();
        busy.command = "ssh -t prod 'tmux attach'".into();
        busy.theme.bold = Some([1, 2, 3]);
        busy.bindings[0] = "cmd+shift+t ctrl+t".into();
        busy.ai_provider = crate::ai::Provider::Claude;
        // (Saving turns importing from iTerm2 off: the file is the truth.)
        busy.import_iterm2 = false;
        busy.triggers = vec![Trigger { regex: " lead and trail ".into(), fg: Some([9, 9, 9]), bg: None, instant: true, ..Trigger::default() }];
        let store = Store { profiles: vec![busy.clone(), Config { name: "Other".into(), id: 1, font_size: 20.0, ..busy.clone() }], default: 1 };
        let text = store.to_json();
        assert_eq!(Store::parse_json(&text, false).unwrap(), store);

        // It reads as JSON should: typed values, grouped keys and colours.
        let root: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(root["default_profile"], "Other");
        assert_eq!(root["shared"]["import_iterm2"], false);
        assert_eq!(root["shared"]["ai_provider"], "claude");
        assert_eq!(root["shared"]["keys"]["new_window"], "cmd+shift+t ctrl+t");
        let first = &root["profiles"][0];
        assert_eq!((first["name"].as_str(), first["font_size"].as_f64(), first["opacity"].as_f64()), (Some("Default"), Some(12.5), Some(0.9)));
        assert_eq!(first["scrollback"], 10_000);
        assert_eq!(first["blur"], false);
        assert_eq!(first["ansi"].as_array().unwrap().len(), 16);
        assert_eq!(first["triggers"][0]["regex"], " lead and trail ");
        assert_eq!(first["triggers"][0]["bg"], Value::Null);
        assert!(first.get("keys").is_none() && first.get("import_iterm2").is_none());
        // Only the first profile carries the shared settings.
        assert!(root["profiles"][1].get("tab_bar_always").is_none());

        // A short hand-written file: the rest are defaults; later profiles
        // start from the first; settings in the wrong place are ignored.
        let hand = r##"{
            "shared": {"tab_bar_always": true, "keys": {"new_tab": "cmd+y"}},
            "profiles": [
                {"name": "Main", "font_size": 14, "ansi": ["#010101"]},
                {"name": "Prod", "background": "#300000", "tab_bar_always": false, "triggers": [{"regex": "error", "action": "highlight"}]}
            ],
            "default_profile": "prod",
            "colour": "nope"
        }"##;
        let store = Store::parse_json(hand, false).unwrap();
        assert_eq!(store.default, 1);
        let (main, prod) = (&store.profiles[0], &store.profiles[1]);
        assert_eq!((main.name.as_str(), main.font_size, main.theme.ansi[0]), ("Main", 14.0, [1, 1, 1]));
        assert_eq!((prod.font_size, prod.theme.bg, prod.triggers.len()), (14.0, [0x30, 0, 0], 1));
        assert!(store.profiles.iter().all(|p| p.tab_bar_always));
        assert_eq!(main.bindings[keys::ACTIONS.iter().position(|a| a.id == "new_tab").unwrap()], "cmd+y");

        // Broken JSON is an error, not a silently empty config.
        assert!(Store::parse_json("{\"shared\": {", false).is_err());
        assert!(Store::parse_json("[1, 2]", false).is_err());
        assert!(looks_like_json("  \n{}") && !looks_like_json("font_size = 12"));
    }
}
