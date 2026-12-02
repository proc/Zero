//! Ask AI (Cmd+Y): describe what you want to do next and a model suggests
//! the command, which is typed at the prompt for you to read, change and
//! run yourself. Nothing it suggests is ever run by Zero.
//!
//! It talks to Claude (the Anthropic API), ChatGPT (the OpenAI API), Gemini
//! (the Google AI API) or an endpoint of your own that speaks the OpenAI or
//! Anthropic request format (Ollama, LM Studio, a company proxy...). API
//! keys are kept in the macOS Keychain, never in the config file.

use std::time::Duration;

use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Off,
    Claude,
    OpenAi,
    Gemini,
    Custom,
}

pub const PROVIDERS: &[Provider] = &[Provider::Off, Provider::Claude, Provider::OpenAi, Provider::Gemini, Provider::Custom];

impl Provider {
    pub fn key(self) -> &'static str {
        match self {
            Provider::Off => "off",
            Provider::Claude => "claude",
            Provider::OpenAi => "openai",
            Provider::Gemini => "gemini",
            Provider::Custom => "custom",
        }
    }

    pub fn parse(value: &str) -> Option<Provider> {
        PROVIDERS.iter().copied().find(|p| p.key() == value.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Provider::Off => "Off",
            Provider::Claude => "Claude (Anthropic)",
            Provider::OpenAi => "ChatGPT (OpenAI)",
            Provider::Gemini => "Gemini (Google)",
            Provider::Custom => "Custom endpoint",
        }
    }

    /// What to call it in "Asking …".
    pub fn short(self) -> &'static str {
        match self {
            Provider::Off => "nobody",
            Provider::Claude => "Claude",
            Provider::OpenAi => "ChatGPT",
            Provider::Gemini => "Gemini",
            Provider::Custom => "the endpoint",
        }
    }

    /// The model used when none is set.
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::Claude => "claude-opus-5-5",
            Provider::OpenAi => "gpt-5",
            Provider::Gemini => "gemini-2.5-flash",
            Provider::Off | Provider::Custom => "",
        }
    }

    /// The environment variable a key can also come from.
    pub fn env_key(self) -> Option<&'static str> {
        match self {
            Provider::Claude => Some("ANTHROPIC_API_KEY"),
            Provider::OpenAi => Some("OPENAI_API_KEY"),
            Provider::Gemini => Some("GEMINI_API_KEY"),
            Provider::Off | Provider::Custom => None,
        }
    }
}

/// The request format a custom endpoint speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    OpenAi,
    Anthropic,
}

impl Format {
    pub fn key(self) -> &'static str {
        match self {
            Format::OpenAi => "openai",
            Format::Anthropic => "anthropic",
        }
    }

    pub fn parse(value: &str) -> Option<Format> {
        [Format::OpenAi, Format::Anthropic].into_iter().find(|f| f.key() == value.trim())
    }
}

/// What is sent along with the request, besides the OS and shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    /// Only what was asked.
    Nothing,
    /// The session's directory and the last command with how it ended.
    Directory,
    /// That and the last lines on screen.
    Screen,
}

impl Share {
    pub fn key(self) -> &'static str {
        match self {
            Share::Nothing => "none",
            Share::Directory => "directory",
            Share::Screen => "screen",
        }
    }

    pub fn parse(value: &str) -> Option<Share> {
        [Share::Nothing, Share::Directory, Share::Screen].into_iter().find(|s| s.key() == value.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Share::Nothing => "Only what I ask, and the OS and shell",
            Share::Directory => "Also the directory and the last command",
            Share::Screen => "Also the last 40 lines on screen",
        }
    }
}

/// What a chat's tools may do without asking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Ask,
    Allow,
    Never,
}

impl Permission {
    pub fn key(self) -> &'static str {
        match self {
            Permission::Ask => "ask",
            Permission::Allow => "allow",
            Permission::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Permission> {
        [Permission::Ask, Permission::Allow, Permission::Never].into_iter().find(|p| p.key() == value.trim())
    }

    pub fn label(self) -> &'static str {
        match self {
            Permission::Ask => "Ask Each Time",
            Permission::Allow => "Always Allow",
            Permission::Never => "Never Allow",
        }
    }
}

/// What a chat can do, each under its own permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    CheckState,
    RunCommands,
    ControlTerminal,
    ViewContents,
    ViewManpages,
    WriteClipboard,
    WriteFiles,
    OpenBrowser,
}

pub const CAPABILITIES: [Capability; 8] = [
    Capability::CheckState,
    Capability::RunCommands,
    Capability::ControlTerminal,
    Capability::ViewContents,
    Capability::ViewManpages,
    Capability::WriteClipboard,
    Capability::WriteFiles,
    Capability::OpenBrowser,
];

impl Capability {
    pub fn index(self) -> usize {
        CAPABILITIES.iter().position(|c| *c == self).unwrap()
    }

    /// Its config key, after `ai_allow_`.
    pub fn key(self) -> &'static str {
        match self {
            Capability::CheckState => "terminal_state",
            Capability::RunCommands => "run_commands",
            Capability::ControlTerminal => "control_terminal",
            Capability::ViewContents => "view_contents",
            Capability::ViewManpages => "view_manpages",
            Capability::WriteClipboard => "write_clipboard",
            Capability::WriteFiles => "write_files",
            Capability::OpenBrowser => "open_browser",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Capability::CheckState => "Check terminal state",
            Capability::RunCommands => "Run commands",
            Capability::ControlTerminal => "Control the terminal",
            Capability::ViewContents => "View contents",
            Capability::ViewManpages => "View manpages",
            Capability::WriteClipboard => "Write to the clipboard",
            Capability::WriteFiles => "Write to the filesystem",
            Capability::OpenBrowser => "Open the web browser",
        }
    }

    pub fn explain(self) -> &'static str {
        match self {
            Capability::CheckState => "The directory, shell, running program, last command and its exit status.",
            Capability::RunCommands => "Run a command apart from your session and read its output.",
            Capability::ControlTerminal => "Type into your session, and press Return.",
            Capability::ViewContents => "Read what is on screen and in the scrollback.",
            Capability::ViewManpages => "Read manual pages.",
            Capability::WriteClipboard => "Put text on the clipboard.",
            Capability::WriteFiles => "Create or change files.",
            Capability::OpenBrowser => "Open web pages in your browser.",
        }
    }
}

/// The editable prompts, each a template: `\(shell)`, `\(uname)`,
/// `\(cwd)`, `\(ai.prompt)` (what was asked) and `\(line)` (the command
/// line being typed) are filled in.
pub const DEFAULT_COMMAND_PROMPT: &str = "Return one command for \\(shell) on \\(uname) that does what I describe. \
Reply in exactly this form and nothing else:\n\
COMMAND: <the command, on a single line>\n\
WHY: <one short sentence on what it does>\n\
Join steps with && when more than one is needed. Never use markdown. If it cannot be done, reply with \
COMMAND: followed by nothing and say why after WHY:.\n\n\
It must do this: \\(ai.prompt)";

