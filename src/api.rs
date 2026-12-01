//! The scripting API: other programs drive Zero over a Unix socket.
//!
//! The socket is `~/.config/zero/api.sock` (or `$ZERO_API_SOCKET`), and it
//! only exists while "Scripting API" is switched on in the settings. Each
//! line sent is one JSON request, answered by one JSON line:
//!
//! ```text
//! → {"id": 1, "method": "send_text", "params": {"text": "ls", "enter": true}}
//! ← {"id": 1, "ok": true, "result": {"pane": "1.1"}}
//! ```
//!
//! After `subscribe`, lines with an `"event"` key arrive as things happen.
//! `zero api <method> [key=value ...]` is a ready-made client.
//!
//! Whoever can connect can type into every session and read every screen,
//! so the socket is created for its owner alone (mode 0600), the user id
//! of each caller is checked, and the API is off unless asked for. The
//! password manager is out of its reach.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

pub const VERSION: u32 = 1;
/// The longest request line.
const MAX_LINE: u64 = 1 << 20;
const MAX_CONNECTIONS: usize = 16;
/// How long a caller waits for the window to answer.
const ANSWER: Duration = Duration::from_secs(10);
/// How long a write to a slow caller may hold things up.
const WRITE: Duration = Duration::from_millis(500);

pub const METHODS: &[(&str, &str)] = &[
    ("version", "The API version and Zero's own"),
    ("list", "Every window, its tabs and their panes"),
    ("get_text", "A pane's screen: pane, lines (of scrollback to include)"),
    ("send_text", "Type into a pane: text, pane, enter"),
    ("new_window", "Open a window: profile, dir"),
    ("new_tab", "Open a tab: window, profile, dir"),
    ("split", "Split a pane: pane, direction (right or down), profile, dir"),
    ("close_pane", "Close a pane: pane"),
    ("focus", "Bring a pane to the front: pane"),
    ("set_profile", "Give a pane another profile: pane, profile"),
    ("set_badge", "Set a pane's badge format (null: the profile's): pane, text"),
    ("set_user_var", "Set a variable badges can show as \\(user.name): pane, name, value"),
    ("action", "Run a keyboard-shortcut action by its id: name, window"),
    ("profiles", "The profiles' names"),
    ("arrangements", "The saved window arrangements' names"),
    ("save_arrangement", "Save the open windows: name"),
    ("restore_arrangement", "Open a saved arrangement: name"),
    ("subscribe", "Send events on this connection from now on"),
];

pub const EVENTS: &[&str] =
    &["pane_opened", "pane_closed", "focus_changed", "title_changed", "directory_changed", "command_finished"];

/// Where the socket is. Unix socket paths are short (about 100 bytes), so
/// `ZERO_API_SOCKET` can put it elsewhere.
pub fn socket_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ZERO_API_SOCKET").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    Some(crate::config::config_path()?.parent()?.join("api.sock"))
}

/// A caller's connection, shared with the thread that answers it.
pub type Stream = Arc<Mutex<UnixStream>>;

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Call({})", self.method)
    }
}

/// One request, handed to the event loop.
pub struct Call {
    pub method: String,
    pub params: Map<String, Value>,
    pub reply: Sender<Result<Value, String>>,
    /// For `subscribe`: where events go.
    pub stream: Stream,
}

/// Write one line to a caller. False if it has gone (or is not reading).
pub fn send(stream: &Stream, value: &Value) -> bool {
    let mut line = value.to_string();
    line.push('\n');
    match stream.lock() {
        Ok(mut stream) => stream.write_all(line.as_bytes()).is_ok(),
        Err(_) => false,
    }
}

/// The listening socket. Dropping it closes the API.
pub struct Server {
    path: PathBuf,
    on: Arc<AtomicBool>,
}

impl Server {
    /// Listen at `path`, passing each request to `deliver`.
    pub fn start(path: &Path, deliver: impl Fn(Call) + Send + Sync + 'static) -> std::io::Result<Server> {
        // A socket file left behind by a crash is in the way; one that
        // answers belongs to another running Zero, which keeps it.
        if path.exists() {
            if UnixStream::connect(path).is_ok() {
                return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "another Zero is already serving the API there"));
            }
            let is_socket = std::fs::symlink_metadata(path).is_ok_and(|m| std::os::unix::fs::FileTypeExt::is_socket(&m.file_type()));
            if !is_socket {
                return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "something that is not a socket is in the way"));
            }
            std::fs::remove_file(path)?;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Nobody else may connect, from the moment it exists.
        let old = unsafe { libc::umask(0o177) };
        let listener = UnixListener::bind(path);
        unsafe { libc::umask(old) };
        let listener = listener?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;

        let on = Arc::new(AtomicBool::new(true));
        let (running, deliver) = (on.clone(), Arc::new(deliver));
        let open = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new().name("api".into()).spawn(move || {
            for stream in listener.incoming() {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                if !same_user(&stream) || open.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                    continue;
                }
                open.fetch_add(1, Ordering::SeqCst);
                let (running, deliver, open) = (running.clone(), deliver.clone(), open.clone());
                let _ = std::thread::Builder::new().name("api client".into()).spawn(move || {
                    converse(stream, &running, &*deliver);
                    open.fetch_sub(1, Ordering::SeqCst);
                });
            }
        })?;
        Ok(Server { path: path.to_path_buf(), on })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.on.store(false, Ordering::SeqCst);
        // Wake the listener so it sees that, then take the socket away.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether the caller runs as the same user as we do.