pub const DEFAULT_SUGGEST_PROMPT: &str = "Complete this command line for \\(shell) on \\(uname). Reply with only the \
whole command line, completed, on one line: no commentary, no markdown. If there is no likely completion, reply \
with nothing.\n\nCommand line so far: \\(line)";

pub const DEFAULT_CHAT_PROMPT: &str = "You are an assistant inside Zero, a terminal app, on \\(uname) with \\(shell). \
Help with the user's work in their terminal session. Use the tools to look at the session and to act when that \
helps; the user approves what they do and may refuse. Keep answers short, in plain text; put commands on lines of \
their own.";

/// Fill a prompt template's variables.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in vars {
        out = out.replace(&format!("\\({name})"), value);
    }
    out
}

/// A model saved under a name, to switch between quickly.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub name: String,
    pub provider: Provider,
    pub model: String,
    pub endpoint: String,
    pub format: Format,
}

/// The shared settings, as the config holds them.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Consent: nothing is ever sent while this is off.
    pub enabled: bool,
    pub provider: Provider,
    pub model: String,
    pub endpoint: String,
    pub format: Format,
    pub share: Share,
    /// Longest wait for an answer.
    pub timeout: Duration,
    pub command_prompt: String,
    pub suggest_prompt: String,
    pub chat_prompt: String,
    /// Suggest the rest of the command line while typing at a prompt.
    pub suggest: bool,
    /// Ask the model whether a command is safe before a chat runs it.
    pub check_safety: bool,
    /// Each capability's default permission for new chats.
    pub permissions: [Permission; 8],
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            enabled: false,
            provider: Provider::Off,
            model: String::new(),
            endpoint: String::new(),
            format: Format::OpenAi,
            share: Share::Nothing,
            timeout: Duration::from_secs(120),
            command_prompt: String::new(),
            suggest_prompt: String::new(),
            chat_prompt: String::new(),
            suggest: false,
            check_safety: false,
            permissions: [Permission::Ask; 8],
        }
    }
}

impl Settings {
    /// Why nothing can be asked, if so.
    pub fn unavailable(&self) -> Option<&'static str> {
        if !self.enabled {
            Some("AI features are off: turn them on in Settings \u{2192} AI.")
        } else if self.provider == Provider::Off {
            Some("Choose who to ask in Settings \u{2192} AI.")
        } else {
            None
        }
    }

    fn template<'a>(custom: &'a str, default: &'a str) -> &'a str {
        if custom.trim().is_empty() { default } else { custom }
    }

    pub fn command_template(&self) -> &str {
        Settings::template(&self.command_prompt, DEFAULT_COMMAND_PROMPT)
    }

    pub fn suggest_template(&self) -> &str {
        Settings::template(&self.suggest_prompt, DEFAULT_SUGGEST_PROMPT)
    }

    pub fn chat_template(&self) -> &str {
        Settings::template(&self.chat_prompt, DEFAULT_CHAT_PROMPT)
    }

    pub fn model(&self) -> String {
        let model = self.model.trim();
        if model.is_empty() { self.provider.default_model().to_string() } else { model.to_string() }
    }
}

/// About the session, as much as the settings allow.
#[derive(Clone, Debug, Default)]
pub struct Context {
    pub shell: String,
    pub os: String,
    pub dir: Option<String>,
    pub last: Option<(String, Option<i32>)>,
    pub screen: Option<String>,
}

/// A suggested command and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub command: String,
    pub why: String,
}

/// The block about the session added to a prompt: only what the settings
/// allow to be shared.
pub fn context_block(ctx: &Context) -> String {
    let mut out = String::new();
    if let Some(dir) = &ctx.dir {
        out.push_str(&format!("Current directory: {dir}\n"));
    }
    if let Some((command, exit)) = &ctx.last {
        let how = match exit {
            Some(0) => "succeeded".to_string(),
            Some(code) => format!("failed with exit status {code}"),
            None => "finished".to_string(),
        };
        out.push_str(&format!("Last command: {command} ({how})\n"));
    }
    if let Some(screen) = &ctx.screen {
        out.push_str(&format!("The terminal shows:\n<screen>\n{screen}\n</screen>\n"));
    }
    out
}

fn vars<'a>(ctx: &'a Context, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut vars = vec![("shell", ctx.shell.as_str()), ("uname", ctx.os.as_str()), ("cwd", ctx.dir.as_deref().unwrap_or(""))];
    vars.extend_from_slice(extra);
    vars
}

fn with_context(text: String, ctx: &Context) -> String {
    let block = context_block(ctx);
    if block.is_empty() { text } else { format!("{text}\n\n{block}") }
}

/// What Ask AI sends: the command prompt, filled in, and the context.
pub fn command_message(settings: &Settings, ask: &str, ctx: &Context) -> String {
    with_context(fill(settings.command_template(), &vars(ctx, &[("ai.prompt", ask.trim())])), ctx)
}

/// What an automatic suggestion sends.
pub fn suggest_message(settings: &Settings, line: &str, ctx: &Context) -> String {
    with_context(fill(settings.suggest_template(), &vars(ctx, &[("line", line)])), ctx)
}

/// A chat's system prompt.
pub fn chat_system(settings: &Settings, ctx: &Context) -> String {
    fill(settings.chat_template(), &vars(ctx, &[("ai.prompt", "")]))
}

/// What the safety check sends about a command.
pub fn safety_message(command: &str, ctx: &Context) -> String {
    with_context(
        format!(
            "An assistant wants to run this command in my {} session on {}:\n\n{command}\n\n\
             Could it destroy or leak data, change the system, or do anything I would not expect? \
             Reply with SAFE or UNSAFE, a colon, and one short reason.",
            ctx.shell, ctx.os
        ),
        ctx,
    )
}

/// The verdict of a safety check: whether it was judged safe, and why.
pub fn safety_verdict(text: &str) -> (bool, String) {
    let text = text.trim().trim_start_matches(['*', '`']);
    let upper = text.to_uppercase();
    let reason = text.split_once(':').map_or(text, |(_, r)| r).trim().chars().filter(|c| !c.is_control()).take(300).collect();
    // Anything but a clear SAFE counts as unsafe.
    (upper.starts_with("SAFE"), reason)
}

/// Which API a request goes to, and so how to read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The Anthropic Messages API; `native` when it is Anthropic's own.
    Anthropic { native: bool },
    OpenAi,
    Gemini,
}

pub fn kind(settings: &Settings) -> Kind {
    match (settings.provider, settings.format) {
        (Provider::Claude, _) => Kind::Anthropic { native: settings.endpoint.trim().is_empty() },
        (Provider::Gemini, _) => Kind::Gemini,
        (Provider::Custom, Format::Anthropic) => Kind::Anthropic { native: false },
        _ => Kind::OpenAi,
    }
}

/// A user's message, in the provider's own form.
pub fn user_turn(kind: Kind, text: &str) -> Value {
    match kind {
        Kind::Gemini => json!({"role": "user", "parts": [{"text": text}]}),
        _ => json!({"role": "user", "content": text}),
    }
}

/// A tool a chat offers the model.
#[derive(Clone, Debug)]
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

/// An HTTP request, ready to send. (Its `Debug` leaves out header values.)
#[derive(Clone)]
pub struct Request {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
    pub kind: Kind,
    pub timeout: Duration,
}

impl std::fmt::Debug for Request {
    /// Header names only: their values may hold the key.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("Request").field("url", &self.url).field("headers", &names).field("body", &self.body).finish()
    }
}

/// Models that take the Anthropic API's server-side fallback on a refusal.
const FALLBACK_MODELS: &[&str] = &["claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-5", "claude-opus-5", "claude-sonnet-5-5"];

/// A request for the next turn of `messages` (in the provider's form),
/// offering `tools`. `quick` asks for little thinking, for short answers.
pub fn build(settings: &Settings, key: Option<&str>, system: &str, messages: &[Value], tools: &[Tool], quick: bool) -> Result<Request, String> {
    if let Some(why) = settings.unavailable() {
        return Err(why.to_string());
    }
    let model = settings.model();
    let endpoint = settings.endpoint.trim();
    let kind = kind(settings);
    let key = key.map(str::to_string).filter(|k| !k.trim().is_empty());
    if key.is_none() && settings.provider != Provider::Custom {
        return Err(format!("No API key for {}: add one in Settings \u{2192} AI.", settings.provider.short()));
    }
    if settings.provider == Provider::Custom && endpoint.is_empty() {
        return Err("Set the endpoint's URL in Settings \u{2192} AI.".into());
    }
    if model.is_empty() {
        return Err("Set the model to ask in Settings \u{2192} AI.".into());
    }
    let url = request_url(settings)?;
    let mut headers = vec![("content-type".to_string(), "application/json".to_string())];
    headers.extend(auth_headers(kind, key.as_deref()));
    let body = match kind {
        Kind::Anthropic { native } => {
            let mut body = json!({"model": model, "max_tokens": 16000, "system": system, "messages": messages});
            if !tools.is_empty() {
                body["tools"] = tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect();
            }
            if native {
                if quick {
                    body["output_config"] = json!({"effort": "low"});
                }
                if FALLBACK_MODELS.contains(&model.as_str()) {
                    headers.push(("anthropic-beta".to_string(), "server-side-fallback-2026-07-01".to_string()));
                    body["fallbacks"] = json!("default");
                }
            }
            body
        }
        Kind::OpenAi => {
            let mut all = vec![json!({"role": "system", "content": system})];
            all.extend(messages.iter().cloned());
            let mut body = json!({"model": model, "messages": all});
            if !tools.is_empty() {
                body["tools"] = tools
                    .iter()
                    .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}}))
                    .collect();
            }
            body
        }
        Kind::Gemini => {
            let mut body = json!({"systemInstruction": {"parts": [{"text": system}]}, "contents": messages});
            if !tools.is_empty() {
                let declarations: Vec<Value> =
                    tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parameters": t.schema})).collect();
                body["tools"] = json!([{"functionDeclarations": declarations}]);
            }
            body
        }
    };
    Ok(Request { url, headers, body, kind, timeout: settings.timeout })
}

/// The headers that say who is asking, in each API's own way.
fn auth_headers(kind: Kind, key: Option<&str>) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    if let Kind::Anthropic { .. } = kind {
        headers.push(("anthropic-version".to_string(), "2026-10-21".to_string()));
    }
    if let Some(key) = key.filter(|k| !k.trim().is_empty()) {
        headers.push(match kind {
            Kind::Anthropic { .. } => ("x-api-key".to_string(), key.to_string()),
            Kind::OpenAi => ("authorization".to_string(), format!("Bearer {key}")),
            Kind::Gemini => ("x-goog-api-key".to_string(), key.to_string()),
        });
    }
    headers
}

// ---- models ----------------------------------------------------------------

/// A model the provider offers.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    /// Its name for people, when the provider gives one.
    pub name: String,
}

/// Where the provider lists its models: beside the address requests go to.
pub fn models_url(settings: &Settings) -> Result<String, String> {
    let endpoint = settings.endpoint.trim().trim_end_matches('/');
    if endpoint.is_empty() {
        return match settings.provider {
            Provider::Claude => Ok("https://api.anthropic.com/v1/models?limit=1000".into()),
            Provider::OpenAi => Ok("https://api.openai.com/v1/models".into()),
            Provider::Gemini => Ok("https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000".into()),
            Provider::Custom => Err("Set the endpoint's URL to list its models.".into()),
            Provider::Off => Err("Choose a provider.".into()),
        };
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("The endpoint should start with http:// or https://.".into());
    }
    let base = endpoint.split(['?', '#']).next().unwrap_or(endpoint).trim_end_matches('/');
    let base = REQUEST_PATHS.iter().find_map(|suffix| base.strip_suffix(suffix)).unwrap_or(base);
    // Google's form: .../v1beta/models/<model>:generateContent
    let base = match base.find("/models/") {
        Some(at) => &base[..at],
        None => base.strip_suffix("/models").unwrap_or(base),
    };
    let version = if kind(settings) == Kind::Gemini { "v1beta" } else { "v1" };
    Ok(format!("{}/models", versioned(base, version)))
}

/// The paths an endpoint can end in when it is the full address.
const REQUEST_PATHS: &[&str] = &["/chat/completions", "/completions", "/messages", "/responses"];

/// Whether a path segment names an API version: v1, v1beta, v4.
fn is_version(segment: &str) -> bool {
    let Some(rest) = segment.strip_prefix('v') else { return false };
    let digits = rest.chars().take_while(char::is_ascii_digit).count();
    digits > 0 && rest[digits..].chars().all(|c| c.is_ascii_alphanumeric())
}

/// `base` with an API version in its path, adding `version` when it has none.
fn versioned(base: &str, version: &str) -> String {
    let rest = base.split_once("://").map_or(base, |(_, rest)| rest);
    let path = rest.split_once('/').map_or("", |(_, path)| path);
    if path.split('/').any(is_version) {
        base.to_string()
    } else {
        format!("{base}/{version}")
    }
}