fn same_user(stream: &UnixStream) -> bool {
    let (mut uid, mut gid) = (0, 0);
    #[cfg(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd"))]
    let known = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd", target_os = "openbsd", target_os = "netbsd")))]
    let known = {
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let ok = unsafe {
            libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut _, &mut len)
        } == 0;
        uid = cred.uid;
        gid = cred.gid;
        ok
    };
    let _ = gid;
    known && uid == unsafe { libc::geteuid() }
}

/// Serve one connection until it closes.
fn converse(stream: UnixStream, running: &AtomicBool, deliver: &(dyn Fn(Call) + Send + Sync)) {
    let _ = stream.set_write_timeout(Some(WRITE));
    let Ok(read_half) = stream.try_clone() else { return };
    let stream: Stream = Arc::new(Mutex::new(stream));
    let mut reader = BufReader::new(read_half);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE).read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if !running.load(Ordering::SeqCst) {
            return;
        }
        if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE {
            send(&stream, &json!({"ok": false, "error": "request too long"}));
            return;
        }
        if line.trim().is_empty() {
            continue;
        }
        let (id, outcome) = match parse(&line) {
            Ok((id, method, params)) => {
                let (reply, answer) = mpsc::channel();
                deliver(Call { method, params, reply, stream: stream.clone() });
                (id, answer.recv_timeout(ANSWER).unwrap_or_else(|_| Err("Zero did not answer".into())))
            }
            Err(e) => (Value::Null, Err(e)),
        };
        let response = match outcome {
            Ok(result) => json!({"id": id, "ok": true, "result": result}),
            Err(error) => json!({"id": id, "ok": false, "error": error}),
        };
        if !send(&stream, &response) {
            return;
        }
    }
}

/// A request line as its id, method and parameters.
pub fn parse(line: &str) -> Result<(Value, String, Map<String, Value>), String> {
    let value: Value = serde_json::from_str(line).map_err(|e| format!("not JSON: {e}"))?;
    let Value::Object(mut request) = value else { return Err("a request is a JSON object".into()) };
    let id = request.remove("id").unwrap_or(Value::Null);
    let Some(Value::String(method)) = request.remove("method") else { return Err("no \"method\"".into()) };
    let params = match request.remove("params") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(params)) => params,
        Some(_) => return Err("\"params\" must be an object".into()),
    };
    Ok((id, method, params))
}

// ---- parameters ------------------------------------------------------------

/// A pane's address, as the API gives it: window and pane, like `2.5`.
pub fn pane_id(window: u64, pane: usize) -> String {
    format!("{window}.{pane}")
}

pub fn parse_pane_id(id: &str) -> Option<(u64, usize)> {
    let (window, pane) = id.split_once('.')?;
    Some((window.parse().ok()?, pane.parse().ok()?))
}

pub fn text<'a>(params: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("\"{key}\" must be a string")),
    }
}

pub fn required<'a>(params: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    text(params, key)?.ok_or_else(|| format!("\"{key}\" is needed"))
}

pub fn number(params: &Map<String, Value>, key: &str) -> Result<Option<u64>, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| format!("\"{key}\" must be a whole number")),
    }
}

pub fn flag(params: &Map<String, Value>, key: &str) -> Result<bool, String> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(format!("\"{key}\" must be true or false")),
    }
}

// ---- the command-line client -----------------------------------------------

/// `key=value` arguments as parameters. Values are text as written,
/// except `enter` (true or false), `lines` and `window` (numbers), and
/// `null`, which is no value at all.
pub fn arguments(args: &[String]) -> Result<Map<String, Value>, String> {
    let mut params = Map::new();
    for arg in args {
        let (key, value) = arg.split_once('=').ok_or_else(|| format!("`{arg}` is not key=value"))?;
        let value = match key {
            _ if value == "null" => Value::Null,
            "enter" => Value::Bool(value.parse().map_err(|_| "enter is true or false".to_string())?),
            "lines" | "window" => json!(value.parse::<u64>().map_err(|_| format!("{key} is a whole number"))?),
            _ => Value::String(value.to_string()),
        };
        params.insert(key.to_string(), value);
    }
    Ok(params)
}