/// Where requests go. An endpoint that names the full address is used as
/// it is; one that names only the server, or the API's base, is completed:
/// `http://localhost:11434` asks `http://localhost:11434/v1/chat/completions`.
pub fn request_url(settings: &Settings) -> Result<String, String> {
    let endpoint = settings.endpoint.trim();
    let kind = kind(settings);
    let model = settings.model();
    if endpoint.is_empty() {
        return match (settings.provider, kind) {
            (Provider::Custom, _) => Err("Set the endpoint's URL in Settings \u{2192} AI.".into()),
            (_, Kind::Anthropic { .. }) => Ok("https://api.anthropic.com/v1/messages".into()),
            (_, Kind::OpenAi) => Ok("https://api.openai.com/v1/chat/completions".into()),
            (_, Kind::Gemini) => Ok(format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent")),
        };
    }
    if !endpoint.starts_with("http://") && !endpoint.starts_with("https://") {
        return Err("The endpoint should start with http:// or https://.".into());
    }
    let path = endpoint.split(['?', '#']).next().unwrap_or(endpoint).trim_end_matches('/');
    let full = match kind {
        Kind::Gemini => path.contains("/models/"),
        _ => REQUEST_PATHS.iter().any(|suffix| path.ends_with(suffix)),
    };
    if full {
        return Ok(endpoint.to_string());
    }
    let base = path.strip_suffix("/models").unwrap_or(path);
    Ok(match kind {
        Kind::Anthropic { .. } => format!("{}/messages", versioned(base, "v1")),
        Kind::OpenAi => format!("{}/chat/completions", versioned(base, "v1")),
        Kind::Gemini => format!("{}/models/{model}:generateContent", versioned(base, "v1beta")),
    })
}

/// The models in a listing, or why there are none.
pub fn parse_models(provider: Provider, status: u16, body: &str) -> Result<Vec<Model>, String> {
    let value: Value = serde_json::from_str(body).map_err(|_| {
        let start: String = body.chars().take(200).collect();
        format!("Unexpected answer (HTTP {status}): {start}")
    })?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    let text = |v: &Value, field: &str| v[field].as_str().map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>());
    let mut models: Vec<(Model, i64)> = Vec::new();
    if let Some(list) = value["data"].as_array() {
        // Anthropic's and OpenAI's (and most compatible servers') form.
        for item in list {
            let Some(id) = text(item, "id") else { continue };
            let name = text(item, "display_name").unwrap_or_else(|| id.clone());
            models.push((Model { id, name }, item["created"].as_i64().unwrap_or(0)));
        }
    } else if let Some(list) = value["models"].as_array() {
        // Google's form, and Ollama's own.
        for item in list {
            let methods = item["supportedGenerationMethods"].as_array();
            if methods.is_some_and(|m| !m.iter().any(|m| m == "generateContent")) {
                continue;
            }
            let Some(raw) = text(item, "name").or_else(|| text(item, "model")).or_else(|| text(item, "id")) else { continue };
            let id = raw.strip_prefix("models/").unwrap_or(&raw).to_string();
            let name = text(item, "displayName").unwrap_or_else(|| id.clone());
            models.push((Model { id, name }, 0));
        }
    } else {
        return Err("The answer had no list of models in it.".into());
    }
    if provider == Provider::OpenAi {
        // OpenAI lists everything it has; keep the ones that chat.
        const NOT_CHAT: &[&str] =
            &["embedding", "tts", "whisper", "dall-e", "moderation", "transcribe", "davinci", "babbage", "realtime", "audio", "image", "search"];
        models.retain(|(m, _)| !NOT_CHAT.iter().any(|word| m.id.contains(word)));
        models.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    }
    let mut seen = std::collections::HashSet::new();
    Ok(models.into_iter().map(|(m, _)| m).filter(|m| !m.id.trim().is_empty() && seen.insert(m.id.clone())).collect())
}

/// Ask the provider which models it has (call off the UI thread).
pub fn fetch_models(settings: &Settings, key: Option<&str>) -> Result<Vec<Model>, String> {
    let url = models_url(settings)?;
    if key.is_none_or(|k| k.trim().is_empty()) && settings.provider != Provider::Custom {
        return Err(format!("Add an API key for {} to list its models.", settings.provider.short()));
    }
    let timeout = settings.timeout.min(Duration::from_secs(30));
    let mut builder = attohttpc::get(&url).timeout(timeout).read_timeout(timeout);
    for (name, value) in auth_headers(kind(settings), key) {
        let name = attohttpc::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("Bad header name {name:?}"))?;
        let value = attohttpc::header::HeaderValue::from_str(&value).map_err(|_| format!("The {name} header has characters that are not allowed."))?;
        builder = builder.header(name, value);
    }
    let response = builder.send().map_err(|e| format!("Could not reach {}: {e}", host(&url)))?;
    let status = response.status().as_u16();
    let body = response.text().map_err(|e| format!("Could not read the answer: {e}"))?;
    parse_models(settings.provider, status, &body)
}

fn http_error(status: u16, value: &Value) -> String {
    let message = value["error"]["message"].as_str().or_else(|| value["error"].as_str()).or_else(|| value["message"].as_str());
    match message {
        Some(message) => format!("HTTP {status}: {message}"),
        None => format!("HTTP {status}"),
    }
}

/// What Test asks: nothing from the terminal, and a tiny answer.
pub const TEST_QUESTION: &str = "This is a connection test. Reply with just the word OK.";

/// Test's request: whether the settings and key get an answer. Made even
/// with AI features off, since the user asked for it and it carries
/// nothing of theirs.
pub fn test_request(settings: &Settings, key: Option<&str>) -> Result<Request, String> {
    let settings = Settings { enabled: true, ..settings.clone() };
    let mut request = single(&settings, key, "You are being tested.", TEST_QUESTION)?;
    if let Kind::Anthropic { .. } = request.kind {
        request.body["max_tokens"] = json!(64);
    }
    Ok(request)
}

/// A request asking one question, without tools.
pub fn single(settings: &Settings, key: Option<&str>, system: &str, text: &str) -> Result<Request, String> {
    build(settings, key, system, &[user_turn(kind(settings), text)], &[], true)
}

/// Ask AI's request.
pub fn command_request(settings: &Settings, key: Option<&str>, ask: &str, ctx: &Context) -> Result<Request, String> {
    single(settings, key, "You help a terminal user.", &command_message(settings, ask, ctx))
}

/// A tool the model wants used.
#[derive(Clone, Debug, PartialEq)]
pub struct Call {
    pub id: String,
    pub name: String,
    /// Its input, or the raw text when that was not valid JSON.
    pub input: Value,
}

/// One answer.
#[derive(Clone, Debug)]
pub struct Reply {
    /// The answer as the provider gave it, to send back unchanged.
    pub turn: Value,
    pub text: String,
    pub calls: Vec<Call>,
    /// It ran out of room, so its tool calls may be cut short.
    pub truncated: bool,
}

/// Read an answer, or why there is none.
pub fn reply(request: &Request, status: u16, body: &str) -> Result<Reply, String> {
    let value: Value = serde_json::from_str(body).map_err(|_| {
        let start: String = body.chars().take(200).collect();
        format!("Unexpected answer (HTTP {status}): {start}")
    })?;
    if !(200..300).contains(&status) {
        return Err(http_error(status, &value));
    }
    let text_of = |items: &[Value], field: &str| items.iter().filter_map(|i| i[field].as_str()).collect::<Vec<_>>().join("");
    match request.kind {
        Kind::Anthropic { .. } => {
            if value["stop_reason"] == "refusal" {
                return Err("The model declined to answer this.".into());
            }
            let content = value["content"].as_array().cloned().unwrap_or_default();
            let texts: Vec<Value> = content.iter().filter(|b| b["type"] == "text").cloned().collect();
            let calls = content
                .iter()
                .filter(|b| b["type"] == "tool_use")
                .map(|b| Call { id: b["id"].as_str().unwrap_or("").to_string(), name: b["name"].as_str().unwrap_or("").to_string(), input: b["input"].clone() })
                .collect();
            Ok(Reply {
                turn: json!({"role": "assistant", "content": value["content"]}),
                text: text_of(&texts, "text"),
                calls,
                truncated: value["stop_reason"] == "max_tokens",
            })
        }
        Kind::OpenAi => {
            let choice = &value["choices"][0];
            let message = &choice["message"];
            let calls = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| {
                    let raw = c["function"]["arguments"].as_str().unwrap_or("{}");
                    Call {
                        id: c["id"].as_str().unwrap_or("").to_string(),
                        name: c["function"]["name"].as_str().unwrap_or("").to_string(),
                        input: serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string())),
                    }
                })
                .collect();
            let mut turn = message.clone();
            turn["role"] = json!("assistant");
            Ok(Reply { turn, text: message["content"].as_str().unwrap_or("").to_string(), calls, truncated: choice["finish_reason"] == "length" })
        }
        Kind::Gemini => {
            let candidate = &value["candidates"][0];
            let parts = candidate["content"]["parts"].as_array().cloned().unwrap_or_default();
            let calls = parts
                .iter()
                .enumerate()
                .filter(|(_, p)| p.get("functionCall").is_some())
                .map(|(i, p)| {
                    let call = &p["functionCall"];
                    let name = call["name"].as_str().unwrap_or("").to_string();
                    let id = call["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("{name}-{i}"));
                    Call { id, name, input: call["args"].clone() }
                })
                .collect();
            let mut turn = candidate["content"].clone();
            turn["role"] = json!("model");
            Ok(Reply { turn, text: text_of(&parts, "text"), calls, truncated: candidate["finishReason"] == "MAX_TOKENS" })
        }
    }
}

/// The text of an answer, or why there is none.
#[cfg(test)]
pub fn answer_text(request: &Request, status: u16, body: &str) -> Result<String, String> {
    let reply = reply(request, status, body)?;
    Some(reply.text).filter(|t| !t.trim().is_empty()).ok_or_else(|| "The answer had no text in it.".to_string())
}

/// The results of the tools a reply asked for, as the next turns.
pub fn results_turns(kind: Kind, results: &[(Call, String, bool)]) -> Vec<Value> {
    match kind {
        Kind::Anthropic { .. } => {
            // All of them in one message.
            let blocks: Vec<Value> = results
                .iter()
                .map(|(call, content, error)| json!({"type": "tool_result", "tool_use_id": call.id, "content": content, "is_error": error}))
                .collect();
            vec![json!({"role": "user", "content": blocks})]
        }
        Kind::OpenAi => results.iter().map(|(call, content, _)| json!({"role": "tool", "tool_call_id": call.id, "content": content})).collect(),
        Kind::Gemini => {
            let parts: Vec<Value> = results
                .iter()
                .map(|(call, content, error)| {
                    let response = if *error { json!({"error": content}) } else { json!({"content": content}) };
                    json!({"functionResponse": {"name": call.name, "response": response}})
                })
                .collect();
            vec![json!({"role": "user", "parts": parts})]
        }
    }
}

/// The command and reason in an answer, however loosely it kept to the
/// form asked for.
pub fn suggestion(text: &str) -> Result<Suggestion, String> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.starts_with("```")).collect();
    let field = |name: &str| {
        lines.iter().find_map(|l| {
            let (key, rest) = l.split_once(':')?;
            key.trim().trim_matches('*').eq_ignore_ascii_case(name).then(|| rest.trim().trim_start_matches('*').trim().trim_matches('`').trim().to_string())
        })
    };
    // The reason may go on for more lines, up to the next field.
    let is_field = |l: &str| l.split_once(':').is_some_and(|(key, _)| ["COMMAND", "WHY"].iter().any(|f| key.trim().trim_matches('*').eq_ignore_ascii_case(f)));
    let why = match field("WHY") {
        Some(first) => {
            let at = lines.iter().position(|l| l.split_once(':').is_some_and(|(k, _)| k.trim().trim_matches('*').eq_ignore_ascii_case("WHY"))).unwrap_or(0);
            let more = lines[at + 1..].iter().take_while(|l| !is_field(l)).filter(|l| !l.is_empty()).copied();
            std::iter::once(first.as_str()).chain(more).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
        }
        None => String::new(),
    };
    let command = match field("COMMAND") {
        Some(command) => command,
        // No form: the first line that is not prose about it.
        None => lines.iter().find(|l| !l.is_empty()).map(|l| l.trim_start_matches("$ ").trim_matches('`').to_string()).unwrap_or_default(),
    };
    // Control characters could do more than type text.
    let command: String = command.chars().filter(|c| !c.is_control()).collect();
    let why: String = why.chars().filter(|c| !c.is_control()).take(4000).collect();
    if command.trim().is_empty() {
        return Err(if why.is_empty() { "No command was suggested.".into() } else { why });
    }
    Ok(Suggestion { command: command.trim().to_string(), why })
}

/// What an automatic suggestion adds to `line`, if it continues it.
pub fn completion(text: &str, line: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("```"))?;
    let first = first.trim_matches('`').trim_start_matches("$ ");
    let first: String = first.chars().filter(|c| !c.is_control()).collect();
    let rest = first.strip_prefix(line)?;
    (!rest.trim().is_empty()).then(|| rest.trim_end().to_string())
}