fn usage() -> String {
    let mut out = String::from("usage: zero api <method> [key=value ...]\n\nmethods:\n");
    for (name, about) in METHODS {
        out.push_str(&format!("  {name:<20} {about}\n"));
    }
    out.push_str("\nA pane is named as `list` names it (like 1.2); without one, the focused pane is meant.\n");
    out.push_str("`zero api subscribe` prints events, one JSON object a line, until interrupted.\n");
    out
}

/// `zero api ...`: send one request to the running Zero and print the
/// answer. Returns the process's exit code.
pub fn client(args: &[String]) -> i32 {
    let Some(method) = args.first().filter(|m| !m.starts_with('-')) else {
        print!("{}", usage());
        return if args.is_empty() { 2 } else { 0 };
    };
    let params = match arguments(&args[1..]) {
        Ok(params) => params,
        Err(e) => {
            eprintln!("zero api: {e}");
            return 2;
        }
    };
    let Some(path) = socket_path() else {
        eprintln!("zero api: no home directory to look for the socket in");
        return 1;
    };
    let stream = match UnixStream::connect(&path) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!("zero api: cannot reach Zero at {}: {e}", path.display());
            eprintln!("Is Zero running, with Settings → General → Scripting API switched on?");
            return 1;
        }
    };
    let request = json!({"id": 1, "method": method, "params": params});
    let mut writer = &stream;
    if writer.write_all(format!("{request}\n").as_bytes()).is_err() {
        eprintln!("zero api: the connection closed");
        return 1;
    }
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        eprintln!("zero api: the connection closed without an answer");
        return 1;
    }
    let answer: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
    if answer["ok"] != Value::Bool(true) {
        eprintln!("zero api: {}", answer["error"].as_str().unwrap_or("no answer"));
        return 1;
    }
    println!("{}", serde_json::to_string_pretty(&answer["result"]).unwrap_or_default());
    if method == "subscribe" {
        // Events follow, for as long as both ends stay.
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                return 0;
            }
            print!("{line}");
            let _ = std::io::stdout().flush();
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests() {
        let (id, method, params) = parse(r#"{"id": 7, "method": "send_text", "params": {"text": "ls", "enter": true}}"#).unwrap();
        assert_eq!((id, method.as_str()), (json!(7), "send_text"));
        assert_eq!(required(&params, "text"), Ok("ls"));
        assert_eq!(flag(&params, "enter"), Ok(true));
        assert_eq!(text(&params, "pane"), Ok(None));
        assert!(required(&params, "pane").is_err());
        assert!(flag(&params, "text").is_err());
        assert!(parse("[1]").is_err());
        assert!(parse("{\"params\": {}}").is_err());
        assert!(parse("{\"method\": \"list\", \"params\": 3}").is_err());
        assert!(parse("nope").is_err());
        assert_eq!(parse("{\"method\": \"list\"}").unwrap().2.len(), 0);
    }

    #[test]
    fn reads_arguments_and_addresses() {
        let args: Vec<String> = ["text=echo a=b", "enter=true", "lines=40", "pane=1.20", "value=false", "name=7"].map(String::from).to_vec();
        let params = arguments(&args).unwrap();
        assert_eq!(params["text"], json!("echo a=b"));
        assert_eq!(params["enter"], json!(true));
        assert_eq!(number(&params, "lines"), Ok(Some(40)));
        assert_eq!(params["pane"], json!("1.20"));
        assert_eq!((&params["value"], &params["name"]), (&json!("false"), &json!("7")));
        assert_eq!(arguments(&["text=null".to_string()]).unwrap()["text"], Value::Null);
        assert!(arguments(&["oops".to_string()]).is_err());
        assert!(arguments(&["enter=yes".to_string()]).is_err());
        assert_eq!(parse_pane_id(&pane_id(3, 12)), Some((3, 12)));
        assert_eq!(parse_pane_id("3"), None);
    }

    #[test]
    fn serves_only_while_it_lives() {
        let dir = std::env::temp_dir().join(format!("zero-api-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s");
        let server = Server::start(&path, |call| {
            let _ = call.reply.send(if call.method == "version" { Ok(json!({"api": VERSION})) } else { Err("unknown".into()) });
        })
        .unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // A second server may not take over a live socket.
        assert!(Server::start(&path, |_| {}).is_err());

        let stream = UnixStream::connect(&path).unwrap();
        let mut reader = BufReader::new(&stream);
        let mut ask = |request: &str| {
            (&stream).write_all(format!("{request}\n").as_bytes()).unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        };
        assert_eq!(ask(r#"{"id": "a", "method": "version"}"#), json!({"id": "a", "ok": true, "result": {"api": 1}}));
        assert_eq!(ask(r#"{"id": 2, "method": "nope"}"#), json!({"id": 2, "ok": false, "error": "unknown"}));
        assert_eq!(ask("garbage")["ok"], json!(false));

        drop(server);
        assert!(!path.exists());
        assert!(UnixStream::connect(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