/// Send `request` and wait for its answer (call off the UI thread).
pub fn send_reply(request: &Request) -> Result<Reply, String> {
    let mut builder = attohttpc::post(&request.url).timeout(request.timeout).read_timeout(request.timeout);
    for (name, value) in &request.headers {
        let name = attohttpc::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("Bad header name {name:?}"))?;
        // (Not shown when wrong: it may be the key.)
        let value = attohttpc::header::HeaderValue::from_str(value).map_err(|_| format!("The {name} header has characters that are not allowed."))?;
        builder = builder.header(name, value);
    }
    let response = builder.text(request.body.to_string()).send().map_err(|e| format!("Could not reach {}: {e}", host(&request.url)))?;
    let status = response.status().as_u16();
    let body = response.text().map_err(|e| format!("Could not read the answer: {e}"))?;
    reply(request, status, &body)
}

/// Send `request` and wait for its text.
pub fn send_text(request: &Request) -> Result<String, String> {
    let reply = send_reply(request)?;
    Some(reply.text).filter(|t| !t.trim().is_empty()).ok_or_else(|| "The answer had no text in it.".to_string())
}

/// Send Ask AI's request and wait for the suggestion.
pub fn send(request: &Request) -> Result<Suggestion, String> {
    suggestion(&send_text(request)?)
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split('/').next().unwrap_or(rest)
}

// ---- keys ------------------------------------------------------------------

/// API keys, one per provider, in the macOS Keychain under this service.
pub const SERVICE: &str = "Zero AI";

pub mod keys {
    use super::{Provider, SERVICE};

    fn service() -> String {
        std::env::var("ZERO_AI_KEYCHAIN_SERVICE").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| SERVICE.to_string())
    }

    /// The key to use: the Keychain's, else the environment's.
    pub fn get(provider: Provider) -> Option<String> {
        stored(provider).or_else(|| provider.env_key().and_then(|name| std::env::var(name).ok()).filter(|k| !k.trim().is_empty()))
    }

    #[cfg(target_os = "macos")]
    pub fn stored(provider: Provider) -> Option<String> {
        let mut bytes = security_framework::passwords::get_generic_password(&service(), provider.key()).ok()?;
        let key = String::from_utf8_lossy(&bytes).trim().to_string();
        crate::passwords::wipe(&mut bytes);
        (!key.is_empty()).then_some(key)
    }

    #[cfg(target_os = "macos")]
    pub fn set(provider: Provider, key: &str) -> Result<(), String> {
        security_framework::passwords::set_generic_password(&service(), provider.key(), key.trim().as_bytes())
            .map_err(|e| format!("Could not save the key in the Keychain: {e}"))
    }

    #[cfg(target_os = "macos")]
    pub fn delete(provider: Provider) -> Result<(), String> {
        match security_framework::passwords::delete_generic_password(&service(), provider.key()) {
            Err(e) if e.code() != -25300 => Err(format!("Could not remove the key: {e}")),
            _ => Ok(()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn stored(_provider: Provider) -> Option<String> {
        None
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set(_provider: Provider, _key: &str) -> Result<(), String> {
        Err("Keys are kept in the macOS Keychain; elsewhere, set the provider's environment variable.".into())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn delete(_provider: Provider) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(provider: Provider) -> Settings {
        Settings { enabled: true, provider, ..Settings::default() }
    }

    fn ctx() -> Context {
        Context { shell: "zsh".into(), os: "macOS".into(), ..Context::default() }
    }

    #[test]
    fn builds_each_providers_request() {
        let claude = command_request(&settings(Provider::Claude), Some("sk-test"), "list big files", &ctx()).unwrap();
        assert_eq!(claude.url, "https://api.anthropic.com/v1/messages");
        assert!(claude.headers.contains(&("x-api-key".into(), "sk-test".into())));
        assert!(claude.headers.contains(&("anthropic-version".into(), "2026-10-21".into())));
        assert!(claude.headers.contains(&("anthropic-beta".into(), "server-side-fallback-2026-07-01".into())));
        assert_eq!(claude.body["model"], "claude-opus-5-5");
        assert_eq!(claude.body["fallbacks"], "default");
        assert_eq!(claude.body["output_config"]["effort"], "low");
        let asked = claude.body["messages"][0]["content"].as_str().unwrap();
        assert!(asked.contains("for zsh on macOS") && asked.ends_with("It must do this: list big files"), "{asked}");
        assert!(!format!("{claude:?}").contains("sk-test"), "Debug hides the key");

        let openai = command_request(&settings(Provider::OpenAi), Some("sk-o"), "x", &ctx()).unwrap();
        assert_eq!(openai.url, "https://api.openai.com/v1/chat/completions");
        assert!(openai.headers.contains(&("authorization".into(), "Bearer sk-o".into())));
        assert_eq!(openai.body["messages"][0]["role"], "system");

        let gemini = command_request(&settings(Provider::Gemini), Some("g"), "x", &ctx()).unwrap();
        assert_eq!(gemini.url, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent");
        assert!(gemini.headers.contains(&("x-goog-api-key".into(), "g".into())));
        assert_eq!(gemini.body["contents"][0]["parts"][0]["text"].as_str().map(|t| t.ends_with("x")), Some(true));

        // Consent, a provider and a key are needed; an endpoint of one's own needs no key.
        assert!(command_request(&settings(Provider::Claude), None, "x", &ctx()).unwrap_err().contains("No API key"));
        assert!(command_request(&settings(Provider::Off), Some("k"), "x", &ctx()).is_err());
        let off = Settings { enabled: false, ..settings(Provider::Claude) };
        assert!(command_request(&off, Some("k"), "x", &ctx()).unwrap_err().contains("off"));
        let mut custom = settings(Provider::Custom);
        assert!(command_request(&custom, None, "x", &ctx()).is_err());
        custom.endpoint = "http://localhost:11434/v1/chat/completions".into();
        custom.model = "llama3".into();
        let local = command_request(&custom, None, "x", &ctx()).unwrap();
        assert!(local.headers.iter().all(|(name, _)| name != "authorization"));
        custom.format = Format::Anthropic;
        let proxy = command_request(&custom, Some("k"), "x", &ctx()).unwrap();
        assert!(proxy.body.get("fallbacks").is_none() && proxy.body.get("output_config").is_none());
        let mut older = settings(Provider::Claude);
        older.model = "claude-haiku-4-5".into();
        assert!(command_request(&older, Some("k"), "x", &ctx()).unwrap().body.get("fallbacks").is_none());
    }

    #[test]
    fn prompts_are_templates() {
        let mut s = settings(Provider::Claude);
        s.command_prompt = r"Give me \(shell) on \(uname) for: \(ai.prompt) (in \(cwd))".into();
        let mut c = ctx();
        assert_eq!(command_message(&s, "  undo  ", &c), "Give me zsh on macOS for: undo (in )");
        // Only what sharing allows is added.
        c.dir = Some("/Users/me/project".into());
        c.last = Some(("git commit -m wip".into(), Some(0)));
        c.screen = Some("[main 1a2b3c] wip".into());
        let full = command_message(&s, "undo", &c);
        assert!(full.starts_with("Give me zsh on macOS for: undo (in /Users/me/project)"));
        assert!(full.contains("Last command: git commit -m wip (succeeded)") && full.contains("<screen>\n[main 1a2b3c] wip\n</screen>"));
        assert!(suggest_message(&settings(Provider::Claude), "git ch", &ctx()).ends_with("Command line so far: git ch"));
        assert!(chat_system(&settings(Provider::Claude), &ctx()).contains("on macOS with zsh"));
    }

    #[test]
    fn reads_answers_and_tool_calls() {
        let c = ctx();
        let claude = command_request(&settings(Provider::Claude), Some("k"), "x", &c).unwrap();
        let body = r#"{"content":[{"type":"thinking","thinking":"","signature":"s"},{"type":"text","text":"COMMAND: du -sh * | sort -h\nWHY: Sizes, smallest first."}],"stop_reason":"end_turn"}"#;
        let text = answer_text(&claude, 200, body).unwrap();
        assert_eq!(suggestion(&text).unwrap(), Suggestion { command: "du -sh * | sort -h".into(), why: "Sizes, smallest first.".into() });
        // The whole answer is kept to send back, thinking included.
        assert_eq!(reply(&claude, 200, body).unwrap().turn["content"][0]["type"], "thinking");
        assert!(answer_text(&claude, 200, r#"{"content":[],"stop_reason":"refusal"}"#).unwrap_err().contains("declined"));
        assert_eq!(answer_text(&claude, 401, r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#).unwrap_err(), "HTTP 401: invalid x-api-key");
        let tools = r#"{"content":[{"type":"text","text":"Let me look."},{"type":"tool_use","id":"toolu_1","name":"view_contents","input":{"lines":50}}],"stop_reason":"tool_use"}"#;
        let r = reply(&claude, 200, tools).unwrap();
        assert_eq!(r.calls, vec![Call { id: "toolu_1".into(), name: "view_contents".into(), input: json!({"lines": 50}) }]);
        let back = results_turns(claude.kind, &[(r.calls[0].clone(), "screen".into(), false)]);
        assert_eq!(back, vec![json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "screen", "is_error": false}]})]);

        let openai = command_request(&settings(Provider::OpenAi), Some("k"), "x", &c).unwrap();
        assert_eq!(answer_text(&openai, 200, r#"{"choices":[{"message":{"content":"COMMAND: ls"}}]}"#).unwrap(), "COMMAND: ls");
        let calls = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function","function":{"name":"run_command","arguments":"{\"command\":\"ls\"}"}},{"id":"c2","type":"function","function":{"name":"x","arguments":"{oops"}}]},"finish_reason":"tool_calls"}]}"#;
        let r = reply(&openai, 200, calls).unwrap();
        assert_eq!(r.calls[0].input, json!({"command": "ls"}));
        assert_eq!(r.calls[1].input, json!("{oops"), "bad JSON is kept as text");
        assert_eq!(results_turns(openai.kind, &[(r.calls[0].clone(), "ok".into(), false)])[0], json!({"role": "tool", "tool_call_id": "c1", "content": "ok"}));

        let gemini = command_request(&settings(Provider::Gemini), Some("k"), "x", &c).unwrap();
        assert_eq!(answer_text(&gemini, 200, r#"{"candidates":[{"content":{"parts":[{"text":"COMMAND: "},{"text":"pwd"}]}}]}"#).unwrap(), "COMMAND: pwd");
        let r = reply(&gemini, 200, r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"terminal_state","args":{}}}]}}]}"#).unwrap();
        assert_eq!((r.calls[0].name.as_str(), r.turn["role"].as_str()), ("terminal_state", Some("model")));
        assert!(answer_text(&gemini, 502, "<html>bad gateway</html>").unwrap_err().contains("HTTP 502"));

        // Loosely kept forms.
        assert_eq!(suggestion("```\n**Command:** `git log -1`\n**Why:** Shows it.\n```").unwrap().command, "git log -1");
        assert_eq!(suggestion("$ brew update").unwrap().command, "brew update");
        assert_eq!(suggestion("COMMAND:\nWHY: That needs a GUI.").unwrap_err(), "That needs a GUI.");
        assert_eq!(suggestion("COMMAND: echo hi\x1b[2J\x07").unwrap().command, "echo hi[2J");
    }

    #[test]
    fn completions_and_safety() {
        assert_eq!(completion("git checkout main", "git ch"), Some("eckout main".into()));
        assert_eq!(completion("```\n$ git checkout main\n```", "git ch"), Some("eckout main".into()));
        assert_eq!(completion("ls -la", "git ch"), None, "not a continuation");
        assert_eq!(completion("git ch", "git ch"), None);
        assert_eq!(completion("", "git"), None);
        assert_eq!(completion("echo hi\x07", "ec"), Some("ho hi".into()));
        assert_eq!(safety_verdict("SAFE: only lists files"), (true, "only lists files".into()));
        assert_eq!(safety_verdict("**UNSAFE**: deletes your home folder"), (false, "deletes your home folder".into()));
        assert!(!safety_verdict("Probably fine").0, "unclear means unsafe");
        assert_eq!(fill(r"\(a) and \(b) \(a)", &[("a", "1"), ("b", "2")]), "1 and 2 1");
        for p in [Permission::Ask, Permission::Allow, Permission::Never] {
            assert_eq!(Permission::parse(p.key()), Some(p));
        }
        assert!(CAPABILITIES.iter().enumerate().all(|(i, c)| c.index() == i));
    }

    #[test]
    fn lists_models_beside_the_endpoint() {
        let with = |provider, endpoint: &str| models_url(&Settings { endpoint: endpoint.into(), ..settings(provider) });
        assert_eq!(with(Provider::Claude, "").unwrap(), "https://api.anthropic.com/v1/models?limit=1000");
        assert_eq!(with(Provider::OpenAi, "").unwrap(), "https://api.openai.com/v1/models");
        assert!(with(Provider::Gemini, "").unwrap().starts_with("https://generativelanguage.googleapis.com/v1beta/models"));
        assert!(with(Provider::Custom, "").is_err());
        assert_eq!(with(Provider::Custom, "http://localhost:11434/v1/chat/completions").unwrap(), "http://localhost:11434/v1/models");
        assert_eq!(with(Provider::Custom, "http://localhost:11434/v1/").unwrap(), "http://localhost:11434/v1/models");
        assert_eq!(with(Provider::Custom, "http://h:1/v1/models?x=1").unwrap(), "http://h:1/v1/models");
        assert_eq!(with(Provider::Claude, "https://proxy.example/v1/messages").unwrap(), "https://proxy.example/v1/models");
        assert_eq!(
            with(Provider::Gemini, "https://proxy.example/v1beta/models/gemini-x:generateContent").unwrap(),
            "https://proxy.example/v1beta/models"
        );
        assert!(with(Provider::Custom, "localhost:11434").is_err());
    }

    #[test]
    fn reads_model_lists() {
        let claude = r#"{"data":[{"id":"claude-opus-5-5","display_name":"Claude Opus 5.5","type":"model"},{"id":"claude-sonnet-5-5","display_name":"Claude Sonnet 5.5"}],"has_more":false}"#;
        let models = parse_models(Provider::Claude, 200, claude).unwrap();
        assert_eq!(models[0], Model { id: "claude-opus-5-5".into(), name: "Claude Opus 5.5".into() });
        assert_eq!(models.len(), 2);

        let openai = r#"{"object":"list","data":[{"id":"gpt-old","created":1},{"id":"text-embedding-3-large","created":9},{"id":"gpt-new","created":5},{"id":"gpt-new","created":5}]}"#;
        let ids: Vec<String> = parse_models(Provider::OpenAi, 200, openai).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gpt-new", "gpt-old"], "newest first, no embeddings, no repeats");
        // A server of one's own keeps everything, in its order.
        let ids: Vec<String> = parse_models(Provider::Custom, 200, openai).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["gpt-old", "text-embedding-3-large", "gpt-new"]);

        let gemini = r#"{"models":[{"name":"models/gemini-pro","displayName":"Gemini Pro","supportedGenerationMethods":["generateContent"]},{"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]}]}"#;
        assert_eq!(parse_models(Provider::Gemini, 200, gemini).unwrap(), [Model { id: "gemini-pro".into(), name: "Gemini Pro".into() }]);
        let ollama = r#"{"models":[{"name":"llama3.1:latest","model":"llama3.1:latest"}]}"#;
        assert_eq!(parse_models(Provider::Custom, 200, ollama).unwrap()[0].id, "llama3.1:latest");

        assert_eq!(parse_models(Provider::Claude, 401, r#"{"error":{"message":"invalid x-api-key"}}"#).unwrap_err(), "HTTP 401: invalid x-api-key");
        assert!(parse_models(Provider::Custom, 200, "<html>").is_err());
        assert!(parse_models(Provider::Custom, 200, "{}").is_err());
    }

    #[test]
    fn needs_a_key_to_list_models() {
        let err = fetch_models(&settings(Provider::Claude), None).unwrap_err();
        assert!(err.contains("API key"), "{err}");
    }

    #[test]
    fn tests_even_when_off() {
        let off = Settings { enabled: false, ..settings(Provider::Claude) };
        assert!(single(&off, Some("k"), "", "hi").is_err());
        let test = test_request(&off, Some("k")).unwrap();
        assert_eq!(test.body["max_tokens"], 64);
        assert!(test.body.to_string().contains(TEST_QUESTION));
        assert!(test_request(&settings(Provider::Claude), None).unwrap_err().contains("No API key"));
        assert!(test_request(&settings(Provider::Off), None).is_err());
    }

    #[test]
    fn completes_endpoints_without_a_version() {
        let url = |provider, format, endpoint: &str| {
            request_url(&Settings { endpoint: endpoint.into(), format, model: "m".into(), ..settings(provider) })
        };
        let openai = |endpoint| url(Provider::Custom, Format::OpenAi, endpoint).unwrap();
        // Just the server: the version and the path are added.
        assert_eq!(openai("http://localhost:11434"), "http://localhost:11434/v1/chat/completions");
        assert_eq!(openai("http://localhost:11434/"), "http://localhost:11434/v1/chat/completions");
        assert_eq!(openai("https://openrouter.ai/api"), "https://openrouter.ai/api/v1/chat/completions");
        // A version already there: only the path.
        assert_eq!(openai("http://localhost:1234/v1"), "http://localhost:1234/v1/chat/completions");
        assert_eq!(openai("https://open.bigmodel.cn/api/paas/v4"), "https://open.bigmodel.cn/api/paas/v4/chat/completions");
        // The whole address: kept as it is.
        assert_eq!(openai("http://h/v1/chat/completions"), "http://h/v1/chat/completions");
        assert_eq!(openai("http://h/openai/deployments/x/chat/completions?api-version=2024"), "http://h/openai/deployments/x/chat/completions?api-version=2024");
        // A "v1" in the host name is not a version.
        assert_eq!(openai("http://v1.example.com"), "http://v1.example.com/v1/chat/completions");

        assert_eq!(url(Provider::Custom, Format::Anthropic, "https://proxy.example").unwrap(), "https://proxy.example/v1/messages");
        assert_eq!(url(Provider::Claude, Format::OpenAi, "https://proxy.example/v1/messages").unwrap(), "https://proxy.example/v1/messages");
        assert_eq!(url(Provider::OpenAi, Format::OpenAi, "https://proxy.example").unwrap(), "https://proxy.example/v1/chat/completions");
        assert_eq!(url(Provider::Gemini, Format::OpenAi, "https://proxy.example").unwrap(), "https://proxy.example/v1beta/models/m:generateContent");
        assert_eq!(url(Provider::Gemini, Format::OpenAi, "").unwrap(), "https://generativelanguage.googleapis.com/v1beta/models/m:generateContent");
        assert!(url(Provider::Custom, Format::OpenAi, "localhost:11434").is_err());
        assert!(url(Provider::Custom, Format::OpenAi, "").is_err());

        // The model list follows the same rule.
        let models = |endpoint: &str| models_url(&Settings { endpoint: endpoint.into(), ..settings(Provider::Custom) }).unwrap();
        assert_eq!(models("http://localhost:11434"), "http://localhost:11434/v1/models");
        assert_eq!(models("https://openrouter.ai/api"), "https://openrouter.ai/api/v1/models");
        assert_eq!(models("http://localhost:1234/v1/chat/completions"), "http://localhost:1234/v1/models");
        // And a request built from it goes there.
        let built = single(&Settings { endpoint: "http://localhost:11434".into(), model: "m".into(), ..settings(Provider::Custom) }, None, "", "hi").unwrap();
        assert_eq!(built.url, "http://localhost:11434/v1/chat/completions");
    }

    #[test]
    fn keeps_the_whole_reason() {
        let answer = "COMMAND: ./tools/pgo.sh --install\nWHY: It runs the PGO build\n(instrumented build, training run, optimized build)\n\nand installs the binary.";
        let s = suggestion(answer).unwrap();
        assert_eq!(s.command, "./tools/pgo.sh --install");
        assert_eq!(s.why, "It runs the PGO build (instrumented build, training run, optimized build) and installs the binary.");
        // A reason before the command stops at it.
        let s = suggestion("WHY: lists it\nCOMMAND: ls").unwrap();
        assert_eq!((s.command.as_str(), s.why.as_str()), ("ls", "lists it"));
    }
}
