//! zero — a GPU-rendered terminal emulator with tabs and split panes.

mod ai;
mod api;
mod arrange;
mod autoswitch;
mod badge;
mod chat;
mod chatting;
mod clips;
mod clock;
mod commands;
mod complete;
mod config;
mod copymode;
mod coprocess;
mod editor;
mod findbar;
mod font;
mod images;
mod input;
mod keys;
mod kitty;
mod layout;
mod passwords;
mod picker;
mod links;
mod pty;
mod replay;
mod render;
mod scripting;
mod session;
mod settings;
mod shell;
mod sixel;
mod snapshot;
mod statusbar;
mod tabbar;
mod term;
mod title;
mod theme;
mod tmux;
mod toolbelt;
mod triggers;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use winit::window::{CursorIcon, Fullscreen, Window, WindowId, WindowLevel};

use config::{Config, OptionMeta, Store, WorkingDir};
use findbar::Search;
use keys::Action;
use layout::{Divider, Node, Rect};
use pty::{Pty, PtyMsg};
use render::{Gpu, Inst, PaneView};
use settings::SettingsWindow;
use term::{Pos, Terminal};

const BLINK: Duration = Duration::from_millis(550);
const BELL_FLASH: Duration = Duration::from_millis(140);

#[derive(Debug)]
enum UserEvent {
    /// A PTY reader thread of this window has new data.
    Wake(WindowId),
    /// The system-wide shortcut for the hotkey window was pressed.
    Hotkey,
    /// macOS finished authenticating the user for the password manager of
    /// this window: whether it is really them.
    Unlocked(WindowId, bool),
    /// A request from the scripting API.
    Api(api::Call),
    /// Ask AI answered the window's request with this serial.
    Ai(WindowId, u64, Result<ai::Suggestion, String>),
    /// News for the AI chat.
    Chat(chatting::ChatEvent),
    /// An AI suggestion for this line arrived.
    Suggested(WindowId, u64, String, Result<String, String>),
}

#[derive(Clone, Copy, PartialEq)]
enum SelMode {
    Char,
    Word,
    /// A word as smart selection sees it: see `Terminal::smart_range`.
    Smart,
    Line,
}

struct Selection {
    mode: SelMode,
    anchor: (Pos, Pos),
    start: Pos,
    end: Pos,
    /// A plain click only becomes a selection once the mouse moves.
    active: bool,
}

/// Where a pane's program runs.
enum Io {
    /// A process of our own, on a pseudo-terminal.
    Pty(Pty),
    /// A pane inside a tmux session we are attached to: its output arrives
    /// over the session's connection, and typing goes back that way.
    Tmux { pane: u32, link: tmux::Link },
}

struct Pane {
    id: usize,
    term: Terminal,
    io: Io,
    /// Set while `tmux -CC` runs in this pane: the connection to tmux.
    tmux: Option<tmux::Client>,
    rect: Rect,
    sel: Option<Selection>,
    /// Copy mode, while it is on in this pane.
    copy: Option<copymode::CopyMode>,
    /// Id of the profile this session uses.
    profile: u32,
    /// Size of its cells and top-left corner of its grid, in pixels: panes
    /// with different profiles may have different fonts and padding.
    cell: (f32, f32),
    origin: (f32, f32),
    /// The find bar, while it is open.
    search: Option<Search>,
    /// Which triggers have fired on the line being written.
    fired: triggers::Fired,
    /// Shown until the program sets a title: the command's name.
    fallback_title: String,
    /// What it shows has changed since the session was last saved.
    unsaved: bool,
    /// Its screen as it was, for instant replay; and the replay itself,
    /// while it is on.
    recorder: replay::Recorder,
    replay: Option<replay::Replay>,
    /// Automatic profile switching: the pane's own profile while another
    /// one's rules have taken over, and what was last known about where
    /// it is.
    home: Option<u32>,
    facts: autoswitch::Facts,
    /// The coprocess running on this pane, if any.
    coproc: Option<coprocess::Coprocess>,
}

impl Pane {
    /// The terminal to draw and select from: the live one, or during
    /// instant replay the screen as it was.
    fn shown(&self) -> &Terminal {
        self.replay.as_ref().map_or(&self.term, |replay| &replay.view)
    }

    /// Show the recorded frame at `index` (instant replay).
    fn show_frame(&mut self, index: usize) {
        let frame = self.recorder.frame(index).map(|frame| frame.serial);
        if let (Some(serial), Some(view)) = (frame, self.recorder.view(index, &self.term)) {
            self.replay = Some(replay::Replay { serial, view });
            self.sel = None;
        }
    }

    /// For the replay bar: how far through the recording the frame
    /// showing is, and what to say about it.
    fn replay_bar(&self) -> Option<(f32, String)> {
        let replay = self.replay.as_ref()?;
        let index = self.recorder.index_of(replay.serial)?;
        let (frame, count) = (self.recorder.frame(index)?, self.recorder.len());
        let now = clock::now();
        let at = frame.at_ms / 1000;
        let position = if count > 1 { index as f32 / (count - 1) as f32 } else { 1.0 };
        let ago = replay::ago((now * 1000).saturating_sub(frame.at_ms));
        Some((position, format!("INSTANT REPLAY    {}    {ago}    frame {} of {count}", clock::label(at, now, true), index + 1)))
    }

    /// Send bytes to the program, as typing does.
    fn write(&self, bytes: impl Into<Vec<u8>>) {
        match &self.io {
            // While tmux is using this terminal as its connection, typing
            // into it would be read as tmux commands.
            Io::Pty(_) if self.tmux.is_some() => {}
            Io::Pty(pty) => pty.write(bytes),
            Io::Tmux { pane, link, .. } => link.type_into(*pane, &bytes.into()),
        }
    }

    /// Tell the program its terminal's size. tmux panes get theirs from
    /// tmux.
    fn resize(&self, cols: usize, rows: usize) {
        if let Io::Pty(pty) = &self.io {
            pty.resize(cols, rows);
        }
    }

    /// The program's working directory, asked from the OS.
    fn os_cwd(&self) -> Option<PathBuf> {
        match &self.io {
            Io::Pty(pty) => pty.cwd(),
            Io::Tmux { .. } => None,
        }
    }

    /// The tmux pane this is, if it is one.
    fn tmux_pane(&self) -> Option<u32> {
        match &self.io {
            Io::Tmux { pane, .. } => Some(*pane),
            Io::Pty(_) => None,
        }
    }

    /// The link, or existing file, under a visible cell.
    fn link_at(&self, cell: (usize, usize)) -> Option<term::Link> {
        // Prefer the directory the shell reported (OSC 7), then ask the OS.
        let cwd = || self.term.cwd.clone().map(PathBuf::from).or_else(|| self.os_cwd());
        links::at(&self.term, self.term.top_id() + cell.1 as i64, cell.0, cwd)
    }

    fn title(&self) -> &str {
        if self.term.title.is_empty() {
            &self.fallback_title
        } else {
            &self.term.title
        }
    }

    /// The title the program set (without this Mac's name, if the
    /// profile asks), else the program's name.
    fn program_title(&self, profile: &Config) -> String {
        if self.term.title.is_empty() {
            return self.fallback_title.clone();
        }
        if !profile.title_hide_local_host {
            return self.term.title.clone();
        }
        let title = title::without_local_host(&self.term.title);
        if title.is_empty() { self.fallback_title.clone() } else { title }
    }

    /// The title shown on its tab and the window: the profile's format,
    /// filled in, else the program's title.
    fn display_title(&self, profile: &Config) -> String {
        if profile.title_format.trim().is_empty() {
            return self.program_title(profile);
        }
        let text = badge::expand(&profile.title_format, |name| self.variable(profile, name));
        // A variable with nothing in it leaves no gap.
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() { self.program_title(profile) } else { text }
    }

    /// A variable for titles and badges: `session.name`, `user.NAME`...
    fn variable(&self, profile: &Config, name: &str) -> Option<String> {
        let cwd = || self.term.cwd.clone().map(PathBuf::from).or_else(|| self.os_cwd());
        let home = || std::env::var_os("HOME").map(PathBuf::from);
        match name {
            "session.name" => Some(self.program_title(profile)),
            "session.path" => Some(cwd()?.display().to_string()),
            "session.directory" => Some(statusbar::short_path(&cwd()?, home().as_deref())),
            "session.dirName" => {
                let cwd = cwd()?;
                if home().is_some_and(|home| home == cwd) {
                    return Some("~".into());
                }
                Some(cwd.file_name().map_or_else(|| cwd.display().to_string(), |n| n.to_string_lossy().into_owned()))
            }
            "session.hostname" => self.term.host.clone().or_else(statusbar::host_name),
            // Empty on this Mac, so a format can name the host only when away.
            "session.remoteHostname" => self.term.host.clone().filter(|host| !title::is_local(host)),
            "session.username" => self.term.user.clone().or_else(|| std::env::var("USER").ok()),
            "session.jobName" => match &self.io {
                Io::Pty(pty) => pty.foreground(),
                Io::Tmux { .. } => None,
            },
            "session.columns" => Some(self.term.cols.to_string()),
            "session.rows" => Some(self.term.rows.to_string()),
            "session.profileName" | "profile.name" => Some(profile.name.clone()),
            _ => self.term.user_vars.get(name.strip_prefix("user.")?).cloned(),
        }
    }

    /// The pane's badge: the format the program set, else the profile's,
    /// with its variables filled in. `None` when there is nothing to show.
    fn badge(&self, profile: &Config) -> Option<String> {
        let format = self.term.badge.as_deref().unwrap_or(&profile.badge);
        if format.trim().is_empty() {
            return None;
        }
        let text = badge::expand(format, |name| self.variable(profile, name));
        (!text.is_empty()).then_some(text)
    }
}

struct Tab {
    root: Node,
    panes: Vec<Pane>,
    focus: usize,
    dividers: Vec<Divider>,
    /// Output arrived / the bell rang while this tab was in the background.
    activity: bool,
    bell: bool,
    /// For a tab showing a tmux window: the pane holding the connection,
    /// and the window's id.
    tmux: Option<(usize, u32)>,
    /// What is typed in one of this tab's panes goes to all of them.
    broadcast: bool,
    /// The focused pane has the whole tab to itself; the others wait
    /// behind it.
    zoomed: bool,
}

/// Something closed that Cmd+Z can still bring back: it is kept, running,
/// until its time is up.
enum Closed {
    /// A pane, and its tab's splits as they were with it.
    Pane { pane: Pane, before: Node },
    /// A tab, and where in the bar it was.
    Tab { tab: Tab, index: usize },
}

impl Tab {
    fn pane(&mut self, id: usize) -> Option<&mut Pane> {
        self.panes.iter_mut().find(|p| p.id == id)
    }
    fn focused(&mut self) -> Option<&mut Pane> {
        let id = self.focus;
        self.pane(id)
    }
}

enum Drag {
    None,
    Select(usize),
    Report(usize, u8, (usize, usize)),
    Divider(Divider),
    /// Dragging the tab at this index along the tab bar.
    Tab(usize),
}

struct State {
    window: Arc<Window>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// Owns the renderer. Outside layout and drawing, its settings
    /// (`gpu.config`) are those of the focused pane's profile, which also
    /// decide the window's own look and behaviour.
    gpu: Gpu,
    /// Every profile, and the one the window last adopted.
    profiles: Store,
    applied: Config,
    /// The profile picker, while it is open.
    picker: Option<picker::Picker>,
    /// The window arrangements panel, while it is open; requests to open
    /// it and to act on its choice, for the application.
    arranger: Option<arrange::Panel>,
    wants_arranger: Option<arrange::Mode>,
    /// What is typed goes to every pane of every tab in this window.
    broadcast_all: bool,
    arrange_request: Option<arrange::Request>,
    /// The paste history and snippets panel, while it is open; requests to
    /// open it, and what it asks the application to do.
    clips: Option<clips::Panel>,
    wants_clips: Option<clips::Mode>,
    /// Autocomplete was asked for (Cmd+;).
    wants_complete: bool,
    clip_request: Option<clips::Request>,
    /// Text copied or pasted here, on its way to the paste history.
    remembered: Vec<String>,
    /// Commands that finished here, on their way to the command history.
    ran: Vec<term::Ran>,
    /// Show when each line was written (Cmd+Shift+E).
    timestamps: bool,
    /// When a pane's screen is next due to be recorded for instant replay.
    replay_due: Option<Instant>,
    /// When to look again at where panes are (automatic profile switching).
    switch_due: Option<Instant>,
    /// Panes and tabs closed lately, each with when it goes for good.
    closed: Vec<(Instant, Closed)>,
    /// The password manager, while it is open, and whether macOS is
    /// being asked to authenticate the user so that it may open.
    passwords: Option<passwords::Panel>,
    unlocking: bool,
    /// The directory the next pane starts in, whatever its profile says.
    force_dir: Option<PathBuf>,
    /// The command the next pane runs, whatever its profile says.
    force_argv: Option<Vec<String>>,
    /// Session restoration: what the panes being reopened showed, by key.
    restoring: HashMap<String, Vec<u8>>,
    /// Text being composed with an input method, and the caret's byte
    /// offset in it. It reaches the program only once it is committed.
    preedit: Option<(String, Option<usize>)>,
    /// This is the hotkey window; whether it is on screen, and since when.
    hotkey: bool,
    shown: Option<Instant>,
    /// It wants to be hidden (it lost the focus).
    wants_hide: bool,
    /// How far the hotkey window has slid into view (0 hidden, 1 fully
    /// down), where that is heading, and when it last moved.
    slide: f32,
    slide_to: f32,
    slide_at: Instant,
    /// Since when this window has had the keyboard focus.
    focused_at: Option<Instant>,
    /// Where its top-left corner rests, and its size when fully down, in
    /// pixels.
    slide_rest: (i32, i32),
    slide_full: PhysicalSize<u32>,
    /// When a visible animated image is due its next frame.
    animate_at: Option<Instant>,
    /// Where the input method was last told the cursor is.
    ime_area: (f32, f32, f32, f32),
    /// Each profile's triggers, compiled, by profile id.
    triggers: HashMap<u32, Vec<triggers::Compiled>>,
    /// When the current one-second window for trigger-started processes
    /// began, and how many were started in it.
    spawned: (Instant, u32),
    bindings: HashMap<String, Action>,
    proxy: EventLoopProxy<UserEvent>,

    tabs: Vec<Tab>,
    active: usize,
    next_id: usize,
    /// This window's number, for the scripting API: never reused.
    serial: u64,

    mods: ModifiersState,
    left_option: bool,
    right_option: bool,
    mouse: (f32, f32),
    drag: Drag,
    bar_hover: Option<tabbar::Hit>,
    find_hover: Option<findbar::Hit>,
    /// The link under the pointer while Cmd is held, and its pane.
    link: Option<(usize, term::Link)>,
    /// The toolbelt, while it shows, and when to look again at the jobs.
    belt: Option<toolbelt::Belt>,
    belt_due: Instant,
    /// The AI chat was asked for.
    wants_chat: bool,
    /// Ask AI: the serial of the request awaited.
    ai_serial: u64,
    /// AI suggestions while typing: the one showing (pane, line typed,
    /// the rest), the line last seen and in which pane, when to ask, the
    /// request awaited, and answers already had.
    ghost: Option<(usize, String, String)>,
    suggest_seen: Option<String>,
    suggest_pane: usize,
    suggest_due: Option<Instant>,
    suggest_serial: u64,
    suggest_cache: Vec<(String, String)>,
    /// The last coprocess command, offered again.
    last_coprocess: String,
    /// The note the pointer is over: its pane and text.
    note_hover: Option<(usize, String)>,
    /// The text being annotated: its pane, first and last cell.
    annotating: Option<(usize, Pos, Pos)>,
    /// Whether the find bar was last used in regex mode.
    find_regex: bool,
    last_bar_click: Option<Instant>,
    last_click: Option<(Instant, usize, (usize, usize), u8)>,
    wheel_accum: f32,
    focused: bool,
    blink_on: bool,
    next_blink: Instant,
    flash_until: Option<Instant>,
    clipboard: Option<arboard::Clipboard>,
    insts: Vec<Inst>,
    shown_title: String,
    /// The machine's numbers for the status bar, what the bar last
    /// showed, and when to look again.
    system: statusbar::System,
    status_shown: Vec<Option<String>>,
    status_at: Instant,
    wants_status_bar: bool,
    wants_settings: bool,
    /// Requests for the application: open a window, focus another one
    /// (by this many steps), close this one, quit.
    wants_window: bool,
    window_profile: Option<u32>,
    cycle_window: isize,
    close: bool,
    quit: bool,
    /// Directory for the first shell, inherited from the window this one
    /// was opened from.
    start_dir: Option<PathBuf>,
}

/// What a new window inherits from the one it was opened from.
#[derive(Default)]
struct Origin {
    position: Option<PhysicalPosition<i32>>,
    dir: Option<PathBuf>,
    /// Profile for the window's first tab; the default one if `None`.
    profile: Option<u32>,
    /// Make the hotkey window: borderless, floating, hidden until asked for.
    hotkey: bool,
    /// Start in `dir` whatever the profile says (the scripting API).
    force: bool,
    /// Open with this saved size, tabs and splits instead of one new tab.
    layout: Option<arrange::Window>,
    /// What the panes of `layout` showed, by key (session restoration).
    contents: HashMap<String, Vec<u8>>,
}

impl State {
    fn new(
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<UserEvent>,
        profiles: &Store,
        origin: Origin,
    ) -> Result<State> {
        let settings = match origin.profile {
            Some(id) => profiles.get(id),
            None => profiles.default_profile(),
        };
        let mut attrs = Window::default_attributes()
            .with_title("zero")
            .with_transparent(true)
            .with_inner_size(LogicalSize::new(1000.0, 640.0))
            .with_min_inner_size(LogicalSize::new(240.0, 120.0));
        if let Some(position) = origin.position {
            attrs = attrs.with_position(position);
        }
        if origin.hotkey {
            // No title bar, above other windows, and not shown until its
            // place on screen is known.
            attrs = attrs.with_decorations(false).with_window_level(WindowLevel::AlwaysOnTop).with_visible(false);
        }
        let window = Arc::new(event_loop.create_window(attrs)?);
        if origin.hotkey {
            platform::join_all_spaces(&window);
            // It shrinks to nothing as it slides away.
            window.set_min_inner_size(Some(PhysicalSize::new(1, 1)));
        }

        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
        let surface = instance.create_surface(window.clone())?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .ok_or_else(|| anyhow!("no compatible GPU adapter found"))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))?;

        let caps = surface.get_capabilities(&adapter);
        // Prefer a non-sRGB target so colours and glyph coverage blend the
        // way terminal themes expect; the shader compensates otherwise.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or(caps.formats.first().copied())
            .ok_or_else(|| anyhow!("surface reports no supported formats"))?;
        // The renderer outputs premultiplied alpha; a non-opaque mode lets
        // the compositor show the desktop through a translucent background.
        use wgpu::CompositeAlphaMode as Alpha;
        let alpha_mode = [Alpha::PreMultiplied, Alpha::PostMultiplied]
            .into_iter()
            .find(|m| caps.alpha_modes.contains(m))
            .unwrap_or(caps.alpha_modes[0]);
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("zero: surface format {format:?}, alpha modes {:?}, using {alpha_mode:?}", caps.alpha_modes);
        }
        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let gpu = Gpu::new(device, queue, format, settings, window.scale_factor() as f32)?;

        let mut state = State {
            window,
            instance,
            adapter,
            surface,
            config: surface_config,
            gpu,
            profiles: profiles.clone(),
            applied: settings.clone(),
            picker: None,
            arranger: None,
            wants_arranger: None,
            broadcast_all: false,
            arrange_request: None,
            clips: None,
            wants_clips: None,
            wants_complete: false,
            clip_request: None,
            remembered: Vec::new(),
            ran: Vec::new(),
            timestamps: false,
            replay_due: None,
            switch_due: None,
            closed: Vec::new(),
            passwords: None,
            unlocking: false,
            force_dir: None,
            force_argv: None,
            restoring: HashMap::new(),
            preedit: None,
            hotkey: origin.hotkey,
            shown: None,
            wants_hide: false,
            slide: 0.0,
            slide_to: 0.0,
            slide_at: Instant::now(),
            focused_at: None,
            slide_rest: (0, 0),
            slide_full: PhysicalSize::new(1, 1),
            animate_at: None,
            ime_area: (0.0, 0.0, 0.0, 0.0),
            triggers: triggers::compile(profiles),
            spawned: (Instant::now(), 0),
            bindings: keys::build_map(&settings.bindings),
            proxy,
            tabs: Vec::new(),
            active: 0,
            next_id: 1,
            serial: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            mods: ModifiersState::empty(),
            left_option: false,
            right_option: false,
            mouse: (0.0, 0.0),
            drag: Drag::None,
            bar_hover: None,
            find_hover: None,
            link: None,
            note_hover: None,
            last_coprocess: String::new(),
            ai_serial: 0,
            wants_chat: false,
            ghost: None,
            suggest_seen: None,
            suggest_pane: 0,
            suggest_due: None,
            suggest_serial: 0,
            suggest_cache: Vec::new(),
            belt: None,
            belt_due: Instant::now(),
            annotating: None,
            find_regex: false,
            last_bar_click: None,
            last_click: None,
            wheel_accum: 0.0,
            focused: true,
            blink_on: true,
            next_blink: Instant::now() + BLINK,
            flash_until: None,
            clipboard: arboard::Clipboard::new().ok(),
            insts: Vec::new(),
            shown_title: String::new(),
            system: statusbar::System::default(),
            status_shown: Vec::new(),
            status_at: Instant::now(),
            wants_status_bar: false,
            wants_settings: false,
            wants_window: false,
            window_profile: None,
            cycle_window: 0,
            close: false,
            quit: false,
            start_dir: origin.dir,
        };
        state.apply_window_settings();
        // Input methods (Japanese, Chinese, Korean, dead keys, the emoji
        // picker) compose text before it is sent.
        state.window.set_ime_allowed(true);

        // Size the window to the configured grid (the hotkey window is
        // sized to the screen each time it is shown).
        let mut bar = if state.tab_bar().is_some() || settings.tab_bar_always {
            state.tab_bar_height()
        } else {
            0.0
        };
        if settings.status_bar {
            bar += state.status_bar_height();
        }
        let wanted = PhysicalSize::new(
            (settings.columns as f32 * state.gpu.cell_w + 2.0 * state.gpu.pad).ceil() as u32,
            (settings.rows as f32 * state.gpu.cell_h + 2.0 * state.gpu.pad + bar).ceil() as u32,
        );
        // A restored window has the size it was saved with.
        let wanted = origin.layout.as_ref().map_or(wanted, |l| PhysicalSize::new(l.size.0, l.size.1));
        if !state.hotkey {
            if let Some(actual) = state.window.request_inner_size(wanted) {
                state.resize(actual);
            }
        }

        #[cfg(target_os = "macos")]
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("zero: title bar clicks go to {:?}", platform::titlebar_click_target(&state.window));
        }

        if let Some(layout) = &origin.layout {
            state.restoring = origin.contents;
            state.restore_tabs(layout);
            state.restoring.clear();
            if layout.fullscreen && !state.tabs.is_empty() {
                state.window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            }
        }
        if state.tabs.is_empty() {
            if origin.force {
                state.force_dir = state.start_dir.clone();
            }
            state.new_tab_with(settings.id);
        }
        if state.tabs.is_empty() {
            return Err(anyhow!("failed to start a shell"));
        }
        Ok(state)
    }

    fn cfg(&self) -> &Config {
        &self.gpu.config
    }

    // ---- settings ---------------------------------------------------------

    /// Adopt new settings from the settings window.
    fn apply_config(&mut self, new: &Store) {
        self.profiles = new.clone();
        self.triggers = triggers::compile(new);
        for pane in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            pane.term.set_scrollback_limit(self.profiles.get(pane.profile).scrollback);
            if matches!(pane.io, Io::Pty(_)) {
                pane.recorder.set_budget(self.profiles.get(pane.profile).instant_replay_mb << 20);
            }
        }
        self.reset_blink();
        self.relayout();
    }

    /// Make the renderer and the window follow the focused pane's profile.
    fn sync_profile(&mut self) {
        let focused = self.tabs.get(self.active).and_then(|t| t.panes.iter().find(|p| p.id == t.focus));
        let Some(wanted) = focused.map(|p| self.profiles.get(p.profile)) else { return };
        self.gpu.use_config(wanted);
        if *wanted == self.applied {
            return;
        }
        let wanted = wanted.clone();
        self.bindings = keys::build_map(&wanted.bindings);
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!(
                "zero: profile {:?} in focus ({} pt, cell {}x{})",
                wanted.name,
                self.gpu.font_pt(),
                self.gpu.cell_w,
                self.gpu.cell_h
            );
        }
        self.applied = wanted;
        self.apply_window_settings();
        self.reset_blink();
    }

    /// Push window-level settings (blur, Option key behaviour) to the OS.
    fn apply_window_settings(&mut self) {
        let cfg = self.cfg();
        let blur = if cfg.blur && cfg.opacity < 1.0 { cfg.blur_radius.round() as i32 } else { 0 };
        platform::set_blur(&self.window, blur);
        platform::set_tabs_in_titlebar(&self.window, self.titlebar_tabs());
        platform::set_option_meta(&self.window, cfg.option_meta);
    }

    // ---- panes and tabs ---------------------------------------------------

    /// The focused session's working directory.
    fn session_dir(&mut self) -> Option<PathBuf> {
        let pane = self.focused_pane()?;
        // Prefer what the shell reported (OSC 7), then ask the OS.
        pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd())
    }

    /// Where a window opened from this one goes, and where its shell starts.
    fn origin(&mut self) -> Origin {
        let step = (28.0 * self.window.scale_factor()).round() as i32;
        let position = self.window.outer_position().ok().map(|p| PhysicalPosition::new(p.x + step, p.y + step));
        Origin { position, dir: self.session_dir(), profile: self.window_profile.take(), hotkey: false, force: false, layout: None, contents: HashMap::new() }
    }

    fn spawn_pane(&mut self, cfg: &Config) -> Option<Pane> {
        let forced = self.force_dir.take();
        let cwd = match cfg.working_dir {
            WorkingDir::Home => None,
            WorkingDir::Custom => {
                let dir = cfg.custom_dir.trim();
                let home = std::env::var("HOME").unwrap_or_default();
                Some(PathBuf::from(match dir.strip_prefix('~') {
                    Some(rest) => format!("{home}{rest}"),
                    None => dir.to_string(),
                }))
            }
            WorkingDir::Reuse => self.session_dir().or_else(|| {
                let inherited = self.start_dir.take();
                inherited.or_else(|| std::env::current_dir().ok().filter(|d| d.parent().is_some()))
            }),
        };
        let cwd = forced.or(cwd);
        let command = cfg.command.trim();
        let forced_argv = self.force_argv.take();
        let command = if forced_argv.is_some() { "" } else { command };
        let argv = (!command.is_empty())
            .then(|| vec!["/bin/sh".to_string(), "-c".to_string(), format!("exec {command}")])
            .or(forced_argv);
        let proxy = self.proxy.clone();
        let window = self.window.id();
        let wake = move || {
            let _ = proxy.send_event(UserEvent::Wake(window));
        };
        // Shell integration: tell the shell where its script is.
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
        let program = command.split_whitespace().next().unwrap_or(&shell);
        let mut env = if cfg.shell_integration { shell::env(program) } else { Vec::new() };
        // What the scripting API calls this pane.
        env.push(("ZERO_PANE".to_string(), api::pane_id(self.serial, self.next_id)));
        match Pty::spawn(80, 24, cwd, argv, &cfg.term, &env, wake) {
            Ok(pty) => {
                let id = self.next_id;
                self.next_id += 1;
                let mut term = Terminal::new(80, 24);
                term.set_scrollback_limit(cfg.scrollback);
                // Like iTerm2, name the session after the program it runs.
                let program = match command.split_whitespace().next() {
                    Some(first) => first.to_string(),
                    None => std::env::var("SHELL").unwrap_or_else(|_| "shell".into()),
                };
                let fallback_title = program.rsplit('/').next().unwrap_or("shell").to_string();
                Some(Pane {
                    id,
                    term,
                    io: Io::Pty(pty),
                    tmux: None,
                    rect: Rect::default(),
                    sel: None,
                    copy: None,
                    profile: cfg.id,
                    cell: (1.0, 1.0),
                    origin: (0.0, 0.0),
                    search: None,
                    fired: triggers::Fired::default(),
                    fallback_title,
                    unsaved: true,
                    recorder: replay::Recorder::new(cfg.instant_replay_mb << 20),
                    replay: None,
                    home: None,
                    facts: autoswitch::Facts::default(),
                    coproc: None,
                })
            }
            Err(e) => {
                eprintln!("zero: failed to start `{}`: {e:#}", if command.is_empty() { "shell" } else { command });
                None
            }
        }
    }

    // ---- tmux integration -------------------------------------------------

    fn pane_by_id(&mut self, id: usize) -> Option<&mut Pane> {
        self.tabs.iter_mut().flat_map(|t| &mut t.panes).find(|p| p.id == id)
    }

    /// The connection of the tmux session the front tab belongs to, with
    /// the tab's window id.
    fn tmux_front(&mut self) -> Option<(tmux::Link, u32)> {
        let (gateway, window) = self.tabs.get(self.active)?.tmux?;
        Some((self.pane_by_id(gateway)?.tmux.as_ref()?.link.clone(), window))
    }

    /// `tmux -CC` in pane `gateway` sent `bytes`, and/or finished.
    fn tmux_input(&mut self, gateway: usize, bytes: &[u8], ended: bool) {
        let Some(pane) = self.pane_by_id(gateway) else { return };
        let mut events = Vec::new();
        if pane.term.tmux_mode || !bytes.is_empty() {
            if pane.tmux.is_none() {
                // Control mode has just begun: ask what windows there are.
                let Io::Pty(pty) = &pane.io else { return };
                let client = tmux::Client::new(pty.sender());
                let list = format!("list-windows -F \"{}\"", tmux::WINDOW_FORMAT);
                client.link.send(tmux::Request::Windows, &list);
                pane.tmux = Some(client);
                pane.term.notice(
                    "tmux: attached. The tabs after this one are tmux's windows.\n\
                     This tab is the connection; press Esc here to detach.",
                );
            }
            events = pane.tmux.as_mut().map(|c| c.feed(bytes)).unwrap_or_default();
        }
        for event in events {
            self.tmux_event(gateway, event);
        }
        if ended {
            self.tmux_detached(gateway);
        }
        self.window.request_redraw();
    }

    fn tmux_event(&mut self, gateway: usize, event: tmux::Event) {
        use tmux::Event;
        let request_windows = |state: &mut State| {
            if let Some(client) = state.pane_by_id(gateway).and_then(|p| p.tmux.as_ref()) {
                let list = format!("list-windows -F \"{}\"", tmux::WINDOW_FORMAT);
                client.link.send(tmux::Request::Windows, &list);
            }
        };
        let active = self.active;
        // The native pane showing a tmux pane of this session.
        let find = |state: &mut State, id: u32| -> Option<(usize, usize)> {
            state.tabs.iter().enumerate().find_map(|(ti, tab)| {
                let ours = tab.tmux.is_some_and(|(g, _)| g == gateway);
                let pi = tab.panes.iter().position(|p| p.tmux_pane() == Some(id))?;
                ours.then_some((ti, pi))
            })
        };
        match event {
            Event::Output(id, data) => {
                let Some((ti, pi)) = find(self, id) else { return };
                let tab = &mut self.tabs[ti];
                let pane = &mut tab.panes[pi];
                pane.term.feed(&data);
                if let Some(search) = &mut pane.search {
                    search.invalidate();
                }
                if !pane.term.responses.is_empty() {
                    let replies = std::mem::take(&mut pane.term.responses);
                    pane.write(replies);
                }
                if std::mem::take(&mut pane.term.bell) {
                    tab.bell |= ti != active;
                }
                // tmux inside tmux is not followed.
                pane.term.tmux_bytes.clear();
                tab.activity |= ti != active;
            }
            Event::Windows(windows) => {
                for window in &windows {
                    self.tmux_window(gateway, window.id, &window.layout, Some(&window.name));
                }
                let gone = |tab: &Tab| tab.tmux.is_some_and(|(g, w)| g == gateway && !windows.iter().any(|x| x.id == w));
                self.tmux_remove_tabs(gone);
                if let Some(client) = self.pane_by_id(gateway).and_then(|p| p.tmux.as_mut()) {
                    client.attached = true;
                }
            }
            Event::LayoutChanged(window, layout) => self.tmux_window(gateway, window, &layout, None),
            Event::WindowAdded => request_windows(self),
            Event::WindowClosed(window) => self.tmux_remove_tabs(|tab| tab.tmux == Some((gateway, window))),
            Event::WindowRenamed(window, name) => {
                let tab = self.tabs.iter_mut().find(|tab| tab.tmux == Some((gateway, window)));
                for pane in tab.into_iter().flat_map(|t| &mut t.panes) {
                    pane.fallback_title = name.clone();
                }
                self.sync_title();
            }
            // What a pane showed before we attached, then where its cursor
            // was.
            Event::Captured(id, lines) => {
                let Some((ti, pi)) = find(self, id) else { return };
                let term = &mut self.tabs[ti].panes[pi].term;
                // Blank rows at the bottom are not part of what was there.
                let used = lines.iter().rposition(|l| !l.is_empty()).map_or(0, |i| i + 1);
                term.feed(format!("\x1b[H\x1b[2J{}", lines[..used].join("\r\n")).as_bytes());
            }
            Event::Cursor(id, x, y) => {
                let Some((ti, pi)) = find(self, id) else { return };
                self.tabs[ti].panes[pi].term.feed(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
            }
            Event::Exit => self.tmux_detached(gateway),
        }
    }

    /// Make a tab match a tmux window: one native pane per tmux pane, in
    /// tmux's arrangement and at tmux's sizes.
    fn tmux_window(&mut self, gateway: usize, window: u32, layout: &tmux::Layout, name: Option<&str>) {
        let Some(pane) = self.pane_by_id(gateway) else { return };
        let Some(client) = &pane.tmux else { return };
        let (profile, link, attached) = (pane.profile, client.link.clone(), client.attached);
        let scrollback = self.profiles.get(profile).scrollback;

        let (index, created) = match self.tabs.iter().position(|tab| tab.tmux == Some((gateway, window))) {
            Some(index) => (index, false),
            None => {
                self.tabs.push(Tab {
                    root: Node::Leaf(0),
                    panes: Vec::new(),
                    focus: 0,
                    broadcast: false, zoomed: false,
                    dividers: Vec::new(),
                    activity: false,
                    bell: false,
                    tmux: Some((gateway, window)),
                });
                (self.tabs.len() - 1, true)
            }
        };
        let wanted = layout.panes();
        let mut next_id = self.next_id;
        let tab = &mut self.tabs[index];
        tab.panes.retain(|p| wanted.iter().any(|(id, ..)| p.tmux_pane() == Some(*id)));
        for (id, cols, rows) in &wanted {
            let (cols, rows) = ((*cols).max(2), (*rows).max(1));
            if let Some(pane) = tab.panes.iter_mut().find(|p| p.tmux_pane() == Some(*id)) {
                if (pane.term.cols, pane.term.rows) != (cols, rows) {
                    pane.term.resize(cols, rows);
                    pane.sel = None;
                    if let Some(search) = &mut pane.search {
                        search.invalidate();
                    }
                }
                continue;
            }
            let mut term = Terminal::new(cols, rows);
            term.set_scrollback_limit(scrollback);
            tab.panes.push(Pane {
                id: next_id,
                term,
                io: Io::Tmux { pane: *id, link: link.clone() },
                tmux: None,
                rect: Rect::default(),
                sel: None,
                copy: None,
                profile,
                cell: (1.0, 1.0),
                origin: (0.0, 0.0),
                search: None,
                fired: triggers::Fired::default(),
                fallback_title: name.unwrap_or("tmux").to_string(),
                unsaved: false,
                // (tmux keeps its own history of its panes.)
                recorder: replay::Recorder::new(0),
                replay: None,
                home: None,
                facts: autoswitch::Facts::default(),
                coproc: None,
            });
            // A pane added to a window we already show (a split) takes the
            // focus, as it does in tmux.
            if !created {
                tab.focus = next_id;
            }
            next_id += 1;
            // Windows that were already there have something on screen.
            if !attached {
                link.send(tmux::Request::Capture(*id), &format!("capture-pane -peq -t %{id}"));
                let cursor = format!("display-message -p -t %{id} \"#{{cursor_x}} #{{cursor_y}}\"");
                link.send(tmux::Request::Cursor(*id), &cursor);
            }
        }
        if tab.panes.is_empty() {
            self.tmux_remove_tabs(|tab| tab.tmux == Some((gateway, window)));
            return;
        }
        let native = |id: u32| tab.panes.iter().find(|p| p.tmux_pane() == Some(id)).map_or(0, |p| p.id);
        tab.root = tmux_node(layout, &native);
        if !tab.panes.iter().any(|p| p.id == tab.focus) {
            tab.focus = tab.panes.last().map_or(0, |p| p.id);
        }
        if let Some(name) = name {
            for pane in &mut tab.panes {
                pane.fallback_title = name.to_string();
            }
        }
        self.next_id = next_id;
        if created {
            self.active = index;
        }
        self.drag = Drag::None;
        self.relayout();
    }

    /// Remove tabs showing tmux windows, keeping the same tab in front
    /// where possible.
    fn tmux_remove_tabs(&mut self, gone: impl Fn(&Tab) -> bool) {
        let front = self.tabs.get(self.active).and_then(|t| t.panes.first()).map(|p| p.id);
        let before = self.tabs.len();
        self.tabs.retain(|tab| !gone(tab));
        if self.tabs.len() == before {
            return;
        }
        let same = self.tabs.iter().position(|t| t.panes.first().map(|p| p.id) == front);
        self.active = same.unwrap_or(self.active.min(self.tabs.len().saturating_sub(1)));
        self.drag = Drag::None;
        if self.tabs.is_empty() {
            self.close = true;
            return;
        }
        self.relayout();
    }

    /// tmux in pane `gateway` detached or exited: its windows go away and
    /// the pane is an ordinary terminal again.
    fn tmux_detached(&mut self, gateway: usize) {
        let Some(pane) = self.pane_by_id(gateway) else { return };
        if pane.tmux.take().is_none() {
            return;
        }
        pane.term.notice("tmux: detached.");
        self.tmux_remove_tabs(|tab| tab.tmux.is_some_and(|(g, _)| g == gateway));
        // Bring the pane the session was started from to the front.
        if let Some(index) = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == gateway)) {
            self.active = index;
            self.tabs[index].focus = gateway;
        }
        self.relayout();
    }

    /// Tell tmux which pane and window we are looking at, so its own idea
    /// of "current" (where a new split goes) matches.
    fn tmux_focus(&mut self) {
        let Some((link, window)) = self.tmux_front() else { return };
        let Some(pane) = self.focused_pane().and_then(|p| p.tmux_pane()) else { return };
        link.send(tmux::Request::Other, &format!("select-window -t @{window}"));
        link.send(tmux::Request::Other, &format!("select-pane -t %{pane}"));
    }

    // ---- window arrangements ----------------------------------------------

    /// This window as an arrangement saves it: where it is, its tabs and
    /// splits, each pane's profile and directory. tmux's tabs belong to
    /// tmux and are left out; so is the hotkey window.
    fn arrangement(&self) -> Option<arrange::Window> {
        self.arrangement_with(None)
    }

    /// The same for session restoration: each pane with the key its
    /// contents are saved under, which `key` gives for a pane's id.
    fn arrangement_with(&self, key: Option<&dyn Fn(usize) -> String>) -> Option<arrange::Window> {
        if self.hotkey {
            return None;
        }
        let mut tabs = Vec::new();
        let mut active = 0;
        for (index, tab) in self.tabs.iter().enumerate() {
            if tab.tmux.is_some() {
                continue;
            }
            if index == self.active {
                active = tabs.len();
            }
            tabs.push(self.arrangement_tree(&tab.root, tab, key));
        }
        if tabs.is_empty() {
            return None;
        }
        let position = self.window.outer_position().map(|p| (p.x, p.y)).unwrap_or((0, 0));
        let size = self.window.inner_size();
        let fullscreen = self.window.fullscreen().is_some();
        Some(arrange::Window { position, size: (size.width, size.height), fullscreen, tabs, active })
    }

    fn arrangement_tree(&self, node: &Node, tab: &Tab, key: Option<&dyn Fn(usize) -> String>) -> arrange::Tree {
        match node {
            Node::Leaf(id) => {
                let pane = tab.panes.iter().find(|p| p.id == *id);
                let dir = pane.and_then(|p| p.term.cwd.clone().or_else(|| p.os_cwd().map(|d| d.display().to_string())));
                arrange::Tree::Pane {
                    profile: pane.map(|p| self.profiles.get(p.home.unwrap_or(p.profile)).name.clone()).unwrap_or_default(),
                    dir,
                    focus: *id == tab.focus,
                    saved: key.map(|key| key(*id)),
                }
            }
            Node::Split { side, ratio, a, b } => arrange::Tree::Split {
                side: *side,
                ratio: *ratio,
                a: Box::new(self.arrangement_tree(a, tab, key)),
                b: Box::new(self.arrangement_tree(b, tab, key)),
            },
        }
    }

    /// For saving the session: this window's layout, and each pane's key
    /// with what it shows, if that has changed since it was last asked
    /// (or `all`).
    fn session_state(&mut self, session: &session::Session, all: bool) -> Option<(arrange::Window, Vec<(String, Option<Vec<u8>>)>)> {
        let serial = self.serial;
        let key = |id: usize| session.key(serial, id);
        let layout = self.arrangement_with(Some(&key))?;
        let mut panes = Vec::new();
        for tab in self.tabs.iter_mut().filter(|tab| tab.tmux.is_none()) {
            for pane in &mut tab.panes {
                let changed = std::mem::take(&mut pane.unsaved) || all;
                let contents = changed.then(|| {
                    // Fewer rows, if that many are too much to keep.
                    let mut rows = session::MAX_ROWS;
                    loop {
                        let text = pane.term.transcript(rows);
                        if text.len() <= session::MAX_BYTES || rows <= 1 {
                            break text;
                        }
                        rows /= 2;
                    }
                });
                panes.push((key(pane.id), contents));
            }
        }
        Some((layout, panes))
    }

    /// Open a saved window's tabs in this (new) window.
    fn restore_tabs(&mut self, layout: &arrange::Window) {
        for tree in &layout.tabs {
            let (mut panes, mut focus) = (Vec::new(), None);
            let Some(root) = self.restore_tree(tree, &mut panes, &mut focus) else { continue };
            let Some(focus) = focus.or(panes.first().map(|p: &Pane| p.id)) else { continue };
            self.tabs.push(Tab { root, panes, focus, dividers: vec![], activity: false, bell: false, tmux: None, broadcast: false, zoomed: false });
        }
        self.active = layout.active.min(self.tabs.len().saturating_sub(1));
        self.relayout();
    }

    /// Start a saved tab's panes. One that cannot start leaves its room to
    /// its neighbour.
    fn restore_tree(&mut self, tree: &arrange::Tree, panes: &mut Vec<Pane>, focus: &mut Option<usize>) -> Option<Node> {
        match tree {
            arrange::Tree::Pane { profile, dir, focus: focused, saved } => {
                // A profile since renamed or deleted: the default stands in.
                let found = self.profiles.profiles.iter().find(|p| p.name == *profile);
                let cfg = found.unwrap_or(self.profiles.default_profile()).clone();
                // A directory that has gone: wherever the profile starts.
                self.force_dir = dir.as_ref().map(PathBuf::from).filter(|d| d.is_dir());
                let pane = self.spawn_pane(&cfg);
                self.force_dir = None;
                let mut pane = pane?;
                // What it showed when the session was saved.
                if let Some(contents) = saved.as_ref().and_then(|key| self.restoring.remove(key)) {
                    pane.term.restore(&contents);
                }
                if *focused {
                    *focus = Some(pane.id);
                }
                panes.push(pane);
                panes.last().map(|p| Node::Leaf(p.id))
            }
            arrange::Tree::Split { side, ratio, a, b } => {
                match (self.restore_tree(a, panes, focus), self.restore_tree(b, panes, focus)) {
                    (Some(a), Some(b)) => Some(Node::Split { side: *side, ratio: *ratio, a: Box::new(a), b: Box::new(b) }),
                    (Some(node), None) | (None, Some(node)) => Some(node),
                    (None, None) => None,
                }
            }
        }
    }

    fn arranger_geometry(&self) -> Option<arrange::Geometry> {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        self.arranger.as_ref().map(|panel| arrange::Geometry::new(w, h, panel, self.gpu.scale))
    }

    // ---- the password manager ---------------------------------------------

    /// Open the password manager (or close it): after macOS has
    /// authenticated the user, unless that is switched off.
    fn toggle_passwords(&mut self) {
        if self.passwords.take().is_some() || self.unlocking {
            self.window.request_redraw();
            return;
        }
        if !self.cfg().password_manager_auth {
            return self.open_passwords();
        }
        let (proxy, id) = (self.proxy.clone(), self.window.id());
        let asked = passwords::authenticate(move |ok| {
            let _ = proxy.send_event(UserEvent::Unlocked(id, ok));
        });
        if asked {
            self.unlocking = true;
        } else {
            // No way to ask: show why rather than open unguarded.
            let mut panel = passwords::Panel::new(Vec::new());
            panel.error = Some("macOS cannot authenticate you here. Settings → General can turn that requirement off.".into());
            self.show_passwords(panel);
        }
    }

    /// macOS has answered.
    fn unlocked(&mut self, ok: bool) {
        if std::mem::take(&mut self.unlocking) && ok {
            self.window.focus_window();
            self.open_passwords();
        }
    }

    fn open_passwords(&mut self) {
        let mut panel = passwords::Panel::new(Vec::new());
        match passwords::keychain::accounts() {
            Ok(accounts) => panel.accounts = accounts,
            Err(e) => panel.error = Some(e),
        }
        self.show_passwords(panel);
    }

    fn show_passwords(&mut self, panel: passwords::Panel) {
        self.picker = None;
        self.arranger = None;
        self.clips = None;
        self.passwords = Some(panel);
        self.reset_blink();
        self.window.request_redraw();
    }

    fn passwords_geometry(&self) -> Option<passwords::Geometry> {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        self.passwords.as_ref().map(|panel| passwords::Geometry::new(w, h, panel, self.gpu.scale))
    }

    /// Whether the focused session is plainly not waiting for a password,
    /// so that one typed into it would be shown or run as a command.
    fn echoing(&mut self) -> bool {
        match self.focused_pane().map(|pane| &pane.io) {
            Some(Io::Pty(pty)) => pty.reading_password() == Some(false),
            _ => false,
        }
    }

    /// Return in the password manager.
    fn passwords_accept(&mut self, newline: bool) {
        let echoing = self.echoing();
        if let Some(request) = self.passwords.as_mut().and_then(|panel| panel.accept(echoing, newline)) {
            self.passwords_do(request);
        }
    }

    /// Carry out what the password manager asked for.
    fn passwords_do(&mut self, request: passwords::Request) {
        use passwords::{keychain, Request};
        let (outcome, select) = match &request {
            Request::Enter { name, newline } => match keychain::get(name) {
                Ok(secret) => {
                    self.passwords = None;
                    if let Some(pane) = self.focused_pane() {
                        // As typed: never as a paste, which shells may
                        // echo or keep.
                        let mut bytes = secret.expose().as_bytes().to_vec();
                        if *newline {
                            bytes.push(b'\r');
                        }
                        pane.write(bytes);
                        pane.term.scroll_to_bottom();
                    }
                    return;
                }
                Err(e) => (Err(e), None),
            },
            Request::Save { name, secret } => (keychain::set(name, secret), Some(name.clone())),
            Request::Delete(name) => (keychain::delete(name), None),
        };
        let Some(panel) = &mut self.passwords else { return };
        match keychain::accounts() {
            Ok(accounts) => panel.set_accounts(accounts, select.as_deref()),
            Err(e) => panel.error = Some(e),
        }
        if let Err(e) = outcome {
            panel.error = Some(e);
        }
    }

    /// Handle a key press while the password manager is open.
    fn passwords_key(&mut self, event: &KeyEvent, base: &Key) {
        let mods = self.mods;
        let Some(panel) = &mut self.passwords else { return };
        let letter = match base {
            Key::Character(c) if mods.super_key() => c.to_lowercase(),
            _ => String::new(),
        };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if !panel.cancel() {
                    self.passwords = None;
                }
            }
            Key::Named(NamedKey::ArrowUp) => panel.step(-1),
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::Tab) => panel.step(1),
            Key::Named(NamedKey::Enter) => self.passwords_accept(!mods.alt_key()),
            Key::Named(NamedKey::Backspace) if mods.super_key() => {
                if let Some(request) = panel.delete() {
                    self.passwords_do(request);
                }
            }
            Key::Named(NamedKey::Backspace) => panel.backspace(),
            _ if letter == "n" => panel.add(),
            _ if letter == "e" => panel.edit(),
            _ if letter == "v" => {
                if let Some(text) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                    panel.push(text.lines().next().unwrap_or(""));
                }
            }
            _ if mods.super_key() || mods.control_key() => {}
            _ => {
                if let Some(text) = &event.text {
                    panel.push(text);
                }
            }
        }
    }

    // ---- paste history and snippets --------------------------------------

    /// The text selected in the focused pane.
    fn selected_text(&mut self) -> Option<String> {
        let pane = self.focused_pane()?;
        let sel = pane.sel.as_ref().filter(|s| s.active)?;
        Some(pane.shown().selection_text(sel.start, sel.end))
    }

    fn clips_geometry(&mut self) -> Option<clips::Geometry> {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let gpu = &mut self.gpu;
        let scale = gpu.scale;
        self.clips.as_ref().map(|panel| clips::Geometry::new(w, h, panel, scale, &mut |t| gpu.ui_text_width(t)))
    }

    /// Do what the panel asked: paste here, or pass it to the application.
    fn clips_do(&mut self, request: Option<clips::Request>) {
        match request {
            Some(clips::Request::Paste(text)) => {
                self.clips = None;
                self.paste_text(&text);
            }
            // The rest of a completed word is typed, not pasted.
            Some(clips::Request::Type(text)) => {
                self.clips = None;
                self.type_into(|_| Some(text.clone()));
            }
            Some(clips::Request::AskAi(text)) => self.ask_ai(&text),
            Some(clips::Request::Coprocess(command)) => {
                self.clips = None;
                self.start_coprocess(&command);
            }
            Some(clips::Request::Annotate(text)) => {
                self.clips = None;
                if let Some((id, start, end)) = self.annotating.take() {
                    if let Some(pane) = self.pane_by_id(id) {
                        if pane.term.annotate(start, end, &text) {
                            pane.unsaved = true;
                        }
                    }
                }
                self.note_hover = None;
            }
            Some(request @ clips::Request::Go(_)) => {
                self.clips = None;
                self.clip_request = Some(request);
            }
            Some(request) => self.clip_request = Some(request),
            None => {}
        }
    }

    /// Open Ask AI, or close it.
    fn toggle_ask_ai(&mut self) {
        if self.clips.as_ref().is_some_and(|panel| panel.mode == clips::Mode::Ai) {
            self.clips = None;
            self.ai_serial += 1;
            self.window.request_redraw();
            return;
        }
        let settings = self.cfg().ai();
        let intro = match settings.unavailable() {
            Some(why) => why.to_string(),
            None => format!("{} suggests a command; it is typed at the prompt for you to run, never run for you.", settings.provider.short()),
        };
        let mut panel = clips::Panel::new(clips::Mode::Ai, &clips::History::default(), &clips::Book::default(), None);
        panel.naming = Some(intro);
        (self.picker, self.passwords, self.arranger) = (None, None, None);
        self.clips = Some(panel);
        self.reset_blink();
        self.window.request_redraw();
    }

    /// Send what was asked, with as much about the session as the
    /// settings allow; the answer comes back as a `UserEvent::Ai`.
    fn ask_ai(&mut self, ask: &str) {
        let settings = self.cfg().ai();
        let focus = self.tabs.get(self.active).map(|tab| tab.focus);
        let context = focus.map(|id| self.ai_context(id, settings.share)).unwrap_or_default();
        let key = ai::keys::get(settings.provider);
        let request = ai::command_request(&settings, key.as_deref(), ask, &context);
        let debug = std::env::var_os("ZERO_DEBUG").is_some();
        let Some(panel) = self.clips.as_mut().filter(|p| p.mode == clips::Mode::Ai) else { return };
        panel.answer = None;
        match request {
            Err(e) => panel.naming = Some(e),
            Ok(request) => {
                if debug {
                    // Never the headers: they hold the key.
                    eprintln!("ask ai: {} model {:?}\n{}", request.url, request.body["model"], ai::command_message(&settings, ask, &context));
                }
                panel.busy = true;
                panel.naming = Some(format!("Asking {}\u{2026}", settings.provider.short()));
                self.ai_serial += 1;
                let (serial, proxy, window) = (self.ai_serial, self.proxy.clone(), self.window.id());
                std::thread::spawn(move || {
                    let answer = ai::send(&request);
                    let _ = proxy.send_event(UserEvent::Ai(window, serial, answer));
                });
            }
        }
        self.window.request_redraw();
    }

    /// What the AI may be told about pane `id`: its shell and OS always,
    /// and as much more as `share` allows.
    fn ai_context(&self, id: usize, share: ai::Share) -> ai::Context {
        let mut context = ai::Context {
            shell: std::env::var("SHELL").ok().and_then(|s| s.rsplit('/').next().map(str::to_string)).unwrap_or_else(|| "sh".into()),
            os: if cfg!(target_os = "macos") { "macOS".into() } else { std::env::consts::OS.into() },
            ..ai::Context::default()
        };
        let Some(pane) = self.tabs.iter().flat_map(|t| &t.panes).find(|p| p.id == id) else { return context };
        if share != ai::Share::Nothing {
            context.dir = scripting::pane_cwd(pane);
            context.last = pane.term.marks.iter().rev().find(|m| m.end.is_some()).and_then(|m| Some((m.command.clone()?, m.exit)));
        }
        if share == ai::Share::Screen {
            context.screen = Some(screen_text(&pane.term, 40)).filter(|s| !s.is_empty());
        }
        context
    }

    // ---- AI suggestions while typing ----------------------------------------

    /// Look at what is being typed in the focused pane: keep a suggestion
    /// that still fits, and once typing pauses ask for a new one. Returns
    /// when to look again.
    fn suggest_tick(&mut self, now: Instant) -> Option<Instant> {
        let settings = self.cfg().ai();
        if !settings.suggest || settings.unavailable().is_some() {
            self.ghost = None;
            return None;
        }
        let Some(pane) = self.tabs.get(self.active).and_then(|tab| tab.panes.iter().find(|p| p.id == tab.focus)) else { return None };
        let line = suggestable(pane);
        let id = pane.id;
        if line.as_deref() != self.suggest_seen.as_deref() || self.suggest_pane != id {
            // Typing goes on: a suggestion that still continues it stays.
            self.ghost = match (&self.ghost, &line) {
                (Some((pane, asked, rest)), Some(now_line)) if *pane == id => {
                    let whole = format!("{asked}{rest}");
                    whole.strip_prefix(now_line.as_str()).filter(|r| !r.is_empty()).map(|r| (id, now_line.clone(), r.to_string()))
                }
                _ => None,
            };
            self.suggest_seen = line.clone();
            self.suggest_pane = id;
            self.suggest_due = line.as_ref().filter(|l| l.trim().len() >= 2 && self.ghost.is_none()).map(|_| now + Duration::from_millis(650));
            self.window.request_redraw();
        }
        let due = self.suggest_due?;
        if now < due {
            return Some(due);
        }
        self.suggest_due = None;
        let line = line?;
        if let Some((_, rest)) = self.suggest_cache.iter().find(|(asked, _)| *asked == line) {
            self.ghost = Some((id, line.clone(), rest.clone())).filter(|(_, _, rest)| !rest.is_empty());
            self.window.request_redraw();
            return None;
        }
        let context = self.ai_context(id, settings.share);
        let request = ai::single(&settings, ai::keys::get(settings.provider).as_deref(), "You complete shell command lines.", &ai::suggest_message(&settings, &line, &context));
        let Ok(request) = request else { return None };
        self.suggest_serial += 1;
        let (serial, proxy, window) = (self.suggest_serial, self.proxy.clone(), self.window.id());
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("suggest: asking about {line:?}");
        }
        std::thread::spawn(move || {
            let answer = ai::send_text(&request);
            let _ = proxy.send_event(UserEvent::Suggested(window, serial, line, answer));
        });
        None
    }

    /// A suggestion arrived: show it if that line is still what is typed.
    fn suggested(&mut self, serial: u64, line: String, answer: Result<String, String>) {
        let rest = match &answer {
            Ok(text) => ai::completion(text, &line).unwrap_or_default(),
            Err(e) => {
                if std::env::var_os("ZERO_DEBUG").is_some() {
                    eprintln!("suggest: {e}");
                }
                return;
            }
        };
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("suggest: {line:?} + {rest:?}");
        }
        self.suggest_cache.retain(|(asked, _)| *asked != line);
        self.suggest_cache.push((line.clone(), rest.clone()));
        if self.suggest_cache.len() > 50 {
            self.suggest_cache.remove(0);
        }
        if serial == self.suggest_serial && self.suggest_seen.as_deref() == Some(line.as_str()) && !rest.is_empty() {
            self.ghost = Some((self.suggest_pane, line, rest));
            self.window.request_redraw();
        }
    }

    /// → at the end of the line takes the suggestion: it is typed, not run.
    fn accept_suggestion(&mut self, event: &KeyEvent, mods: ModifiersState) -> bool {
        if event.logical_key != Key::Named(NamedKey::ArrowRight) || mods.shift_key() || mods.alt_key() || mods.control_key() {
            return false;
        }
        self.take_suggestion()
    }

    /// Type the suggestion showing, if it still fits what is typed.
    fn take_suggestion(&mut self) -> bool {
        let Some((id, line, rest)) = self.ghost.clone() else { return false };
        let Some(pane) = self.focused_pane().filter(|p| p.id == id) else { return false };
        if suggestable(pane).as_deref() != Some(line.as_str()) {
            return false;
        }
        pane.write(rest.into_bytes());
        self.ghost = None;
        self.window.request_redraw();
        true
    }

    /// Show what Ask AI answered, unless it was cancelled meanwhile.
    fn ai_answered(&mut self, serial: u64, answer: Result<ai::Suggestion, String>) {
        if serial != self.ai_serial {
            return;
        }
        let Some(panel) = self.clips.as_mut().filter(|p| p.mode == clips::Mode::Ai) else { return };
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("ask ai: answer {answer:?}");
        }
        panel.busy = false;
        match answer {
            Ok(suggestion) => {
                panel.asked = panel.title.trim().to_string();
                panel.answer = Some((suggestion.command, suggestion.why));
                panel.naming = None;
            }
            Err(e) => panel.naming = Some(e),
        }
        self.reset_blink();
        self.window.request_redraw();
    }

    /// Stop the focused pane's coprocess, or ask for a command to start one.
    fn toggle_coprocess(&mut self) {
        if self.clips.as_ref().is_some_and(|panel| panel.mode == clips::Mode::Coprocess) {
            self.clips = None;
            self.window.request_redraw();
            return;
        }
        let Some(pane) = self.focused_pane() else { return };
        if let Some(mut coproc) = pane.coproc.take() {
            coproc.stop();
            pane.term.notice(&format!("Coprocess `{}` stopped.", coproc.command));
            self.window.request_redraw();
            return;
        }
        if !matches!(pane.io, Io::Pty(_)) || pane.tmux.is_some() {
            return;
        }
        let mut panel = clips::Panel::new(clips::Mode::Coprocess, &clips::History::default(), &clips::Book::default(), None);
        panel.naming = Some("It reads this session's output, and what it prints is typed here.".into());
        panel.title = self.last_coprocess.clone();
        (self.picker, self.passwords, self.arranger) = (None, None, None);
        self.clips = Some(panel);
        self.reset_blink();
        self.window.request_redraw();
    }

    fn start_coprocess(&mut self, command: &str) {
        self.last_coprocess = command.to_string();
        let proxy = self.proxy.clone();
        let window = self.window.id();
        let serial = self.serial;
        let Some(pane) = self.focused_pane() else { return };
        let dir = pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd());
        let env = [("ZERO_PANE".to_string(), api::pane_id(serial, pane.id))];
        let wake = move || {
            let _ = proxy.send_event(UserEvent::Wake(window));
        };
        match coprocess::Coprocess::start(command, dir, &env, wake) {
            Ok(coproc) => pane.coproc = Some(coproc),
            Err(e) => pane.term.notice(&format!("Coprocess `{command}` could not start: {e}")),
        }
        self.window.request_redraw();
    }

    /// Annotate the selected text: ask for the note, showing the one it
    /// has if any. The shortcut again, or Esc, cancels.
    fn start_annotating(&mut self) {
        if self.clips.as_ref().is_some_and(|panel| panel.mode == clips::Mode::Annotate) {
            self.clips = None;
            self.annotating = None;
            self.window.request_redraw();
            return;
        }
        let Some(pane) = self.focused_pane() else { return };
        let chosen = pane.sel.as_ref().filter(|s| s.active && pane.replay.is_none()).map(|s| (s.start.min(s.end), s.start.max(s.end)));
        let Some((start, end)) = chosen.filter(|_| !pane.term.alt) else {
            if std::env::var_os("ZERO_DEBUG").is_some() {
                eprintln!("annotate: nothing selected");
            } else {
                platform::beep();
            }
            return;
        };
        let text = pane.term.selection_text(start, end);
        let existing = pane.term.note_at(start).map(|n| n.text.clone()).unwrap_or_default();
        let id = pane.id;
        let mut panel = clips::Panel::new(clips::Mode::Annotate, &clips::History::default(), &clips::Book::default(), None);
        panel.naming = Some(text);
        panel.title = existing;
        (self.picker, self.passwords, self.arranger) = (None, None, None);
        self.clips = Some(panel);
        self.annotating = Some((id, start, end));
        self.reset_blink();
        self.window.request_redraw();
    }

    /// Handle a key press while the paste history or snippets are open.
    fn clips_key(&mut self, event: &KeyEvent, base: &Key) {
        let mods = self.mods;
        let command = |letter: &str| mods.super_key() && matches!(base, Key::Character(c) if c.eq_ignore_ascii_case(letter));
        let pasted = command("v").then(|| self.clipboard.as_mut().and_then(|c| c.get_text().ok())).flatten();
        let Some(panel) = &mut self.clips else { return };
        let mut request = None;
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if panel.cancel() {
                    self.clips = None;
                }
            }
            Key::Named(NamedKey::ArrowUp) => panel.step(-1),
            Key::Named(NamedKey::ArrowDown) => panel.step(1),
            Key::Named(NamedKey::Tab) => panel.switch(),
            Key::Named(NamedKey::Enter) => request = panel.accept(),
            Key::Named(NamedKey::Backspace) if mods.super_key() => request = panel.delete(),
            Key::Named(NamedKey::Backspace) => panel.backspace(),
            _ if command("s") => panel.save(),
            _ if command("v") => panel.push(pasted.as_deref().and_then(|t| t.lines().next()).unwrap_or("")),
            _ if mods.super_key() || mods.control_key() => {}
            _ => {
                if let Some(text) = &event.text {
                    panel.push(text);
                }
            }
        }
        self.clips_do(request);
        self.reset_blink();
        self.window.request_redraw();
    }

    /// Handle a key press while the arrangements panel is open.
    fn arranger_key(&mut self, event: &KeyEvent) {
        let mods = self.mods;
        let Some(panel) = &mut self.arranger else { return };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.arranger = None,
            Key::Named(NamedKey::ArrowUp) => panel.step(-1),
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::Tab) => panel.step(1),
            Key::Named(NamedKey::Enter) => {
                if let Some(request) = panel.accept() {
                    self.arrange_request = Some(request);
                    self.arranger = None;
                }
            }
            // Cmd+Backspace deletes the selected arrangement, or clears
            // the name being typed.
            Key::Named(NamedKey::Backspace) if mods.super_key() => match panel.delete() {
                Some(request) => self.arrange_request = Some(request),
                None => panel.name.clear(),
            },
            Key::Named(NamedKey::Backspace) => panel.backspace(),
            _ if mods.super_key() || mods.control_key() => {}
            _ => {
                if let Some(text) = &event.text {
                    panel.push(text);
                }
            }
        }
        self.reset_blink();
        self.window.request_redraw();
    }

    /// A new tab with the default profile.
    fn new_tab(&mut self) {
        // In a tmux tab, a new tab is a new tmux window.
        if let Some((link, _)) = self.tmux_front() {
            link.send(tmux::Request::Other, "new-window");
            return;
        }
        self.new_tab_with(self.profiles.default_profile().id);
    }

    fn new_tab_with(&mut self, profile: u32) {
        let cfg = self.profiles.get(profile).clone();
        let Some(pane) = self.spawn_pane(&cfg) else { return };
        let tab = Tab {
            root: Node::Leaf(pane.id),
            focus: pane.id,
            panes: vec![pane],
            broadcast: false, zoomed: false,
            dividers: vec![],
            activity: false,
            bell: false,
            tmux: None,
        };
        let at = if self.tabs.is_empty() { 0 } else { self.active + 1 };
        self.tabs.insert(at, tab);
        self.active = at;
        self.relayout();
    }

    /// Split the focused pane; the new one uses the same profile.
    fn split(&mut self, side: bool) {
        // A tmux pane is split by tmux.
        if let Some((link, _)) = self.tmux_front() {
            if let Some(pane) = self.focused_pane().and_then(|p| p.tmux_pane()) {
                let direction = if side { "-h" } else { "-v" };
                link.send(tmux::Request::Other, &format!("split-window {direction} -t %{pane}"));
            }
            return;
        }
        let cfg = self.applied.clone();
        self.split_with(side, &cfg);
    }

    fn split_with(&mut self, side: bool, cfg: &Config) {
        let Some(pane) = self.spawn_pane(cfg) else { return };
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.zoomed = false;
        if tab.root.split(tab.focus, pane.id, side) {
            tab.focus = pane.id;
            tab.panes.push(pane);
        }
        self.relayout();
    }

    fn close_pane(&mut self, id: usize) {
        match self.pane_by_id(id).map(|p| (&p.io, p.tmux.is_some())) {
            // A tmux pane is closed by tmux, which then tells us.
            Some((Io::Tmux { pane, link, .. }, _)) => {
                link.send(tmux::Request::Other, &format!("kill-pane -t %{pane}"));
                return;
            }
            // Closing the connection detaches; the session lives on.
            Some((_, true)) => self.tmux_detached(id),
            _ => {}
        }
        let Some(ti) = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == id)) else {
            return;
        };
        let tab = &mut self.tabs[ti];
        tab.panes.retain(|p| p.id != id);
        let root = std::mem::replace(&mut tab.root, Node::Leaf(0));
        match root.remove(id) {
            Some(root) => {
                tab.root = root;
                tab.zoomed = false;
                if tab.focus == id {
                    tab.focus = tab.panes.last().map(|p| p.id).unwrap_or(0);
                }
            }
            None => {
                self.tabs.remove(ti);
                if self.tabs.is_empty() {
                    self.close = true;
                    return;
                }
                if self.active > ti || self.active >= self.tabs.len() {
                    self.active = self.active.saturating_sub(1);
                }
            }
        }
        self.drag = Drag::None;
        self.relayout();
    }

    // ---- pane handling: undo close, maximize, swap, move ------------------

    /// How long something closed can still be brought back.
    fn undo_time(&self) -> Duration {
        Duration::from_secs(self.cfg().undo_close_seconds as u64)
    }

    /// Take a pane out of its tab without closing it. `None` if it is the
    /// tab's only pane, or tmux's.
    fn detach_pane(&mut self, id: usize) -> Option<(Pane, Node)> {
        let ti = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == id))?;
        let tab = &mut self.tabs[ti];
        let ours = tab.tmux.is_none() && tab.panes.iter().all(|p| p.tmux.is_none() && matches!(p.io, Io::Pty(_)));
        if tab.panes.len() < 2 || !ours {
            return None;
        }
        let before = tab.root.clone();
        let at = tab.panes.iter().position(|p| p.id == id)?;
        let pane = tab.panes.remove(at);
        let root = std::mem::replace(&mut tab.root, Node::Leaf(0));
        tab.root = root.remove(id)?;
        tab.zoomed = false;
        if tab.focus == id {
            tab.focus = tab.panes.last().map(|p| p.id).unwrap_or(0);
        }
        self.drag = Drag::None;
        Some((pane, before))
    }

    /// Close a pane because the user asked: it can be brought back for a
    /// few seconds (Cmd+Z), still running.
    fn close_pane_by_user(&mut self, id: usize) {
        let time = self.undo_time();
        let Some(ti) = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == id)) else { return };
        if time.is_zero() {
            return self.close_pane(id);
        }
        if self.tabs[ti].panes.len() == 1 {
            return self.close_tab_by_user(ti);
        }
        match self.detach_pane(id) {
            Some((pane, before)) => {
                self.closed.push((Instant::now() + time, Closed::Pane { pane, before }));
                self.relayout();
            }
            None => self.close_pane(id),
        }
    }

    /// Close a tab because the user asked; likewise. The window's last tab
    /// closes the window, which cannot be undone.
    fn close_tab_by_user(&mut self, index: usize) {
        let time = self.undo_time();
        let Some(tab) = self.tabs.get(index) else { return };
        let ours = tab.tmux.is_none() && tab.panes.iter().all(|p| p.tmux.is_none() && matches!(p.io, Io::Pty(_)));
        if time.is_zero() || !ours || self.tabs.len() < 2 {
            return self.close_tab(index);
        }
        let tab = self.tabs.remove(index);
        self.closed.push((Instant::now() + time, Closed::Tab { tab, index }));
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        let active = &mut self.tabs[self.active];
        (active.activity, active.bell) = (false, false);
        self.drag = Drag::None;
        self.relayout();
    }

    /// Bring back what was closed last, where it was. Returns whether
    /// there was anything.
    fn undo_close(&mut self) -> bool {
        let Some((_, closed)) = self.closed.pop() else { return false };
        match closed {
            Closed::Tab { tab, index } => {
                let at = index.min(self.tabs.len());
                self.tabs.insert(at, tab);
                self.active = at;
            }
            Closed::Pane { mut pane, before } => {
                let id = pane.id;
                pane.unsaved = true;
                let others: Vec<usize> = before.leaves().into_iter().filter(|leaf| *leaf != id).collect();
                // Its tab, if that is still as it was left: the splits go
                // back exactly. If it has changed since, the pane splits
                // off the focused one; if it has gone, it gets a tab.
                let same = self.tabs.iter().position(|tab| tab.root.leaves() == others);
                let near = self.tabs.iter().position(|tab| tab.panes.iter().any(|p| others.contains(&p.id)));
                match (same, near) {
                    (Some(ti), _) => {
                        let tab = &mut self.tabs[ti];
                        (tab.root, tab.focus, tab.zoomed) = (before, id, false);
                        tab.panes.push(pane);
                        self.active = ti;
                    }
                    (None, Some(ti)) => {
                        let tab = &mut self.tabs[ti];
                        tab.root.split(tab.focus, id, true);
                        (tab.focus, tab.zoomed) = (id, false);
                        tab.panes.push(pane);
                        self.active = ti;
                    }
                    (None, None) => {
                        let at = (self.active + 1).min(self.tabs.len());
                        self.tabs.insert(at, Tab { root: Node::Leaf(id), panes: vec![pane], focus: id, dividers: vec![], activity: false, bell: false, tmux: None, broadcast: false, zoomed: false });
                        self.active = at;
                    }
                }
            }
        }
        self.relayout();
        self.after_focus_change();
        // What it printed meanwhile is still waiting to be read.
        self.on_wake();
        true
    }

    /// Let go of what was closed too long ago to bring back. Returns when
    /// the next one's time is up.
    fn closed_tick(&mut self, now: Instant) -> Option<Instant> {
        self.closed.retain(|(until, _)| *until > now);
        self.closed.iter().map(|(until, _)| *until).min()
    }

    /// Give the focused pane the whole tab, or put the others back.
    fn toggle_zoom(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        tab.zoomed = !tab.zoomed && tab.panes.len() > 1;
        self.relayout();
        self.window.request_redraw();
    }

    /// Put the front tab's panes back side by side, if one is maximized.
    fn unzoom(&mut self) {
        if let Some(tab) = self.tabs.get_mut(self.active).filter(|tab| tab.zoomed) {
            tab.zoomed = false;
            self.relayout();
        }
    }

    /// The focused pane changes places with the one next to it that way.
    fn swap_direction(&mut self, dx: f32, dy: f32) {
        self.unzoom();
        let Some(other) = self.neighbour(dx, dy) else { return };
        let Some(tab) = self.tabs.get_mut(self.active).filter(|tab| tab.tmux.is_none()) else { return };
        tab.root.swap(tab.focus, other);
        self.relayout();
        self.window.request_redraw();
    }

    /// The focused pane leaves its splits for a tab of its own.
    fn move_pane_to_tab(&mut self) {
        let Some(id) = self.focused_pane().map(|p| p.id) else { return };
        let Some((pane, _)) = self.detach_pane(id) else { return };
        let at = (self.active + 1).min(self.tabs.len());
        self.tabs.insert(at, Tab { root: Node::Leaf(id), panes: vec![pane], focus: id, dividers: vec![], activity: false, bell: false, tmux: None, broadcast: false, zoomed: false });
        self.active = at;
        self.relayout();
        self.after_focus_change();
    }

    fn select_tab(&mut self, index: usize) {
        if index < self.tabs.len() && index != self.active {
            self.active = index;
            self.tabs[index].activity = false;
            self.tabs[index].bell = false;
            self.drag = Drag::None;
            self.tmux_focus();
            // The tab may use another profile, or need the window's new size.
            self.relayout();
        }
    }

    /// Close a whole tab and every pane in it.
    fn close_tab(&mut self, mut index: usize) {
        let Some(tab) = self.tabs.get(index) else { return };
        // A tmux window is closed by tmux.
        if let Some((gateway, window)) = tab.tmux {
            if let Some(client) = self.pane_by_id(gateway).and_then(|p| p.tmux.as_ref()) {
                client.link.send(tmux::Request::Other, &format!("kill-window -t @{window}"));
            }
            return;
        }
        // Closing a tab that holds a tmux connection detaches first.
        let gateways: Vec<usize> = tab.panes.iter().filter(|p| p.tmux.is_some()).map(|p| p.id).collect();
        if let Some(first) = tab.panes.first().map(|p| p.id) {
            for gateway in gateways {
                self.tmux_detached(gateway);
            }
            let Some(found) = self.tabs.iter().position(|t| t.panes.iter().any(|p| p.id == first)) else { return };
            index = found;
        }
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.close = true;
            return;
        }
        if self.active > index || self.active >= self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        let active = &mut self.tabs[self.active];
        active.activity = false;
        active.bell = false;
        self.drag = Drag::None;
        self.relayout();
    }

    /// Move a tab to another position in the bar.
    fn move_tab(&mut self, from: usize, to: usize) {
        if from == to || from >= self.tabs.len() || to >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        // Keep the same tab selected.
        self.active = if self.active == from {
            to
        } else if from < self.active && self.active <= to {
            self.active - 1
        } else if to <= self.active && self.active < from {
            self.active + 1
        } else {
            self.active
        };
        self.window.request_redraw();
    }

    fn cycle_tab(&mut self, delta: isize) {
        let n = self.tabs.len() as isize;
        self.select_tab((self.active as isize + delta).rem_euclid(n) as usize);
    }

    fn cycle_pane(&mut self, delta: isize) {
        self.unzoom();
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let mut order = Vec::new();
        tab.root.layout(Rect::default(), 0.0, &mut order, &mut vec![], &mut vec![]);
        if let Some(i) = order.iter().position(|(id, _)| *id == tab.focus) {
            let n = order.len() as isize;
            tab.focus = order[(i as isize + delta).rem_euclid(n) as usize].0;
        }
        self.after_focus_change();
    }

    fn focus_direction(&mut self, dx: f32, dy: f32) {
        self.unzoom();
        if let (Some(id), Some(tab)) = (self.neighbour(dx, dy), self.tabs.get_mut(self.active)) {
            tab.focus = id;
        }
        self.after_focus_change();
    }

    /// The pane next to the focused one in a direction.
    fn neighbour(&mut self, dx: f32, dy: f32) -> Option<usize> {
        let tab = self.tabs.get_mut(self.active)?;
        let cur = tab.focused().map(|p| p.rect.center())?;
        let best = tab
            .panes
            .iter()
            .filter(|p| p.id != tab.focus)
            .filter_map(|p| {
                let c = p.rect.center();
                let (vx, vy) = (c.0 - cur.0, c.1 - cur.1);
                let along = vx * dx + vy * dy;
                let across = (vx * dy).abs() + (vy * dx).abs();
                (along > 1.0).then_some((p.id, along + 2.0 * across))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        best.map(|(id, _)| id)
    }

    fn after_focus_change(&mut self) {
        self.tmux_focus();
        // The window follows the focused pane's profile.
        self.sync_profile();
        self.reset_blink();
        self.sync_title();
        self.window.request_redraw();
    }

    fn focused_pane(&mut self) -> Option<&mut Pane> {
        self.tabs.get_mut(self.active)?.focused()
    }

    fn tab_bar_height(&self) -> f32 {
        (tabbar::HEIGHT_PT * self.gpu.scale).round()
    }

    /// Whether the tabs live in the window's title bar (Minimal theme).
    fn titlebar_tabs(&self) -> bool {
        // The hotkey window has no title bar to put them in.
        cfg!(target_os = "macos") && self.cfg().tabs_in_titlebar && !self.hotkey
    }

    /// Put the hotkey window across the top of the screen and show it.
    fn show_hotkey_window(&mut self) {
        let monitor = self.window.current_monitor().or_else(|| self.window.primary_monitor());
        if let Some(monitor) = monitor {
            let (size, origin, scale) = (monitor.size(), monitor.position(), monitor.scale_factor());
            // Below the menu bar, which would otherwise cover the top.
            let top = (platform::menu_bar_height() * scale).round() as i32;
            let share = (self.cfg().hotkey_height / 100.0).clamp(0.1, 1.0) as f64;
            let height = ((size.height as f64 - top as f64) * share).round().max(120.0) as u32;
            self.slide_rest = (origin.x, origin.y + top);
            self.slide_full = PhysicalSize::new(size.width, height);
        }
        self.shown = Some(Instant::now());
        self.wants_hide = false;
        // Lay everything out at the full size first; the slide then only
        // changes how much of the window there is.
        let before = self.slide;
        (self.slide, self.slide_to) = (1.0, 1.0);
        self.apply_slide();
        // (The window system may confirm the new size only later.)
        self.resize(self.slide_full);
        // Slide down from the top (from wherever it had got to, if it was
        // on its way out), or simply appear.
        self.slide = if self.cfg().hotkey_animate { before } else { 1.0 };
        self.slide_at = Instant::now();
        self.apply_slide();
        self.window.set_visible(true);
        self.window.focus_window();
        self.window.request_redraw();
    }

    fn hide_hotkey_window(&mut self) {
        self.shown = None;
        self.wants_hide = false;
        self.slide_to = 0.0;
        self.slide_at = Instant::now();
        // Nothing to slide if it is not animated, or had not come down yet.
        if !self.cfg().hotkey_animate || self.slide == 0.0 {
            self.slide = 0.0;
            self.window.set_visible(false);
        }
    }

    /// Give the hotkey window the height its slide has got to: a sliver
    /// under the menu bar at 0, its full height at 1, easing out in
    /// between and fading with it. Its top edge stays put (macOS will not
    /// move a window that has the keyboard above the screen), and the
    /// contents are drawn shifted up, so they look like they slide down.
    fn apply_slide(&mut self) {
        let eased = 1.0 - (1.0 - self.slide).powi(3);
        let (x, y) = self.slide_rest;
        let full = self.slide_full;
        let height = ((eased * full.height as f32).round() as u32).clamp(1, full.height.max(1));
        if let Some(actual) = self.window.request_inner_size(PhysicalSize::new(full.width, height)) {
            self.resize(actual);
        }
        // Placed after sizing: macOS resizes from the bottom-left corner.
        self.window.set_outer_position(PhysicalPosition::new(x, y));
        // Invisible before it starts to move, then fading in as it slides.
        let alpha = if self.slide == 0.0 { 0.0 } else { 0.25 + 0.75 * eased as f64 };
        platform::set_alpha(&self.window, alpha);
        if std::env::var_os("ZERO_SLIDE_LOG").is_some() {
            let got = (self.window.outer_position().ok().map(|p| p.y), self.window.inner_size().height);
            let grid = self.tabs.first().and_then(|t| t.panes.first()).map(|p| (p.term.cols, p.term.rows));
            eprintln!("slide {:.2}: height {height}, got (y, h) {got:?}, focused {}, grid {grid:?}", self.slide, self.focused);
        }
    }

    /// How far up the contents are drawn while the hotkey window is not
    /// yet at its full height, in pixels.
    fn slide_shift(&self) -> f32 {
        if !self.hotkey {
            return 0.0;
        }
        (self.slide_full.height as f32 - self.config.height as f32).max(0.0)
    }

    /// Advance the slide. Returns whether it is still moving.
    fn slide_step(&mut self, now: Instant) -> bool {
        /// How long the window takes to slide all the way.
        const SLIDE: Duration = Duration::from_millis(160);
        if !self.hotkey || self.slide == self.slide_to {
            return false;
        }
        // Moving a window while macOS is still handing it the keyboard
        // makes it lose the keyboard again, so the slide in waits until the
        // window has had the focus for a moment (measured: 30 ms is enough).
        // It waits nearly transparent, and for half a second at most.
        let arriving = self.slide_to == 1.0 && self.slide == 0.0;
        let waited = self.shown.map_or(Duration::MAX, |at| now.duration_since(at));
        let settled = self.focused_at.is_some_and(|at| now.duration_since(at) >= Duration::from_millis(SETTLE_MS));
        if arriving && !settled && waited < Duration::from_millis(500) {
            self.slide_at = now;
            return true;
        }
        // A long gap (the window was just created) must not skip the slide.
        let elapsed = now.duration_since(self.slide_at).min(Duration::from_millis(34));
        let step = elapsed.as_secs_f32() / SLIDE.as_secs_f32();
        self.slide_at = now;
        self.slide = if self.slide_to > self.slide {
            (self.slide + step).min(self.slide_to)
        } else {
            (self.slide - step).max(self.slide_to)
        };
        self.apply_slide();
        if self.slide == 0.0 {
            // Slid away completely.
            self.window.set_visible(false);
        } else if self.slide == 1.0 {
            // Fully down: make sure everything fits the window as it is.
            self.resize(self.window.inner_size());
        }
        self.slide != self.slide_to
    }

    /// Where the tab bar is drawn, if it is showing.
    fn tab_bar(&self) -> Option<Rect> {
        let h = self.tab_bar_height();
        if self.titlebar_tabs() {
            // The bar *is* the title bar, so it is always there, at the top.
            return Some(Rect { x: 0.0, y: 0.0, w: self.config.width as f32, h });
        }
        if self.tabs.len() <= 1 && !self.cfg().tab_bar_always {
            return None;
        }
        let y = if self.cfg().tab_bar_bottom { self.config.height as f32 - h } else { 0.0 };
        Some(Rect { x: 0.0, y, w: self.config.width as f32, h })
    }

    fn status_bar_height(&self) -> f32 {
        (statusbar::HEIGHT_PT * self.gpu.scale).round()
    }

    /// Where the status bar is drawn, if it is showing: along the bottom
    /// or the top, inside the tab bar if that is on the same side.
    fn status_bar(&self) -> Option<Rect> {
        if !self.cfg().status_bar {
            return None;
        }
        let h = self.status_bar_height();
        let tabs = self.tab_bar();
        let y = if self.cfg().status_bar_top {
            tabs.filter(|bar| bar.y == 0.0).map_or(0.0, |bar| bar.h)
        } else {
            self.config.height as f32 - h - tabs.filter(|bar| bar.y > 0.0).map_or(0.0, |bar| bar.h)
        };
        Some(Rect { x: 0.0, y, w: self.config.width as f32, h })
    }

    /// What the status bar says now, about the focused pane and the
    /// machine.
    fn status_items(&mut self, now: Instant) -> Vec<Option<String>> {
        let components = statusbar::parse(&self.cfg().status_bar_components);
        let Some(pane) = self.tabs.get(self.active).and_then(|t| t.panes.iter().find(|p| p.id == t.focus)) else {
            return Vec::new();
        };
        let cwd = pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd());
        let job = match &pane.io {
            Io::Pty(pty) => pty.foreground(),
            Io::Tmux { .. } => None,
        };
        self.system.refresh(&components, cwd.as_deref(), now);
        let context = statusbar::Context {
            cwd: cwd.as_deref(),
            job,
            host: pane.term.host.as_deref(),
            size: (pane.term.cols, pane.term.rows),
        };
        statusbar::items(&components, &context, &self.system)
    }

    /// Automatic profile switching, once output has settled: each pane
    /// whose user, host, directory or job changed takes on the profile with
    /// the best-matching rules, or goes back to its own. Returns when to
    /// call again.
    fn switch_tick(&mut self, now: Instant) -> Option<Instant> {
        let due = self.switch_due?;
        if now < due {
            return Some(due);
        }
        self.switch_due = None;
        let home_dir = std::env::var("HOME").unwrap_or_default();
        let rules: Vec<(u32, Vec<autoswitch::Rule>)> = self
            .profiles
            .profiles
            .iter()
            .map(|p| (p.id, autoswitch::parse_list(&p.switch_rules, &home_dir)))
            .filter(|(_, rules)| !rules.is_empty())
            .collect();
        let mut changed = false;
        for pane in self.tabs.iter_mut().flat_map(|tab| &mut tab.panes) {
            if rules.is_empty() && pane.home.is_none() {
                continue;
            }
            let job = match &pane.io {
                Io::Pty(pty) => pty.foreground(),
                Io::Tmux { .. } => None,
            };
            // Without shell integration's word, this machine and its user.
            let local = pane.term.host.is_none();
            let facts = autoswitch::Facts {
                user: pane.term.user.clone().or_else(|| local.then(|| std::env::var("USER").ok()).flatten()),
                host: pane.term.host.clone().or_else(|| statusbar::host_name()),
                dir: scripting::pane_cwd(pane),
                job,
            };
            if facts == pane.facts {
                continue;
            }
            pane.facts = facts;
            let own = pane.home.unwrap_or(pane.profile);
            let wanted = autoswitch::choose(&rules, &pane.facts).unwrap_or(own);
            if std::env::var_os("ZERO_DEBUG").is_some() {
                eprintln!("autoswitch: pane {} {:?} -> profile {wanted}", pane.id, pane.facts);
            }
            if wanted != pane.profile {
                pane.home = (wanted != own).then_some(own);
                pane.profile = wanted;
                pane.term.set_scrollback_limit(self.profiles.get(wanted).scrollback);
                changed = true;
            }
        }
        if changed {
            self.relayout();
            self.after_focus_change();
        }
        None
    }

    /// Record the screens that are waiting to be (instant replay). Returns
    /// when to call again, if any still are.
    fn replay_tick(&mut self, now: Instant) -> Option<Instant> {
        if self.replay_due.is_some_and(|due| now >= due) {
            self.replay_due = self
                .tabs
                .iter_mut()
                .flat_map(|tab| &mut tab.panes)
                .filter_map(|pane| pane.recorder.tick(&pane.term, now))
                .min();
        }
        self.replay_due
    }

    /// Start instant replay in the focused pane, at the present, or end it.
    fn toggle_replay(&mut self) {
        let Some(pane) = self.focused_pane() else { return };
        if pane.replay.take().is_some() {
            pane.sel = None;
        } else {
            // The present is the last frame.
            pane.recorder.capture(&pane.term, Instant::now());
            if let Some(last) = pane.recorder.len().checked_sub(1) {
                pane.copy = None;
                pane.term.scroll_to_bottom();
                pane.show_frame(last);
            }
        }
        self.window.request_redraw();
    }

    /// Move through the recording: by `delta` frames, or to its start or
    /// end for a very large one.
    fn replay_step(&mut self, delta: i64) {
        let Some(pane) = self.focused_pane() else { return };
        let Some(at) = pane.replay.as_ref().and_then(|replay| pane.recorder.index_of(replay.serial)) else { return };
        let last = pane.recorder.len().saturating_sub(1) as i64;
        let to = (at as i64).saturating_add(delta).clamp(0, last) as usize;
        pane.show_frame(to);
        self.window.request_redraw();
    }

    /// Handle a key press during instant replay. Returns false if the
    /// focused pane is not replaying.
    fn replay_key(&mut self, event: &KeyEvent) -> bool {
        if self.focused_pane().is_none_or(|p| p.replay.is_none()) {
            return false;
        }
        let stride = if self.mods.shift_key() { 10 } else { 1 };
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => self.replay_step(-stride),
            Key::Named(NamedKey::ArrowRight) => self.replay_step(stride),
            Key::Named(NamedKey::Home) => self.replay_step(i64::MIN / 2),
            Key::Named(NamedKey::End) => self.replay_step(i64::MAX / 2),
            Key::Named(NamedKey::Escape | NamedKey::Enter) => self.toggle_replay(),
            Key::Character(c) if c.as_str() == "q" => self.toggle_replay(),
            // Nothing else is typed into the past, or the present.
            _ => {}
        }
        true
    }

    /// Look at the status bar's sources again; redraw if it would read
    /// differently. Returns when to look next, if the bar is showing.
    fn status_tick(&mut self, now: Instant) -> Option<Instant> {
        let hidden = self.hotkey && self.shown.is_none();
        if hidden || self.status_bar().is_none() {
            return None;
        }
        if now >= self.status_at {
            self.status_at = now + Duration::from_secs(1);
            if self.status_items(now) != self.status_shown {
                self.window.request_redraw();
            }
        }
        Some(self.status_at)
    }

    fn tab_geometry(&self) -> Option<tabbar::Geometry> {
        // In the title bar the traffic lights need room, except in full
        // screen where they are hidden.
        let inset = if self.titlebar_tabs() && self.window.fullscreen().is_none() {
            (tabbar::TITLEBAR_INSET_PT * self.gpu.scale).round()
        } else {
            0.0
        };
        self.tab_bar().map(|bar| tabbar::Geometry::new(bar, self.tabs.len(), self.gpu.scale, inset))
    }

    /// Recompute pane rectangles and resize terminals/PTYs to match.
    /// The window less its tab bar and status bar.
    fn bars_area(&self) -> Rect {
        let (width, height) = (self.config.width as f32, self.config.height as f32);
        let mut area = Rect { x: 0.0, y: 0.0, w: width, h: height };
        for bar in [self.tab_bar(), self.status_bar()].into_iter().flatten() {
            area.h = (area.h - bar.h).max(1.0);
            if bar.y <= area.y {
                area.y += bar.h;
            }
        }
        area
    }

    /// Where the toolbelt is, while it shows.
    fn belt_rect(&self) -> Option<Rect> {
        self.belt.as_ref()?;
        let area = self.bars_area();
        let w = toolbelt::width(self.config.width as f32, self.gpu.scale);
        Some(Rect { x: area.x + area.w - w, w, ..area })
    }

    fn toggle_toolbelt(&mut self) {
        self.belt = match self.belt.take() {
            Some(_) => None,
            None => Some(toolbelt::Belt::default()),
        };
        self.belt_due = Instant::now();
        self.relayout();
        self.window.request_redraw();
    }

    /// What the toolbelt shows of the focused pane: its jobs, now and then,
    /// and its notes. Returns when to look again.
    fn belt_tick(&mut self, now: Instant) -> Option<Instant> {
        self.belt.as_ref()?;
        if now < self.belt_due {
            return Some(self.belt_due);
        }
        self.belt_due = now + Duration::from_secs(1);
        let (jobs, notes) = match self.tabs.get(self.active).and_then(|tab| tab.panes.iter().find(|p| p.id == tab.focus)) {
            Some(pane) => {
                let jobs = match &pane.io {
                    Io::Pty(pty) => pty.jobs(8),
                    Io::Tmux { .. } => Vec::new(),
                };
                let spans = pane.term.note_spans();
                let notes = pane.term.notes.iter().zip(&spans).rev().map(|(note, (a, b))| {
                    let quote: String = pane.term.selection_text(*a, *b).chars().take(80).collect();
                    (note.line, note.text.clone(), quote)
                });
                (jobs, notes.collect())
            }
            None => (Vec::new(), Vec::new()),
        };
        let belt = self.belt.as_mut()?;
        if belt.jobs != jobs || belt.notes != notes {
            (belt.jobs, belt.notes) = (jobs, notes);
            self.window.request_redraw();
        }
        Some(self.belt_due)
    }

    /// A click on a toolbelt entry.
    fn belt_click(&mut self, item: toolbelt::Item) {
        match item {
            toolbelt::Item::Job(..) => {}
            toolbelt::Item::Note { line, .. } => {
                if let Some(pane) = self.focused_pane() {
                    pane.term.reveal_line(line);
                }
            }
            // Typed at the prompt, not run.
            toolbelt::Item::Dir(dir) => {
                let text = format!("cd {}", editor::quote(&dir));
                self.type_into(|_| Some(text.clone()));
            }
            toolbelt::Item::Command(command) => {
                self.type_into(|_| Some(command.clone()));
            }
        }
        self.window.request_redraw();
    }

    fn relayout(&mut self) {
        // While the hotkey window is sliding or hidden, its surface is not
        // the size its terminals are laid out for; it is laid out again
        // when it is next fully down.
        if self.hotkey && (self.slide < 1.0 || self.slide_to < 1.0) {
            return;
        }
        self.sync_profile();
        // The bars take their strips and the toolbelt its column; the
        // panes share the rest.
        let mut area = self.bars_area();
        if let Some(belt) = self.belt_rect() {
            area.w = (area.w - belt.w).max(1.0);
        }
        let gap = self.gpu.scale.round().max(1.0);
        let (profiles, gpu) = (&self.profiles, &mut self.gpu);
        for tab in &mut self.tabs {
            let mut rects = Vec::new();
            tab.dividers.clear();
            tab.root.layout(area, gap, &mut rects, &mut tab.dividers, &mut Vec::new());
            // A maximized pane has all the room; the others keep their
            // sizes, out of sight.
            tab.zoomed &= tab.panes.len() > 1;
            let (zoomed, focus) = (tab.zoomed, tab.focus);
            if zoomed {
                tab.dividers.clear();
            }
            for (id, rect) in rects {
                let Some(pane) = tab.pane(id) else { continue };
                let rect = match (zoomed, id == focus) {
                    (false, _) => rect,
                    (true, true) => area,
                    (true, false) => {
                        pane.rect = Rect::default();
                        continue;
                    }
                };
                pane.rect = rect;
                // Each pane is measured with its own profile's font.
                gpu.use_config(profiles.get(pane.profile));
                pane.cell = (gpu.cell_w, gpu.cell_h);
                pane.origin = gpu.grid_origin(rect);
                (pane.term.cell_px, pane.term.px_scale) = (pane.cell, gpu.scale);
                let (cols, rows) = gpu.grid_size(rect);
                // A tmux pane is whatever size tmux made it.
                let ours = matches!(pane.io, Io::Pty(_));
                if ours && (cols, rows) != (pane.term.cols, pane.term.rows) {
                    pane.term.resize(cols, rows);
                    pane.resize(cols, rows);
                    // Text has moved: positions held from before are stale.
                    pane.sel = None;
                    self.link = None;
                    if let Some(search) = &mut pane.search {
                        search.invalidate();
                    }
                }
            }
        }
        // Tell each attached tmux how much room its windows have. A column
        // is held back: tmux separates panes by one cell, we by padding.
        for pane in self.tabs.iter_mut().flat_map(|t| &mut t.panes) {
            let Some(client) = &mut pane.tmux else { continue };
            gpu.use_config(profiles.get(pane.profile));
            let (cols, rows) = gpu.grid_size(area);
            let size = (cols.saturating_sub(1).max(20), rows.max(5));
            if size != client.size {
                client.size = size;
                client.link.send(tmux::Request::Other, &format!("refresh-client -C {},{}", size.0, size.1));
            }
        }
        self.sync_profile();
        self.sync_title();
        self.window.request_redraw();
    }

    fn sync_title(&mut self) {
        let pane = self.tabs.get(self.active).and_then(|tab| tab.panes.iter().find(|p| p.id == tab.focus));
        let title = match pane {
            Some(p) => p.display_title(self.profiles.get(p.profile)),
            None => return,
        };
        if title != self.shown_title {
            self.window.set_title(&title);
            self.shown_title = title;
        }
    }

    fn reset_blink(&mut self) {
        self.blink_on = true;
        self.next_blink = Instant::now() + BLINK;
    }

    /// Make every pane's text `zoom` points bigger than its profile says.
    fn set_zoom(&mut self, zoom: f32) {
        let scale = self.window.scale_factor() as f32;
        self.gpu.resize_fonts(zoom.clamp(-12.0, 48.0), scale);
        self.relayout();
    }

    fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.gpu.device, &self.config);
        // While the hotkey window slides, only the window changes height:
        // the terminals keep the size they have when it is fully down.
        if self.hotkey && (self.slide < 1.0 || self.slide_to < 1.0) {
            self.window.request_redraw();
            return;
        }
        self.relayout();
    }

    // ---- PTY output -------------------------------------------------------

    fn on_wake(&mut self) {
        let mut closed = Vec::new();
        let mut more = false;
        let mut bell = false;
        // What triggers asked for: a beep, notifications, and commands with
        // the directory to run them in.
        let mut ring = false;
        let mut notes: Vec<String> = Vec::new();
        let mut commands: Vec<(String, Vec<String>, Option<PathBuf>)> = Vec::new();
        let mut tmux_work: Vec<(usize, Vec<u8>, bool)> = Vec::new();
        let active = self.active;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let background = index != active;
            for pane in &mut tab.panes {
                let mut budget = 32;
                let mut fed = false;
                // tmux panes are fed from their connection instead.
                let Io::Pty(pty) = &pane.io else { continue };
                loop {
                    match pty.rx.try_recv() {
                        Ok(PtyMsg::Data(data)) => {
                            if let Some(coproc) = &mut pane.coproc {
                                coproc.feed(&data);
                            }
                            pane.term.feed(&data);
                            fed = true;
                            pane.unsaved = true;
                            if let Some(search) = &mut pane.search {
                                search.invalidate();
                            }
                            tab.activity |= background;
                            budget -= 1;
                            if budget == 0 {
                                more = true;
                                break;
                            }
                        }
                        Ok(PtyMsg::Exit) => {
                            closed.push(pane.id);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if !pane.term.responses.is_empty() {
                    let replies = std::mem::take(&mut pane.term.responses);
                    pane.write(replies);
                }
                // What the coprocess wrote is typed into the session.
                let mut ended = None;
                if let Some(coproc) = &pane.coproc {
                    let mut typed = Vec::new();
                    while let Ok(msg) = coproc.output.try_recv() {
                        match msg {
                            coprocess::Msg::Data(bytes) => typed.extend(bytes),
                            coprocess::Msg::Exit(status) => ended = Some(status),
                        }
                    }
                    if !typed.is_empty() {
                        pane.write(typed);
                    }
                }
                if let Some(status) = ended {
                    let command = pane.coproc.take().map(|c| c.command.clone()).unwrap_or_default();
                    let how = match status {
                        Some(0) | None => "ended".to_string(),
                        Some(code) => format!("ended (exit {code})"),
                    };
                    pane.term.notice(&format!("Coprocess `{command}` {how}."));
                }
                // `tmux -CC` is talking in this pane.
                let term = &mut pane.term;
                if term.tmux_mode || term.tmux_ended || !term.tmux_bytes.is_empty() {
                    let (bytes, ended) = (std::mem::take(&mut term.tmux_bytes), std::mem::take(&mut term.tmux_ended));
                    tmux_work.push((pane.id, bytes, ended));
                }
                // Shell integration: commands that just finished.
                self.ran.append(&mut pane.term.ran);
                for (status, took) in std::mem::take(&mut pane.term.completed) {
                    let in_view = self.focused && !background;
                    let wanted = self.profiles.get(pane.profile).notify_finished;
                    if wanted && !in_view && took >= Duration::from_secs(10) {
                        let how = match status {
                            Some(0) | None => "finished".to_string(),
                            Some(code) => format!("failed (exit {code})"),
                        };
                        let title = pane.display_title(self.profiles.get(pane.profile));
                        notes.push(format!("Command {how} after {}s in {title}", took.as_secs()));
                    }
                }
                if fed {
                    // Instant replay: record the screen, now or shortly.
                    if let Some(due) = pane.recorder.note(&pane.term, Instant::now()) {
                        self.replay_due = Some(self.replay_due.map_or(due, |at| at.min(due)));
                    }
                    // Look again at where it is once the output settles.
                    self.switch_due.get_or_insert(Instant::now() + Duration::from_millis(300));
                    let profile = self.profiles.get(pane.profile).id;
                    let list = self.triggers.get(&profile).map_or(&[][..], |l| l.as_slice());
                    for effect in triggers::run(&mut pane.term, list, &mut pane.fired) {
                        match effect {
                            triggers::Effect::Bell => {
                                ring = true;
                                tab.bell |= background;
                            }
                            triggers::Effect::Send(text) => pane.write(text),
                            triggers::Effect::Notify(text) => notes.push(text),
                            triggers::Effect::Run { command, args } => {
                                let cwd = pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd());
                                commands.push((command, args, cwd));
                            }
                        }
                    }
                }
                if std::mem::take(&mut pane.term.bell) {
                    bell = true;
                    tab.bell |= background;
                }
            }
        }
        for (gateway, bytes, ended) in tmux_work {
            self.tmux_input(gateway, &bytes, ended);
        }
        for id in closed {
            self.close_pane(id);
        }
        if ring {
            platform::beep();
        }
        // A trigger that matches every line of a flood must not start a
        // process per line: at most ten a second per window.
        for (note, command) in notes.into_iter().map(|n| (Some(n), None)).chain(commands.into_iter().map(|c| (None, Some(c)))) {
            if self.spawned.0.elapsed() >= Duration::from_secs(1) {
                self.spawned = (Instant::now(), 0);
            }
            self.spawned.1 += 1;
            if self.spawned.1 > 10 {
                if self.spawned.1 == 11 {
                    eprintln!("zero: triggers are firing too fast; skipping some notifications and commands");
                }
                continue;
            }
            if let Some(note) = note {
                platform::notify(&note);
            }
            if let Some((command, args, cwd)) = command {
                platform::run_command(&command, &args, cwd.as_deref());
            }
        }
        if more {
            // Keep the UI responsive under floods: yield and continue later.
            let _ = self.proxy.send_event(UserEvent::Wake(self.window.id()));
        }
        if bell {
            if self.cfg().audible_bell {
                platform::beep();
            }
            if self.cfg().visual_bell {
                self.flash_until = Some(Instant::now() + BELL_FLASH);
            }
        }
        self.sync_title();
        if self.mods.super_key() {
            // The text under a still pointer may have changed.
            self.update_link();
        }
        self.window.request_redraw();
    }

    // ---- keyboard ---------------------------------------------------------

    fn on_key(&mut self, event: KeyEvent) {
        let pressed = event.state == ElementState::Pressed;
        match event.physical_key {
            PhysicalKey::Code(KeyCode::AltLeft) => self.left_option = pressed,
            PhysicalKey::Code(KeyCode::AltRight) => self.right_option = pressed,
            _ => {}
        }
        if !pressed {
            return;
        }
        // While text is being composed, keys belong to the input method.
        if self.preedit.is_some() {
            return;
        }
        let mut mods = self.mods;
        let base = event.key_without_modifiers();

        let bound = keys::from_event(&base, mods).and_then(|combo| self.bindings.get(&combo).copied());
        // The password manager takes every key while it is open, except
        // its own shortcut and Quit.
        if self.passwords.is_some() && !matches!(bound, Some(Action::Passwords | Action::Quit)) {
            self.passwords_key(&event, &base);
            self.reset_blink();
            self.window.request_redraw();
            return;
        }
        // So does the arrangements panel, while it is open.
        if self.arranger.is_some() && !matches!(bound, Some(Action::Quit)) {
            self.arranger_key(&event);
            return;
        }
        // And the paste history and snippets, except for their shortcuts.
        if self.clips.is_some() && !matches!(bound, Some(Action::Quit | Action::PasteHistory | Action::Snippets | Action::CommandHistory | Action::Autocomplete | Action::OpenQuickly | Action::Annotate | Action::Coprocess | Action::AskAi)) {
            self.clips_key(&event, &base);
            return;
        }
        // The picker takes the keyboard, except to close itself or quit.
        if self.picker.is_some() && !matches!(bound, Some(Action::Profiles | Action::Quit)) {
            self.picker_key(&event, &base);
            return;
        }
        if let Some(action) = bound {
            // A held key must not open or close a stack of windows.
            let once = matches!(action, Action::NewWindow | Action::CloseWindow);
            if !(once && event.repeat) {
                self.run_action(action);
            }
            return;
        }
        if mods.super_key() {
            // Cmd+1..9 select tabs; like iTerm2, Cmd+9 is the last tab.
            if let Key::Character(s) = &base {
                if let Ok(n @ 1..=9) = s.parse::<usize>() {
                    self.select_tab(if n == 9 { self.tabs.len() - 1 } else { n - 1 });
                }
            }
            return;
        }
        // In copy mode Return in the find field goes back to moving the
        // cursor, which is by now on the match.
        if event.logical_key == Key::Named(NamedKey::Enter) && self.copy_find_done() {
            return;
        }
        if self.find_key(&event) {
            return;
        }
        if self.replay_key(&event) {
            return;
        }
        if self.copy_key(&event, &base) {
            return;
        }
        if self.accept_suggestion(&event, mods) {
            return;
        }
        // In the pane tmux is connected through, Esc detaches and nothing
        // else is typed (it would be read as tmux commands).
        if let Some(client) = self.focused_pane().and_then(|p| p.tmux.as_ref()) {
            if event.logical_key == Key::Named(NamedKey::Escape) {
                client.link.send(tmux::Request::Other, "detach");
            }
            return;
        }

        // An Option key that is not acting as Meta just typed a symbol.
        let option_is_meta = match self.cfg().option_meta {
            OptionMeta::Both => true,
            OptionMeta::Neither => false,
            OptionMeta::Left => self.left_option,
            OptionMeta::Right => self.right_option,
        };
        if mods.alt_key() && !option_is_meta && matches!(base, Key::Character(_)) {
            mods.remove(ModifiersState::ALT);
        }

        // Each pane gets the key as its own program wants it (arrow keys
        // differ between a shell and an editor).
        let text = event.text.as_ref().map(|t| t.as_str());
        let sent = self.type_into(|pane| input::encode_key(&event.logical_key, &base, text, mods, pane.term.app_cursor));
        if sent {
            self.reset_blink();
            self.window.request_redraw();
        }
    }

    // ---- broadcast input --------------------------------------------------

    /// Send what was typed to the focused pane and, while input is being
    /// broadcast, to the others: `bytes` gives it as each pane's program
    /// should receive it. Returns whether anything was sent.
    fn type_into<B: Into<Vec<u8>>>(&mut self, bytes: impl Fn(&Pane) -> Option<B>) -> bool {
        let (all, active) = (self.broadcast_all, self.active);
        let mut sent = false;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let (wide, focus) = (broadcasts(all, tab.broadcast, index == active), tab.focus);
            if !wide && index != active {
                continue;
            }
            for pane in tab.panes.iter_mut().filter(|p| wide || p.id == focus) {
                if let Some(bytes) = bytes(pane) {
                    pane.term.scroll_to_bottom();
                    pane.write(bytes);
                    sent = true;
                }
            }
        }
        sent
    }

    /// Start or stop broadcasting input: to the panes of the front tab, or
    /// (`all`) to every pane of every tab. Either choice ends the other.
    fn toggle_broadcast(&mut self, all: bool) {
        let active = self.active;
        let on = if all { !self.broadcast_all } else { !self.tabs.get(active).is_some_and(|t| t.broadcast) };
        self.broadcast_all = all && on;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            tab.broadcast = !all && on && index == active;
        }
        self.window.request_redraw();
    }

    // ---- profile picker --------------------------------------------------

    fn picker_geometry(&self) -> picker::Geometry {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        picker::Geometry::new(w, h, self.profiles.profiles.len(), self.gpu.scale)
    }

    fn toggle_picker(&mut self) {
        self.picker = match self.picker {
            Some(_) => None,
            None => {
                // Start on the front tab's profile.
                let current = self.applied.id;
                let selected = self.profiles.profiles.iter().position(|p| p.id == current);
                Some(picker::Picker { selected: selected.unwrap_or(0), hover: None })
            }
        };
        self.window.request_redraw();
    }

    fn use_profile(&mut self, index: usize, how: picker::Use) {
        self.picker = None;
        self.window.request_redraw();
        let Some(id) = self.profiles.profiles.get(index).map(|p| p.id) else { return };
        match how {
            picker::Use::NewTab => self.new_tab_with(id),
            picker::Use::NewWindow => {
                self.window_profile = Some(id);
                self.wants_window = true;
            }
            picker::Use::SplitRight | picker::Use::SplitDown => {
                let cfg = self.profiles.get(id).clone();
                self.split_with(how == picker::Use::SplitRight, &cfg);
            }
            picker::Use::CurrentPane => {
                let scrollback = self.profiles.get(id).scrollback;
                if let Some(pane) = self.focused_pane() {
                    pane.profile = id;
                    pane.home = None;
                    pane.term.set_scrollback_limit(scrollback);
                }
                self.relayout();
            }
        }
    }

    /// Handle a key press while the picker is open.
    fn picker_key(&mut self, event: &KeyEvent, base: &Key) {
        let mods = self.mods;
        let count = self.profiles.profiles.len();
        let Some(picker) = &mut self.picker else { return };
        let selected = picker.selected.min(count.saturating_sub(1));
        let how = if mods.alt_key() {
            picker::Use::CurrentPane
        } else if mods.super_key() && mods.shift_key() {
            picker::Use::SplitDown
        } else if mods.super_key() {
            picker::Use::SplitRight
        } else if mods.shift_key() {
            picker::Use::NewWindow
        } else {
            picker::Use::NewTab
        };
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => self.picker = None,
            Key::Named(NamedKey::ArrowUp) => picker.selected = (selected + count - 1) % count,
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::Tab) => picker.selected = (selected + 1) % count,
            Key::Named(NamedKey::Enter) => self.use_profile(selected, how),
            _ => {
                // 1-9 pick a profile directly.
                if let Key::Character(c) = base {
                    if let Ok(n @ 1..=9) = c.parse::<usize>() {
                        if n <= count {
                            self.use_profile(n - 1, how);
                        }
                    }
                }
            }
        }
        self.window.request_redraw();
    }

    // ---- copy mode -------------------------------------------------------

    /// Start copy mode in the focused pane, or leave it.
    fn toggle_copy_mode(&mut self) {
        let Some(pane) = self.focused_pane() else { return };
        match pane.copy.take() {
            Some(_) => {
                pane.sel = None;
                pane.term.scroll_to_bottom();
            }
            None => {
                pane.sel = None;
                pane.copy = Some(copymode::CopyMode::new(&pane.term));
            }
        }
        self.window.request_redraw();
    }

    /// In copy mode, give the keyboard back from the find field to the
    /// cursor. Returns false if that is not where things stand.
    fn copy_find_done(&mut self) -> bool {
        let Some(pane) = self.focused_pane().filter(|p| p.copy.is_some()) else { return false };
        let Some(search) = pane.search.as_mut().filter(|s| s.focused) else { return false };
        search.focused = false;
        self.window.request_redraw();
        true
    }

    /// Handle a key press in copy mode. Returns false if the focused pane
    /// is not in it.
    fn copy_key(&mut self, event: &KeyEvent, base: &Key) -> bool {
        use copymode::Input;
        let mods = self.mods;
        if self.focused_pane().is_none_or(|p| p.copy.is_none()) {
            return false;
        }
        let letter = |key: &Key| match key {
            Key::Character(s) => s.chars().next(),
            _ => None,
        };
        let input = match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => Some(Input::Left),
            Key::Named(NamedKey::ArrowRight) => Some(Input::Right),
            Key::Named(NamedKey::ArrowUp) => Some(Input::Up),
            Key::Named(NamedKey::ArrowDown) => Some(Input::Down),
            Key::Named(NamedKey::Home) => Some(Input::Home),
            Key::Named(NamedKey::End) => Some(Input::End),
            Key::Named(NamedKey::PageUp) => Some(Input::PageUp),
            Key::Named(NamedKey::PageDown) => Some(Input::PageDown),
            Key::Named(NamedKey::Enter) => Some(Input::Enter),
            Key::Named(NamedKey::Escape) => Some(Input::Escape),
            Key::Named(NamedKey::Space) => Some(Input::Char(' ')),
            _ if mods.control_key() => letter(base).map(|c| Input::Ctrl(c.to_ascii_lowercase())),
            key => letter(key).map(Input::Char),
        };
        // Whatever the key, it is not for the program.
        if let Some(input) = input {
            self.copy_input(input);
        }
        true
    }

    /// Give copy mode a key and do what it asks.
    fn copy_input(&mut self, input: copymode::Input) {
        use copymode::Outcome;
        let Some(pane) = self.focused_pane() else { return };
        let Some(mode) = &mut pane.copy else { return };
        let outcome = mode.key(&mut pane.term, input);
        let lines = mode.lines;
        // A match the find bar selected stays until the cursor moves on.
        if mode.anchor.is_some() || !matches!(outcome, Outcome::Find | Outcome::FindStep(_)) {
            pane.sel = mode.selection(&pane.term).map(|range| Selection {
                mode: if lines { SelMode::Line } else { SelMode::Char },
                anchor: range,
                start: range.0,
                end: range.1,
                active: true,
            });
        }
        let searching = pane.search.is_some();
        match outcome {
            Outcome::Stay => {}
            Outcome::Copy => {
                self.copy();
                self.toggle_copy_mode();
            }
            Outcome::Leave => self.toggle_copy_mode(),
            Outcome::Find => self.find(None),
            Outcome::FindStep(delta) if searching => self.find(Some(delta)),
            Outcome::FindStep(_) => {}
        }
        self.reset_blink();
        self.window.request_redraw();
    }

    /// The focused pane's search, if its find field has the keyboard.
    fn find_field(&mut self) -> Option<&mut Search> {
        self.focused_pane()?.search.as_mut().filter(|s| s.focused)
    }

    /// Handle a key press in the find field. Returns false if the field does
    /// not have the keyboard.
    fn find_key(&mut self, event: &KeyEvent) -> bool {
        let mods = self.mods;
        let Some(pane) = self.focused_pane() else { return false };
        let Some(search) = pane.search.as_mut().filter(|s| s.focused) else { return false };
        let mut regex = search.regex;
        match &event.logical_key {
            Key::Named(NamedKey::Escape) => pane.search = None,
            // Like iTerm2, Return walks back through history.
            Key::Named(NamedKey::Enter) => search.step(if mods.shift_key() { 1 } else { -1 }),
            Key::Named(NamedKey::Backspace) => search.backspace(mods.alt_key()),
            // Ctrl+R switches between plain text and regular expressions.
            Key::Character(c) if mods.control_key() && c.eq_ignore_ascii_case("r") => {
                search.toggle_regex();
                regex = search.regex;
            }
            _ if mods.control_key() => {}
            _ => {
                if let Some(text) = &event.text {
                    search.push(text);
                }
            }
        }
        self.find_regex = regex;
        self.reset_blink();
        self.window.request_redraw();
        true
    }

    fn find(&mut self, step: Option<isize>) {
        let regex = self.find_regex;
        let Some(pane) = self.focused_pane() else { return };
        match (&mut pane.search, step) {
            (Some(search), Some(delta)) => search.step(delta),
            (Some(search), None) => search.focused = true,
            (slot @ None, _) => *slot = Some(Search::open(regex)),
        }
        self.reset_blink();
    }

    /// Bring every visible search up to date; a newly chosen match is
    /// scrolled into view and selected, so Cmd+C copies it.
    fn refresh_searches(&mut self) {
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        for pane in &mut tab.panes {
            let Some(search) = &mut pane.search else { continue };
            if let Some(range) = search.refresh(&mut pane.term) {
                // Copy mode's cursor goes to the match.
                if let Some(mode) = &mut pane.copy {
                    mode.jump(&pane.term, range.0);
                }
                pane.sel = Some(Selection {
                    mode: SelMode::Char,
                    anchor: range,
                    start: range.0,
                    end: range.1,
                    active: true,
                });
            }
        }
    }

    // ---- input methods ---------------------------------------------------

    fn on_ime(&mut self, ime: Ime) {
        match ime {
            Ime::Preedit(text, caret) => {
                self.preedit = (!text.is_empty()).then(|| (text, caret.map(|c| c.0)));
            }
            Ime::Commit(text) => {
                self.preedit = None;
                self.insert_text(&text);
            }
            Ime::Disabled => self.preedit = None,
            Ime::Enabled => {}
        }
        self.reset_blink();
        self.window.request_redraw();
    }

    /// Text arriving whole (from an input method): typed into the find
    /// field if that has the keyboard, otherwise into the session.
    fn insert_text(&mut self, text: &str) {
        if text.is_empty() || self.picker.is_some() {
            return;
        }
        if let Some(panel) = &mut self.passwords {
            panel.push(text);
            self.window.request_redraw();
            return;
        }
        if let Some(panel) = &mut self.arranger {
            panel.push(text);
            self.window.request_redraw();
            return;
        }
        if let Some(panel) = &mut self.clips {
            panel.push(text);
            self.window.request_redraw();
            return;
        }
        if let Some(search) = self.find_field() {
            search.push(text);
            return;
        }
        self.type_into(|_| Some(text));
    }

    /// Tell the input method where the cursor is, so its candidate window
    /// opens beside the text.
    fn place_ime(&mut self) {
        let scale = self.gpu.scale;
        let Some(tab) = self.tabs.get(self.active) else { return };
        let Some(pane) = tab.panes.iter().find(|p| p.id == tab.focus) else { return };
        let bar = pane.search.as_ref().filter(|s| s.focused).and_then(|_| findbar::Geometry::new(pane.rect, scale));
        let area = match bar {
            Some(geo) => (geo.bar.x, geo.bar.y, geo.bar.w, geo.bar.h),
            None => (
                pane.origin.0 + pane.term.x as f32 * pane.cell.0,
                pane.origin.1 + pane.term.y as f32 * pane.cell.1,
                pane.cell.0,
                pane.cell.1,
            ),
        };
        if area != self.ime_area {
            self.ime_area = area;
            self.window.set_ime_cursor_area(PhysicalPosition::new(area.0, area.1), PhysicalSize::new(area.2, area.3));
        }
    }

    fn run_action(&mut self, action: Action) {
        match action {
            Action::NewWindow => self.wants_window = true,
            Action::CloseWindow => self.close = true,
            Action::NextWindow => self.cycle_window = 1,
            Action::PrevWindow => self.cycle_window = -1,
            Action::NewTab => self.new_tab(),
            Action::Profiles => self.toggle_picker(),
            Action::Passwords => self.toggle_passwords(),
            Action::SaveArrangement => self.wants_arranger = Some(arrange::Mode::Save),
            Action::RestoreArrangement => self.wants_arranger = Some(arrange::Mode::Restore),
            Action::ClosePane => {
                if let Some(id) = self.focused_pane().map(|p| p.id) {
                    self.close_pane_by_user(id);
                }
            }
            Action::UndoClose => {
                self.undo_close();
            }
            Action::MaximizePane => self.toggle_zoom(),
            Action::SwapLeft => self.swap_direction(-1.0, 0.0),
            Action::SwapRight => self.swap_direction(1.0, 0.0),
            Action::SwapUp => self.swap_direction(0.0, -1.0),
            Action::SwapDown => self.swap_direction(0.0, 1.0),
            Action::MovePaneToTab => self.move_pane_to_tab(),
            Action::SplitRight => self.split(true),
            Action::SplitDown => self.split(false),
            Action::NextPane => self.cycle_pane(1),
            Action::PrevPane => self.cycle_pane(-1),
            Action::FocusLeft => self.focus_direction(-1.0, 0.0),
            Action::FocusRight => self.focus_direction(1.0, 0.0),
            Action::FocusUp => self.focus_direction(0.0, -1.0),
            Action::FocusDown => self.focus_direction(0.0, 1.0),
            Action::NextTab => self.cycle_tab(1),
            Action::PrevTab => self.cycle_tab(-1),
            Action::Copy => self.copy(),
            Action::CopyMode => self.toggle_copy_mode(),
            Action::PasteHistory => self.wants_clips = Some(clips::Mode::History),
            Action::Snippets => self.wants_clips = Some(clips::Mode::Snippets),
            Action::CommandHistory => self.wants_clips = Some(clips::Mode::Commands),
            Action::Autocomplete => self.wants_complete = true,
            Action::OpenQuickly => self.wants_clips = Some(clips::Mode::Quick),
            Action::Annotate => self.start_annotating(),
            Action::Toolbelt => self.toggle_toolbelt(),
            Action::Coprocess => self.toggle_coprocess(),
            Action::AskAi => self.toggle_ask_ai(),
            Action::AiChat => self.wants_chat = true,
            Action::Timestamps => self.timestamps = !self.timestamps,
            Action::InstantReplay => self.toggle_replay(),
            Action::BroadcastTab => self.toggle_broadcast(false),
            Action::BroadcastAll => self.toggle_broadcast(true),
            Action::Paste => self.paste(),
            Action::PrevMark | Action::NextMark => {
                if let Some(pane) = self.focused_pane() {
                    let term = &mut pane.term;
                    // Step from the prompt at the top of the view.
                    let from = term.top_id();
                    if action == Action::PrevMark {
                        if let Some(line) = term.mark_before(from) {
                            term.scroll_to_top_line(line);
                        }
                    } else {
                        match term.mark_after(from) {
                            Some(line) => term.scroll_to_top_line(line),
                            None => term.scroll_to_bottom(),
                        }
                    }
                }
            }
            Action::SelectOutput => {
                if let Some(pane) = self.focused_pane() {
                    if let Some((first, last)) = pane.term.last_output() {
                        let range = ((first, 0), (last, usize::MAX));
                        pane.sel = Some(Selection {
                            mode: SelMode::Line,
                            anchor: range,
                            start: range.0,
                            end: range.1,
                            active: true,
                        });
                        pane.term.reveal_line(last);
                    }
                }
                if self.cfg().copy_on_select {
                    self.copy();
                }
            }
            Action::Find => self.find(None),
            Action::FindNext => self.find(Some(-1)),
            Action::FindPrevious => self.find(Some(1)),
            Action::SelectAll => {
                if let Some(pane) = self.focused_pane() {
                    let first = pane.term.total_pushed - pane.term.scrollback.len() as i64;
                    let last = pane.term.total_pushed + pane.term.rows as i64 - 1;
                    let range = ((first, 0), (last, usize::MAX));
                    pane.sel = Some(Selection {
                        mode: SelMode::Line,
                        anchor: range,
                        start: range.0,
                        end: range.1,
                        active: true,
                    });
                }
            }
            Action::ClearBuffer => {
                if let Some(pane) = self.focused_pane() {
                    pane.term.clear_buffer();
                    pane.sel = None;
                    if let Some(search) = &mut pane.search {
                        search.invalidate();
                    }
                }
            }
            Action::FontBigger => self.set_zoom(self.gpu.zoom + 1.0),
            Action::FontSmaller => self.set_zoom(self.gpu.zoom - 1.0),
            Action::FontReset => self.set_zoom(0.0),
            Action::Fullscreen => {
                let next = match self.window.fullscreen() {
                    Some(_) => None,
                    None => Some(Fullscreen::Borderless(None)),
                };
                self.window.set_fullscreen(next);
            }
            Action::StatusBar => self.wants_status_bar = true,
            Action::Settings => self.wants_settings = true,
            Action::Quit => self.quit = true,
            Action::ScrollLineUp
            | Action::ScrollLineDown
            | Action::ScrollPageUp
            | Action::ScrollPageDown
            | Action::ScrollTop
            | Action::ScrollBottom => {
                if let Some(pane) = self.focused_pane() {
                    let page = pane.term.rows as i64 - 1;
                    pane.term.scroll_view(match action {
                        Action::ScrollLineUp => 1,
                        Action::ScrollLineDown => -1,
                        Action::ScrollPageUp => page,
                        Action::ScrollPageDown => -page,
                        Action::ScrollTop => i64::MAX / 2,
                        _ => i64::MIN / 2,
                    });
                }
            }
        }
        self.window.request_redraw();
    }

    fn copy(&mut self) {
        let Some(pane) = self.focused_pane() else { return };
        let Some(sel) = pane.sel.as_ref().filter(|s| s.active) else { return };
        let text = pane.shown().selection_text(sel.start, sel.end);
        self.remembered.push(text.clone());
        if let Some(clipboard) = &mut self.clipboard {
            let _ = clipboard.set_text(text);
        }
    }

    fn paste(&mut self) {
        let Some(text) = self.clipboard.as_mut().and_then(|c| c.get_text().ok()) else { return };
        if let Some(search) = self.find_field() {
            search.push(text.lines().next().unwrap_or(""));
            return;
        }
        self.paste_text(&text);
    }

    /// Paste `text` into the session (or into every session input is being
    /// broadcast to), and remember it in the paste history.
    fn paste_text(&mut self, text: &str) {
        self.remembered.push(text.to_string());
        let text = text.replace("\r\n", "\r").replace('\n', "\r");
        let clean = text.replace("\x1b[201~", "");
        self.type_into(|pane| Some(if pane.term.bracketed_paste { format!("\x1b[200~{clean}\x1b[201~") } else { text.clone() }));
        self.window.request_redraw();
    }

    // ---- mouse ------------------------------------------------------------

    /// Grid cell under a pixel position, clamped to the pane's grid.
    fn cell_at(_gpu: &Gpu, pane: &Pane, x: f32, y: f32) -> (usize, usize) {
        let col = ((x - pane.origin.0) / pane.cell.0).floor().clamp(0.0, pane.term.cols as f32 - 1.0);
        let row = ((y - pane.origin.1) / pane.cell.1).floor().clamp(0.0, pane.term.rows as f32 - 1.0);
        (col as usize, row as usize)
    }

    fn divider_at(&self, x: f32, y: f32) -> Option<Divider> {
        let grab = 4.0 * self.gpu.scale;
        let tab = self.tabs.get(self.active)?;
        tab.dividers.iter().find(|d| d.rect.grow(grab).contains(x, y)).cloned()
    }

    /// The mouse mode the application asked for, unless reporting is off.
    fn mouse_mode(profiles: &Store, pane: &Pane) -> u8 {
        // (The program is not told about clicks on its past.)
        if profiles.get(pane.profile).mouse_reporting && pane.replay.is_none() {
            pane.term.mouse_mode
        } else {
            0
        }
    }

    /// A press on empty title-bar space: drag the window, or zoom it on a
    /// double-click, as a native title bar would.
    fn titlebar_press(&mut self) {
        let now = Instant::now();
        let double = self
            .last_bar_click
            .is_some_and(|t| now.duration_since(t) < Duration::from_millis(400));
        if double {
            self.last_bar_click = None;
            self.window.set_maximized(!self.window.is_maximized());
        } else {
            self.last_bar_click = Some(now);
            let _ = self.window.drag_window();
        }
    }

    fn on_mouse_button(&mut self, state: ElementState, button: MouseButton) {
        let (x, y) = self.mouse;
        let code = match button {
            MouseButton::Left => 0u8,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            _ => return,
        };
        let mods = self.mods;

        if state == ElementState::Released {
            match std::mem::replace(&mut self.drag, Drag::None) {
                Drag::Report(id, held, cell) if held == code => {
                    if let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.pane(id)) {
                        let sgr = pane.term.mouse_sgr;
                        pane.write(input::encode_mouse(code, false, cell.0, cell.1, mods, sgr));
                    }
                }
                Drag::Select(id) => {
                    let mut selected = false;
                    if let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.pane(id)) {
                        if pane.sel.as_ref().is_some_and(|s| !s.active) {
                            pane.sel = None;
                        }
                        selected = pane.sel.is_some();
                    }
                    if selected && self.cfg().copy_on_select {
                        self.copy();
                    }
                }
                other @ Drag::Report(..) => self.drag = other,
                _ => {}
            }
            return;
        }

        let geo = self.passwords_geometry();
        if let (Some(panel), Some(geo)) = (&mut self.passwords, geo) {
            // A click picks an account, a second one on it enters its
            // password; one outside the panel dismisses it.
            match geo.hit(x, y, panel) {
                Some(index) if code == 0 && index == panel.selected => self.passwords_accept(true),
                Some(index) if code == 0 => panel.step(index as isize - panel.selected as isize),
                _ if geo.panel.contains(x, y) => {}
                _ => self.passwords = None,
            }
            self.window.request_redraw();
            return;
        }

        let geo = self.clips_geometry();
        if let (Some(panel), Some(geo)) = (&mut self.clips, geo) {
            // A click pastes that row; one outside the panel dismisses it.
            let mut request = None;
            match geo.hit(x, y, panel) {
                Some(index) if code == 0 => {
                    panel.selected = index;
                    request = panel.accept();
                }
                _ if geo.panel.contains(x, y) => {}
                _ => self.clips = None,
            }
            self.clips_do(request);
            self.window.request_redraw();
            return;
        }

        let geo = self.arranger_geometry();
        if let (Some(panel), Some(geo)) = (&mut self.arranger, geo) {
            // A click opens an arrangement (or takes its name, when
            // saving); one outside the panel dismisses it.
            match geo.hit(x, y, panel) {
                Some(index) if code == 0 && panel.mode == arrange::Mode::Restore => {
                    self.arrange_request = Some(arrange::Request::Restore(panel.rows[index].0.clone()));
                    self.arranger = None;
                }
                Some(index) if code == 0 => {
                    panel.selected = index;
                    panel.name = panel.rows[index].0.clone();
                }
                _ if geo.panel.contains(x, y) => {}
                _ => self.arranger = None,
            }
            self.window.request_redraw();
            return;
        }
        if let Some(picker) = &self.picker {
            // A click picks a profile; one anywhere else dismisses the list.
            match self.picker_geometry().hit(x, y, picker.selected) {
                Some(index) if code == 0 => self.use_profile(index, picker::Use::NewTab),
                _ => self.picker = None,
            }
            self.window.request_redraw();
            return;
        }
        if let Some(hit) = self.tab_geometry().and_then(|geo| geo.hit(x, y)) {
            match (hit, code) {
                (tabbar::Hit::NewTab, 0) => self.new_tab(),
                // Right-click the + to choose a profile for the new tab.
                (tabbar::Hit::NewTab, 2) => self.toggle_picker(),
                // Middle-click anywhere on a tab closes it too.
                (tabbar::Hit::Close(i), 0) | (tabbar::Hit::Tab(i) | tabbar::Hit::Close(i), 1) => {
                    self.close_tab_by_user(i)
                }
                // A lone tab in the title bar moves the window, as in iTerm2.
                (tabbar::Hit::Tab(_), 0) if self.tabs.len() == 1 && self.titlebar_tabs() => {
                    self.titlebar_press();
                }
                (tabbar::Hit::Tab(i), 0) => {
                    self.select_tab(i);
                    self.drag = Drag::Tab(i);
                }
                (tabbar::Hit::Empty, 0) => self.titlebar_press(),
                _ => {}
            }
            self.window.request_redraw();
            return;
        }
        if let Some(rect) = self.belt_rect().filter(|r| r.contains(x, y)) {
            let scale = self.gpu.scale;
            let rows = self.belt.as_ref().map(|belt| belt.rows(rect, scale)).unwrap_or_default();
            let item = toolbelt::hit(&rows, x, y).and_then(|i| match &rows[i].kind {
                toolbelt::Kind::Item(item) => Some(item.clone()),
                _ => None,
            });
            if let (0, Some(item)) = (code, item) {
                self.belt_click(item);
            }
            return;
        }
        // In a tmux window the panes' sizes are tmux's to decide.
        let resizable = self.tabs.get(self.active).is_some_and(|t| t.tmux.is_none());
        if code == 0 && resizable {
            if let Some(divider) = self.divider_at(x, y) {
                self.drag = Drag::Divider(divider);
                return;
            }
        }

        let cfg = &self.profiles;
        let scale = self.gpu.scale;
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(id) = tab.panes.iter().find(|p| p.rect.contains(x, y)).map(|p| p.id) else {
            return;
        };
        let focus_changed = tab.focus != id;
        tab.focus = id;
        let pane = tab.pane(id).unwrap();

        // The find bar takes clicks before the terminal underneath it.
        let find_hit = match &pane.search {
            Some(_) => findbar::Geometry::new(pane.rect, scale).and_then(|geo| geo.hit(x, y)),
            None => None,
        };
        if let Some(search) = &mut pane.search {
            search.focused = find_hit.is_some();
        }
        if let Some(hit) = find_hit {
            if code == 0 {
                match (hit, &mut pane.search) {
                    (findbar::Hit::Close, slot) => *slot = None,
                    (findbar::Hit::Older, Some(search)) => search.step(-1),
                    (findbar::Hit::Newer, Some(search)) => search.step(1),
                    (findbar::Hit::Regex, Some(search)) => {
                        search.toggle_regex();
                        self.find_regex = search.regex;
                    }
                    _ => {}
                }
            }
            if focus_changed {
                self.after_focus_change();
            }
            self.reset_blink();
            self.window.request_redraw();
            return;
        }
        let cell = Self::cell_at(&self.gpu, pane, x, y);

        // Cmd+click opens the link under the pointer.
        if code == 0 && mods.super_key() {
            if let Some(link) = pane.link_at(cell) {
                let profile = cfg.get(pane.profile);
                let (editor, command) = (profile.open_files_with, profile.open_files_command.clone());
                let dir = pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd());
                let profile = pane.profile;
                if focus_changed {
                    self.after_focus_change();
                }
                self.open_clicked(&link, editor, &command, dir, profile);
                self.window.request_redraw();
                return;
            }
        }

        if Self::mouse_mode(cfg, pane) != 0 && !mods.shift_key() {
            let sgr = pane.term.mouse_sgr;
            pane.write(input::encode_mouse(code, true, cell.0, cell.1, mods, sgr));
            self.drag = Drag::Report(id, code, cell);
        } else if code == 0 {
            let now = Instant::now();
            let clicks = match self.last_click {
                Some((t, p, c, n))
                    if p == id && c == cell && now.duration_since(t) < Duration::from_millis(400) =>
                {
                    n % 3 + 1
                }
                _ => 1,
            };
            self.last_click = Some((now, id, cell, clicks));
            let mode = match clicks {
                1 => SelMode::Char,
                2 if cfg.get(pane.profile).smart_selection => SelMode::Smart,
                2 => SelMode::Word,
                _ => SelMode::Line,
            };
            let line = pane.shown().top_id() + cell.1 as i64;
            let range = sel_range(pane.shown(), mode, (line, cell.0));
            pane.sel = Some(Selection {
                mode,
                anchor: range,
                start: range.0,
                end: range.1,
                active: mode != SelMode::Char,
            });
            self.drag = Drag::Select(id);
        }
        if focus_changed {
            self.after_focus_change();
        }
        self.window.request_redraw();
    }

    /// Open what was Cmd+clicked: a URL in its application, a folder in
    /// Finder, a file as the profile says (`editor`), in `dir` if it runs a
    /// command.
    fn open_clicked(&mut self, link: &term::Link, editor: editor::Editor, command: &str, dir: Option<PathBuf>, profile: u32) {
        if !link.path {
            platform::open_link(&link.target);
            return;
        }
        let path = std::path::Path::new(&link.target);
        if path.is_dir() {
            platform::open_path(path);
            return;
        }
        let spot = editor::Spot { path, line: link.line, column: link.column };
        let launch = editor::launch(editor, command, &spot);
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("open file: {launch:?}");
        }
        match launch {
            editor::Launch::Default => platform::open_path(path),
            editor::Launch::Shell { script, tab: true } => {
                // An interactive login shell, so the command sees the PATH
                // and $EDITOR the user's shell would set up.
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
                self.force_argv = Some(vec![shell, "-l".into(), "-i".into(), "-c".into(), script]);
                self.force_dir = dir.filter(|d| d.is_dir());
                let before = self.tabs.len();
                self.new_tab_with(profile);
                if self.tabs.len() > before {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    if let (Some(tab), Some(name)) = (self.tabs.get_mut(self.active), name) {
                        for pane in &mut tab.panes {
                            pane.fallback_title = name.clone();
                        }
                    }
                }
                self.force_argv = None;
            }
            launch => platform::open_in_editor(launch, path.to_path_buf(), dir),
        }
    }

    /// Track the link under the pointer. Links are live only while Cmd is
    /// held, as in iTerm2, so plain clicks and drags still select text.
    fn update_link(&mut self) {
        let (x, y) = self.mouse;
        let live = self.mods.super_key()
            && self.focused
            && matches!(self.drag, Drag::None)
            && self.bar_hover.is_none()
            && self.find_hover.is_none();
        let gpu = &self.gpu;
        let link = self.tabs.get(self.active).filter(|_| live).and_then(|tab| {
            let pane = tab.panes.iter().find(|p| p.rect.contains(x, y))?;
            let cell = Self::cell_at(gpu, pane, x, y);
            Some((pane.id, pane.link_at(cell)?))
        });
        if link != self.link {
            let icon = if link.is_some() { CursorIcon::Pointer } else { CursorIcon::Text };
            if link.is_some() || self.divider_at(x, y).is_none() {
                self.window.set_cursor(icon);
            }
            self.link = link;
            self.window.request_redraw();
        } else if self.link.is_some() {
            self.window.set_cursor(CursorIcon::Pointer);
        }
        // The note under the pointer, shown in the pane's corner.
        let calm = self.focused && matches!(self.drag, Drag::None) && self.bar_hover.is_none() && self.find_hover.is_none();
        let gpu = &self.gpu;
        let note = self.tabs.get(self.active).filter(|_| calm).and_then(|tab| {
            let pane = tab.panes.iter().find(|p| p.rect.contains(x, y) && p.replay.is_none())?;
            let (col, row) = Self::cell_at(gpu, pane, x, y);
            let text = &pane.term.note_at((pane.term.top_id() + row as i64, col))?.text;
            Some((pane.id, text.clone()))
        });
        if note != self.note_hover {
            self.note_hover = note;
            self.window.request_redraw();
        }
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        self.mouse = (x, y);
        if self.arranger.is_some() || self.passwords.is_some() || self.clips.is_some() {
            self.window.set_cursor(CursorIcon::Default);
            return;
        }
        if self.picker.is_some() {
            let geo = self.picker_geometry();
            if let Some(picker) = &mut self.picker {
                let hover = geo.hit(x, y, picker.selected);
                if hover != picker.hover {
                    picker.hover = hover;
                    self.window.request_redraw();
                }
            }
            self.window.set_cursor(CursorIcon::Default);
            return;
        }
        if let Some(rect) = self.belt_rect() {
            let inside = rect.contains(x, y);
            let scale = self.gpu.scale;
            if let Some(belt) = &mut self.belt {
                let hover = inside.then(|| toolbelt::hit(&belt.rows(rect, scale), x, y)).flatten();
                if hover != belt.hover {
                    belt.hover = hover;
                    self.window.request_redraw();
                }
            }
            if inside {
                self.window.set_cursor(CursorIcon::Default);
                return;
            }
        }
        let mods = self.mods;
        let geometry = self.tab_geometry();
        let hover = geometry.and_then(|geo| geo.hit(x, y));
        if hover != self.bar_hover {
            self.bar_hover = hover;
            self.window.request_redraw();
        }
        let scale = self.gpu.scale;
        let find_hover = self.tabs.get(self.active).and_then(|tab| {
            let pane = tab.panes.iter().find(|p| p.search.is_some() && p.rect.contains(x, y))?;
            findbar::Geometry::new(pane.rect, scale)?.hit(x, y)
        });
        if find_hover != self.find_hover {
            self.find_hover = find_hover;
            self.window.request_redraw();
        }
        match &mut self.drag {
            Drag::Tab(from) => {
                // The dragged tab follows the pointer from slot to slot.
                let from = *from;
                if let Some(to) = geometry.map(|geo| geo.slot_at(x)) {
                    if to != from {
                        self.move_tab(from, to);
                        self.drag = Drag::Tab(to);
                    }
                }
            }
            Drag::Divider(d) => {
                let ratio = if d.side {
                    (x - d.parent.x) / d.parent.w.max(1.0)
                } else {
                    (y - d.parent.y) / d.parent.h.max(1.0)
                };
                let path = d.path.clone();
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    tab.root.set_ratio(&path, ratio);
                }
                self.relayout();
            }
            Drag::Select(id) => {
                let id = *id;
                let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.pane(id)) else {
                    return;
                };
                let cell = Self::cell_at(&self.gpu, pane, x, y);
                // Dragging past the top/bottom edge scrolls the view.
                let oy = pane.origin.1;
                if pane.replay.is_some() {
                } else if y < oy {
                    pane.term.scroll_view(1);
                } else if y > oy + pane.term.rows as f32 * pane.cell.1 {
                    pane.term.scroll_view(-1);
                }
                let shown = pane.replay.as_ref().map_or(&pane.term, |replay| &replay.view);
                let line = shown.top_id() + cell.1 as i64;
                if let Some(sel) = &mut pane.sel {
                    let head = sel_range(shown, sel.mode, (line, cell.0));
                    let (start, end) = (sel.anchor.0.min(head.0), sel.anchor.1.max(head.1));
                    if (start, end) != (sel.start, sel.end) {
                        sel.active = true;
                    }
                    sel.start = start;
                    sel.end = end;
                }
                self.window.request_redraw();
            }
            Drag::Report(id, button, last) => {
                let (id, button) = (*id, *button);
                let Some(pane) = self.tabs.get_mut(self.active).and_then(|t| t.pane(id)) else {
                    return;
                };
                let cell = Self::cell_at(&self.gpu, pane, x, y);
                if cell != *last && pane.term.mouse_mode >= 2 {
                    let sgr = pane.term.mouse_sgr;
                    pane.write(input::encode_mouse(button + 32, true, cell.0, cell.1, mods, sgr));
                }
                *last = cell;
            }
            Drag::None => {
                let over_bar = hover.is_some();
                let icon = match self.divider_at(x, y) {
                    Some(d) if d.side => CursorIcon::ColResize,
                    Some(_) => CursorIcon::RowResize,
                    None if over_bar => CursorIcon::Default,
                    None => CursorIcon::Text,
                };
                self.window.set_cursor(icon);

                // Any-motion tracking (mode 1003).
                let gpu = &self.gpu;
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    if let Some(pane) = tab.panes.iter_mut().find(|p| p.rect.contains(x, y)) {
                        if Self::mouse_mode(&self.profiles, pane) == 3 {
                            let cell = Self::cell_at(gpu, pane, x, y);
                            let sgr = pane.term.mouse_sgr;
                            pane.write(input::encode_mouse(35, true, cell.0, cell.1, mods, sgr));
                        }
                    }
                }
            }
        }        self.update_link();
    }

    fn on_wheel(&mut self, delta: MouseScrollDelta) {
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * 3.0,
            MouseScrollDelta::PixelDelta(p) => p.y as f32 / self.gpu.cell_h,
        };
        self.wheel_accum += lines;
        let whole = self.wheel_accum.trunc();
        if whole == 0.0 {
            return;
        }
        self.wheel_accum -= whole;
        let (x, y) = self.mouse;
        let mods = self.mods;
        let gpu = &self.gpu;
        let Some(tab) = self.tabs.get_mut(self.active) else { return };
        let Some(pane) = tab.panes.iter_mut().find(|p| p.rect.contains(x, y)) else { return };
        let count = whole.abs() as usize;
        if Self::mouse_mode(&self.profiles, pane) != 0 && !mods.shift_key() {
            let cell = Self::cell_at(gpu, pane, x, y);
            let button = if whole > 0.0 { 64 } else { 65 };
            for _ in 0..count.min(20) {
                let sgr = pane.term.mouse_sgr;
                pane.write(input::encode_mouse(button, true, cell.0, cell.1, mods, sgr));
            }
        } else if pane.term.alt {
            if self.profiles.get(pane.profile).alternate_scroll {
                // Pagers and editors get arrow keys.
                let intro = if pane.term.app_cursor { "\x1bO" } else { "\x1b[" };
                let key = format!("{intro}{}", if whole > 0.0 { 'A' } else { 'B' });
                pane.write(key.repeat(count.min(50)));
            }
        } else {
            pane.term.scroll_view(whole as i64);
        }
        self.window.request_redraw();
    }

    fn on_focus(&mut self, focused: bool) {
        self.focused = focused;
        self.focused_at = focused.then(Instant::now);
        // The hotkey window goes away when something else takes the focus.
        // (Focus can flicker while it is being brought forward.)
        let settled = self.shown.is_some_and(|at| at.elapsed() > Duration::from_millis(400));
        if self.hotkey && !focused && settled && self.cfg().hotkey_autohide {
            self.wants_hide = true;
        }
        self.update_link();
        if !focused {
            self.left_option = false;
            self.right_option = false;
        }
        if let Some(pane) = self.focused_pane() {
            if pane.term.focus_events {
                pane.write(if focused { "\x1b[I" } else { "\x1b[O" });
            }
        }
        self.reset_blink();
        self.window.request_redraw();
    }

    // ---- drawing ----------------------------------------------------------

    fn redraw(&mut self) {
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.gpu.device, &self.config);
                self.window.request_redraw();
                return;
            }
            Err(_) => return,
        };
        let view = frame.texture.create_view(&Default::default());
        let (width, height) = (self.config.width, self.config.height);
        self.refresh_searches();
        let geometry = self.tab_geometry();
        let status = self.status_bar().map(|bar| (bar, self.status_items(Instant::now())));
        let flashing = self.flash_until.is_some_and(|until| Instant::now() < until);
        let blink_on = self.blink_on || !self.cfg().cursor_blink;

        let mut insts = std::mem::take(&mut self.insts);
        insts.clear();
        let shift = self.slide_shift();
        let belt = self.belt_rect().zip(self.belt.as_ref()).map(|(rect, belt)| (rect, belt.rows(rect, self.gpu.scale), belt.hover));
        let gpu = &mut self.gpu;
        gpu.next_frame = None;
        let colors = gpu.config.theme.clone();

        if let Some(tab) = self.tabs.get(self.active) {
            let split = tab.panes.len() > 1;
            let zoomed = tab.zoomed && split;
            for pane in &tab.panes {
                let focused = pane.id == tab.focus;
                if zoomed && !focused {
                    continue;
                }
                let profile = self.profiles.get(pane.profile);
                gpu.use_config(profile);
                let badge = pane.badge(profile);
                let replay = pane.replay_bar();
                let replaying = replay.is_some();
                let notes = if replaying { Vec::new() } else { pane.term.note_spans() };
                gpu.pane(
                    &mut insts,
                    &PaneView {
                        term: pane.shown(),
                        rect: pane.rect,
                        focused: focused && self.focused,
                        blink_on,
                        selection: pane.sel.as_ref().filter(|s| s.active).map(|s| (s.start, s.end)),
                        matches: pane.search.as_ref().filter(|_| !replaying).map_or(&[], |s| &s.matches),
                        current_match: pane.search.as_ref().filter(|_| !replaying).and_then(|s| s.current_match()),
                        link: self.link.as_ref().filter(|(id, _)| *id == pane.id).map(|(_, l)| l),
                        dim: split && !focused,
                        badge: badge.as_deref(),
                        copy: pane.copy.as_ref().map(|mode| (mode.cursor, mode.label())),
                        // (tmux's own connection takes no typing.)
                        broadcast: broadcasts(self.broadcast_all, tab.broadcast, true) && pane.tmux.is_none(),
                        timestamps: self.timestamps,
                        replay: replay.as_ref().map(|(position, label)| (*position, label.as_str())),
                        maximized: zoomed.then(|| tab.panes.len() - 1),
                        notes: &notes,
                        coprocess: pane.coproc.is_some(),
                        note: self.note_hover.as_ref().filter(|(id, _)| *id == pane.id && !replaying).map(|(_, text)| text.as_str()),
                    },
                );
                // Text being composed goes where typing would go: the find
                // field if it has the keyboard, else the cursor.
                // An AI suggestion, after the cursor.
                if let Some((_, _, rest)) = self.ghost.as_ref().filter(|(id, _, _)| *id == pane.id && focused && !replaying) {
                    if pane.term.display_offset == 0 && self.preedit.is_none() {
                        gpu.ghost(&mut insts, pane.rect, &pane.term, rest);
                    }
                }
                let composing = self.preedit.as_ref().filter(|_| focused);
                let in_field = pane.search.as_ref().is_some_and(|s| s.focused);
                if let Some((text, caret)) = composing.filter(|_| !in_field) {
                    gpu.preedit(&mut insts, pane.rect, &pane.term, text, *caret);
                }
                let composing = composing.filter(|_| in_field).map_or("", |(text, _)| text.as_str());
                let Some(search) = &pane.search else { continue };
                let Some(geo) = findbar::Geometry::new(pane.rect, gpu.scale) else { continue };
                let hover = self.find_hover.filter(|_| pane.rect.contains(self.mouse.0, self.mouse.1));
                let caret = self.blink_on && self.focused && pane.id == tab.focus;
                findbar::draw(gpu, &mut insts, &geo, search, caret, hover, composing);
            }
            // Everything around the panes follows the focused one.
            gpu.use_config(&self.applied);
            for d in &tab.dividers {
                gpu.rect(&mut insts, d.rect, theme::rgba(colors.divider(), 1.0));
            }
        }

        if let Some(geo) = geometry {
            let titles: Vec<String> = self
                .tabs
                .iter()
                .map(|tab| tab.panes.iter().find(|p| p.id == tab.focus).map_or_else(String::new, |p| p.display_title(self.profiles.get(p.profile))))
                .collect();
            let infos: Vec<tabbar::TabInfo> = self
                .tabs
                .iter()
                .zip(&titles)
                .map(|(tab, title)| tabbar::TabInfo {
                    title,
                    activity: tab.activity,
                    bell: tab.bell,
                })
                .collect();
            let at_bottom = geo.bar.y > 0.0;
            tabbar::draw(gpu, &mut insts, &geo, &infos, self.active, self.bar_hover, at_bottom);
        }

        if let Some((bar, items)) = status {
            statusbar::draw(gpu, &mut insts, bar, &items, self.applied.status_bar_top);
            self.status_shown = items;
        }

        if let Some((rect, rows, hover)) = &belt {
            gpu.use_config(&self.applied);
            toolbelt::draw(gpu, &mut insts, *rect, rows, *hover);
        }

        if let Some(picker) = &self.picker {
            let current = Some(self.applied.id);
            let default = self.profiles.default_profile().id;
            let rows: Vec<picker::Row> = self
                .profiles
                .profiles
                .iter()
                .map(|p| picker::Row { name: &p.name, default: p.id == default, current: Some(p.id) == current })
                .collect();
            let geo = picker::Geometry::new(width as f32, height as f32, rows.len(), gpu.scale);
            let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
            gpu.rect(&mut insts, full, theme::rgba(colors.bg, 0.35));
            picker::draw(gpu, &mut insts, &geo, &rows, picker);
        }

        if let Some(panel) = &self.arranger {
            let geo = arrange::Geometry::new(width as f32, height as f32, panel, gpu.scale);
            let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
            gpu.rect(&mut insts, full, theme::rgba(colors.bg, 0.35));
            arrange::draw(gpu, &mut insts, &geo, panel, self.blink_on && self.focused);
        }

        if let Some(panel) = &self.clips {
            let scale = gpu.scale;
            let geo = clips::Geometry::new(width as f32, height as f32, panel, scale, &mut |t| gpu.ui_text_width(t));
            let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
            gpu.rect(&mut insts, full, theme::rgba(colors.bg, 0.35));
            clips::draw(gpu, &mut insts, &geo, panel, self.blink_on && self.focused);
        }

        if let Some(panel) = &self.passwords {
            let geo = passwords::Geometry::new(width as f32, height as f32, panel, gpu.scale);
            let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
            gpu.rect(&mut insts, full, theme::rgba(colors.bg, 0.35));
            passwords::draw(gpu, &mut insts, &geo, panel, self.blink_on && self.focused);
        }

        if flashing {
            let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
            gpu.rect(&mut insts, full, theme::rgba(colors.fg, 0.14));
        }

        // The hotkey window, part-way through its slide, shows the bottom
        // of its contents.
        if shift > 0.0 {
            insts.iter_mut().for_each(|inst| inst.move_up(shift));
        }
        gpu.draw(&view, width, height, &insts);
        self.window.pre_present_notify();
        frame.present();
        self.insts = insts;
        // Animated images on screen ask for their next frame.
        self.animate_at = self.gpu.next_frame.take();
        self.place_ime();
    }
}

/// How long the hotkey window keeps still after getting the keyboard focus
/// before it starts to slide in, in milliseconds.
const SETTLE_MS: u64 = 60;

/// The last `lines` lines of a terminal's text, each soft-wrapped line once.
fn screen_text(t: &Terminal, lines: i64) -> String {
    let end = t.cursor_line();
    let text: Vec<String> = (end - lines + 1..=end)
        .filter(|id| t.line(*id).is_some() && !t.line(id - 1).is_some_and(|r| r.wrapped))
        .filter_map(|id| t.line_text_at(id).map(|(text, _)| text))
        .collect();
    text.join("\n").trim().to_string()
}

/// The command line being typed in a pane, if an AI suggestion may be
/// asked for it: at a shell prompt (shell integration), with the cursor at
/// its end, not at a password prompt, and not starting with a space (which
/// keeps a command out of history, and so out of this).
fn suggestable(pane: &Pane) -> Option<String> {
    let Io::Pty(pty) = &pane.io else { return None };
    if pane.replay.is_some() || pane.term.alt || pane.term.display_offset != 0 || pty.reading_password() == Some(true) {
        return None;
    }
    let line = pane.term.typed()?;
    if line.starts_with(' ') || line.contains('\n') || line.len() > 500 {
        return None;
    }
    // Nothing after the cursor.
    let row = pane.term.line(pane.term.cursor_line())?;
    if row.cells[pane.term.x.min(row.cells.len())..].iter().any(|c| c.c != ' ' && c.c != '\0') || row.wrapped {
        return None;
    }
    Some(line)
}

/// Diagnostic: `ZERO_SCRIPT="500:split_right;900:type:ls\n;1500:dump"` runs
/// steps at the given times (milliseconds after launch) in the first
/// window: an action by its id, `type:<text>`, `tab:<n>`, `key:esc` or
/// `dump` (print every tab's panes and their text).
fn debug_script() -> Vec<(Instant, String)> {
    let start = Instant::now();
    let script = std::env::var("ZERO_SCRIPT").unwrap_or_default();
    let step = |step: &str| {
        let (ms, what) = step.split_once(':')?;
        Some((start + Duration::from_millis(ms.trim().parse().ok()?), what.to_string()))
    };
    script.split(';').filter_map(step).collect()
}

impl State {
    fn debug_step(&mut self, step: &str) {
        if let Some(text) = step.strip_prefix("type:") {
            let text = text.replace("\\n", "\r");
            self.type_into(|_| Some(text.clone()));
        } else if let Some(n) = step.strip_prefix("tab:").and_then(|n| n.parse::<usize>().ok()) {
            self.select_tab(n.saturating_sub(1));
        } else if let Some(text) = step.strip_prefix("panel:") {
            // Typed into the password manager.
            if let Some(panel) = &mut self.passwords {
                panel.push(text);
            }
        } else if let (Some(what), Some(panel)) = (step.strip_prefix("pw:"), &mut self.passwords) {
            match what {
                "add" => panel.add(),
                "edit" => panel.edit(),
                "down" => panel.step(1),
                "delete" => {
                    if let Some(request) = panel.delete() {
                        self.passwords_do(request);
                    }
                }
                "esc" => {
                    if !panel.cancel() {
                        self.passwords = None;
                    }
                }
                _ => {}
            }
        } else if step == "key:enter" && self.passwords.is_some() {
            self.passwords_accept(true);
        } else if step == "key:esc" {
            if let Some(client) = self.focused_pane().and_then(|p| p.tmux.as_ref()) {
                client.link.send(tmux::Request::Other, "detach");
            }
        } else if let Some(name) = step.strip_prefix("arrange:save:") {
            self.arrange_request = Some(arrange::Request::Save(name.to_string()));
        } else if let Some(name) = step.strip_prefix("arrange:restore:") {
            self.arrange_request = Some(arrange::Request::Restore(name.to_string()));
        } else if step == "key:enter" {
            if let Some(request) = self.arranger.as_ref().and_then(|panel| panel.accept()) {
                self.arrange_request = Some(request);
                self.arranger = None;
            }
        } else if let Some(text) = step.strip_prefix("replay:") {
            // Instant replay: `<left>`, `<right>`, `<home>`, `<end>`, or a
            // number of frames to move by.
            match text {
                "<left>" => self.replay_step(-1),
                "<right>" => self.replay_step(1),
                "<home>" => self.replay_step(i64::MIN / 2),
                "<end>" => self.replay_step(i64::MAX / 2),
                frames => self.replay_step(frames.parse().unwrap_or(0)),
            }
        } else if let Some(text) = step.strip_prefix("clips:") {
            // Keys for the paste history and snippets panel.
            let mut request = None;
            if let Some(panel) = &mut self.clips {
                match text {
                    "<enter>" => request = panel.accept(),
                    "<esc>" => {
                        if panel.cancel() {
                            self.clips = None;
                        }
                    }
                    "<tab>" => panel.switch(),
                    "<down>" => panel.step(1),
                    "<save>" => panel.save(),
                    "<delete>" => request = panel.delete(),
                    typed => panel.push(typed),
                }
            }
            self.clips_do(request);
        } else if let Some(text) = step.strip_prefix("find:") {
            // Type into the find field; `<enter>` as in copy mode.
            if text == "<enter>" {
                self.copy_find_done();
            } else if let Some(search) = self.find_field() {
                search.push(text);
            }
        } else if let Some(typed) = step.strip_prefix("copy:") {
            // Keys for copy mode: `^x` is Ctrl+x, `<esc>` and `<enter>`.
            let mut rest = typed;
            while let Some(c) = rest.chars().next() {
                let (input, used) = if let Some(after) = rest.strip_prefix("<esc>") {
                    (copymode::Input::Escape, rest.len() - after.len())
                } else if let Some(after) = rest.strip_prefix("<enter>") {
                    (copymode::Input::Enter, rest.len() - after.len())
                } else if let (true, Some(letter)) = (c == '^' && rest.len() > 1, rest.chars().nth(1)) {
                    (copymode::Input::Ctrl(letter), 1 + letter.len_utf8())
                } else {
                    (copymode::Input::Char(c), c.len_utf8())
                };
                rest = &rest[used..];
                self.copy_input(input);
            }
        } else if let Some(n) = step.strip_prefix("beltclick:").and_then(|n| n.parse::<usize>().ok()) {
            // A click on the toolbelt's nth entry (headers not counted).
            if let (Some(rect), Some(belt)) = (self.belt_rect(), &self.belt) {
                let items: Vec<toolbelt::Item> = belt
                    .rows(rect, self.gpu.scale)
                    .into_iter()
                    .filter_map(|r| match r.kind {
                        toolbelt::Kind::Item(item) => Some(item),
                        _ => None,
                    })
                    .collect();
                if let Some(item) = items.get(n).cloned() {
                    eprintln!("toolbelt click: {item:?}");
                    self.belt_click(item);
                }
            }
        } else if let Some((col, row)) = step.strip_prefix("cmdclick:").and_then(|at| at.split_once(',')) {
            // A Cmd+click on that cell of the focused pane.
            let found = match (col.parse::<usize>(), row.parse::<usize>(), self.focused_pane()) {
                (Ok(col), Ok(row), Some(pane)) => {
                    let link = pane.link_at((col, row));
                    let dir = pane.term.cwd.clone().map(PathBuf::from).or_else(|| pane.os_cwd());
                    link.map(|link| (link, dir, pane.profile))
                }
                _ => None,
            };
            eprintln!("cmd+click {col},{row}: {:?}", found.as_ref().map(|f| (&f.0.target, f.0.line, f.0.column)));
            if let Some((link, dir, profile)) = found {
                let p = self.profiles.get(profile);
                let (editor, command) = (p.open_files_with, p.open_files_command.clone());
                self.open_clicked(&link, editor, &command, dir, profile);
            }
        } else if let Some((col, row)) = step.strip_prefix("click2:").and_then(|at| at.split_once(',')) {
            // A double-click on that cell of the focused pane.
            let smart = self.cfg().smart_selection;
            if let (Ok(col), Ok(row), Some(pane)) = (col.parse::<usize>(), row.parse::<i64>(), self.focused_pane()) {
                let mode = if smart { SelMode::Smart } else { SelMode::Word };
                let range = sel_range(&pane.term, mode, (pane.term.top_id() + row, col));
                pane.sel = Some(Selection { mode, anchor: range, start: range.0, end: range.1, active: true });
            }
        } else if step == "accept_suggestion" {
            eprintln!("accept suggestion: {}", self.take_suggestion());
        } else if step == "dump" {
            if let Some(panel) = &self.clips {
                let rows: Vec<(String, String)> = panel.rows().into_iter().map(|(main, note, _)| (main, note)).collect();
                eprintln!("clips: {:?} filter {:?} selected {} naming {:?} title {:?} rows {rows:?}", panel.mode, panel.filter, panel.selected, panel.naming, panel.title);
                if panel.mode == clips::Mode::Ai {
                    eprintln!("ask ai panel: busy {} answer {:?} asked {:?}", panel.busy, panel.answer, panel.asked);
                }
            } else {
                eprintln!("clips: closed");
            }
            let clipboard = self.clipboard.as_mut().and_then(|c| c.get_text().ok());
            if let Some(pane) = self.focused_pane() {
                let selected = pane.sel.as_ref().filter(|s| s.active).map(|s| pane.term.selection_text(s.start, s.end));
                eprintln!("copy mode: {:?} label {:?}", pane.copy.as_ref().map(|m| (m.cursor, m.anchor)), pane.copy.as_ref().map(|m| m.label()));
                eprintln!("selection: {selected:?} view offset {}", pane.term.display_offset);
                // Only whether the clipboard holds the selection: never what else is in it.
                eprintln!("clipboard is the selection: {}", selected.is_some() && selected == clipboard);
            }
            if let Some(panel) = &self.passwords {
                eprintln!(
                    "passwords: {:?} visible {:?} chosen {:?} name {:?} secret {:?} warned {} deleting {} error {:?}",
                    panel.stage, panel.visible(), panel.chosen(), panel.name, panel.secret, panel.warned, panel.deleting, panel.error
                );
            } else {
                let echoing = self.echoing();
                eprintln!("passwords: closed (asking macOS: {}, not at a password prompt: {echoing})", self.unlocking);
            }
            eprintln!("timestamps: {}", self.timestamps);
            eprintln!("suggestion: {:?}", self.ghost);
            let layout: Vec<(Vec<usize>, bool)> = self.tabs.iter().map(|tab| (tab.root.leaves(), tab.zoomed)).collect();
            eprintln!("panes: {layout:?} front tab {} closed waiting {}", self.active + 1, self.closed.len());
            if let Some(pane) = self.focused_pane() {
                let rows: Vec<String> = pane.term.screen_rows().iter().map(|r| r.cells.iter().map(|c| c.c).collect::<String>().trim_end().to_string()).filter(|r| !r.is_empty()).collect();
                eprintln!("front pane {:?}: {rows:?}", pane.title());
                eprintln!("notes: {:?} spans {:?}", pane.term.notes, pane.term.note_spans());
            }
            if let (Some(rect), Some(belt)) = (self.belt_rect(), &self.belt) {
                let rows: Vec<String> = belt.rows(rect, self.gpu.scale).iter().map(|r| format!("{:?}", r.kind)).collect();
                eprintln!("toolbelt {rect:?}: {rows:?}");
            }
            if let Some(pane) = self.focused_pane() {
                let bar = pane.replay_bar().map(|(position, label)| format!("{position:.2} {label}"));
                let last = pane.replay.as_ref().map(|replay| {
                    let view = &replay.view;
                    let lines: Vec<String> = (0..view.rows as i64).filter_map(|id| view.line_text_at(id)).map(|l| l.0).filter(|l| !l.trim().is_empty()).collect();
                    lines.last().cloned().unwrap_or_default()
                });
                eprintln!("replay: {} frame(s), {} bytes; showing {bar:?}; last line {last:?}", pane.recorder.len(), pane.recorder.bytes());
            }
            eprintln!("status bar {:?}: {:?}", self.status_bar().map(|r| (r.y, r.h)), self.status_shown);
            for (index, tab) in self.tabs.iter().enumerate() {
                let front = if index == self.active { " (front)" } else { "" };
                eprintln!("tab {}{front}: tmux {:?}, {} pane(s)", index + 1, tab.tmux, tab.panes.len());
                for pane in &tab.panes {
                    let term = &pane.term;
                    let focus = if pane.id == tab.focus { "*" } else { " " };
                    eprintln!(
                        "  {focus}pane {} {}x{} at ({:.0},{:.0}) {:.0}x{:.0} tmux {:?} title {:?} shown {:?} badge {:?}",
                        pane.id, term.cols, term.rows, pane.rect.x, pane.rect.y, pane.rect.w, pane.rect.h,
                        pane.tmux_pane(), pane.title(), pane.display_title(self.profiles.get(pane.profile)), pane.badge(self.profiles.get(pane.profile))
                    );
                    for row in 0..term.rows as i64 {
                        let text = term.line_text_at(term.total_pushed + row).map(|l| l.0).unwrap_or_default();
                        if !text.trim().is_empty() {
                            eprintln!("    | {text}");
                        }
                    }
                }
            }
        } else if let Some(info) = keys::ACTIONS.iter().find(|a| a.id == step) {
            self.run_action(info.action);
        }
    }
}

/// Our split tree for a tmux layout. tmux splits have any number of
/// children; ours have two, so a row of three becomes a split of a split.
fn tmux_node(layout: &tmux::Layout, native: &dyn Fn(u32) -> usize) -> Node {
    match layout {
        tmux::Layout::Pane { id, .. } => Node::Leaf(native(*id)),
        tmux::Layout::Split { side, children, .. } => {
            let extent = |child: &tmux::Layout| if *side { child.size().0 } else { child.size().1 } as f32;
            let mut rest = children.iter().rev();
            let Some(last) = rest.next() else { return Node::Leaf(0) };
            let (mut node, mut size) = (tmux_node(last, native), extent(last));
            for child in rest {
                // Children are separated by a one-cell line.
                let total = extent(child) + 1.0 + size;
                let ratio = (extent(child) + 0.5) / total;
                node = Node::Split { side: *side, ratio, a: Box::new(tmux_node(child, native)), b: Box::new(node) };
                size = total;
            }
            node
        }
    }
}

/// The span a click at `pos` selects in the given mode.
/// Whether typing reaches every pane of a tab: input is broadcast to all
/// tabs, or to this one while it is the front tab.
fn broadcasts(all: bool, tab: bool, front: bool) -> bool {
    all || (tab && front)
}

fn sel_range(term: &Terminal, mode: SelMode, pos: Pos) -> (Pos, Pos) {
    match mode {
        SelMode::Char => (pos, pos),
        SelMode::Word => {
            let (a, b) = term.word_range(pos.0, pos.1);
            ((pos.0, a), (pos.0, b))
        }
        SelMode::Smart => term.smart_range(pos.0, pos.1),
        SelMode::Line => ((pos.0, 0), (pos.0, usize::MAX)),
    }
}

/// OS-specific window features.
mod platform {
    use crate::config::OptionMeta;
    use winit::window::Window;

    /// Blur whatever is behind the window's translucent areas (0 = off).
    #[cfg(target_os = "macos")]
    pub fn set_blur(window: &Window, radius: i32) {
        use objc2::msg_send;

        // The same private window-server call iTerm2 uses for its blur.
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGSMainConnectionID() -> i32;
            fn CGSSetWindowBackgroundBlurRadius(connection: i32, window: i32, radius: i32) -> i32;
        }
        let Some(ns_window) = ns_window(window) else { return };
        unsafe {
            let number: isize = msg_send![ns_window, windowNumber];
            CGSSetWindowBackgroundBlurRadius(CGSMainConnectionID(), number as i32, radius);
        }
    }

    /// Merge the title bar into the content area so the tab bar can be
    /// drawn in it, beside the traffic lights (or undo that).
    #[cfg(target_os = "macos")]
    pub fn set_tabs_in_titlebar(window: &Window, on: bool) {
        use objc2::msg_send;
        const FULL_SIZE_CONTENT_VIEW: usize = 1 << 15;
        let Some(ns_window) = ns_window(window) else { return };
        unsafe {
            let mask: usize = msg_send![ns_window, styleMask];
            let wanted = if on { mask | FULL_SIZE_CONTENT_VIEW } else { mask & !FULL_SIZE_CONTENT_VIEW };
            if wanted != mask {
                let _: () = msg_send![ns_window, setStyleMask: wanted];
            }
            let _: () = msg_send![ns_window, setTitlebarAppearsTransparent: on];
            // NSWindowTitleHidden = 1, NSWindowTitleVisible = 0.
            let _: () = msg_send![ns_window, setTitleVisibility: on as isize];
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_tabs_in_titlebar(_window: &Window, _on: bool) {}

    #[cfg(target_os = "macos")]
    fn ns_window(window: &Window) -> Option<*mut objc2::runtime::AnyObject> {
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        let view: *mut AnyObject = handle.ns_view.as_ptr().cast();
        let ns_window: *mut AnyObject = unsafe { msg_send![view, window] };
        (!ns_window.is_null()).then_some(ns_window)
    }

    /// Name of the view class that receives a click at a point in the title
    /// bar area (for diagnostics: it should be the terminal's own view).
    #[cfg(target_os = "macos")]
    pub fn titlebar_click_target(window: &Window) -> Option<String> {
        use objc2::runtime::AnyObject;
        use objc2::{msg_send, Encode, Encoding};
        #[repr(C)]
        struct Point(f64, f64);
        unsafe impl Encode for Point {
            const ENCODING: Encoding = Encoding::Struct("CGPoint", &[f64::ENCODING, f64::ENCODING]);
        }
        let ns_window = ns_window(window)?;
        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
        unsafe {
            let content: *mut AnyObject = msg_send![ns_window, contentView];
            let frame: *mut AnyObject = msg_send![content, superview];
            if frame.is_null() {
                return None;
            }
            // Window coordinates have their origin at the bottom left.
            let point = Point(size.width / 2.0, size.height - 12.0);
            let hit: *mut AnyObject = msg_send![frame, hitTest: point];
            if hit.is_null() {
                return Some("nothing".into());
            }
            let same = hit == content;
            let class = (*hit).class().name().to_string();
            Some(if same { format!("{class} (the terminal view)") } else { class })
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_blur(window: &Window, radius: i32) {
        window.set_blur(radius > 0);
    }

    #[cfg(target_os = "macos")]
    pub fn set_option_meta(window: &Window, meta: OptionMeta) {
        use winit::platform::macos::{OptionAsAlt, WindowExtMacOS};
        window.set_option_as_alt(match meta {
            OptionMeta::Neither => OptionAsAlt::None,
            OptionMeta::Left => OptionAsAlt::OnlyLeft,
            OptionMeta::Right => OptionAsAlt::OnlyRight,
            OptionMeta::Both => OptionAsAlt::Both,
        });
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_option_meta(_window: &Window, _meta: OptionMeta) {}

    /// Open a link the user clicked. Only web, mail and FTP addresses are
    /// handed to their applications; a `file:` link is shown in Finder
    /// rather than opened, since opening could run it. Anything else that
    /// terminal output asks for is ignored.
    pub fn open_link(target: &str) {
        let lower = target.to_ascii_lowercase();
        let web = ["http://", "https://", "ftp://", "mailto:"].iter().any(|p| lower.starts_with(p));
        let mut command = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        if web {
            command.arg(target);
        } else if lower.starts_with("file://") && cfg!(target_os = "macos") {
            // file://host/path
            let rest = &target[7..];
            let Some(slash) = rest.find('/') else { return };
            command.arg("-R").arg(crate::term::percent_decode(&rest[slash..]));
        } else {
            return;
        }
        if let Err(e) = command.spawn() {
            eprintln!("zero: could not open {target}: {e}");
        }
    }

    /// Open a clicked file in an editor, off the UI thread. If the editor
    /// cannot be found, the file opens in its default application instead.
    pub fn open_in_editor(launch: crate::editor::Launch, path: std::path::PathBuf, dir: Option<std::path::PathBuf>) {
        use crate::editor::Launch;
        use std::process::{Command, Stdio};
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        let (mut command, fallback) = match launch {
            Launch::Default => return open_path(&path),
            Launch::Url(url) => {
                let mut c = Command::new(opener);
                c.arg(url);
                (c, true)
            }
            Launch::Exec(argv) => {
                let mut c = Command::new(&argv[0]);
                c.args(&argv[1..]);
                (c, true)
            }
            Launch::Shell { script, .. } => {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
                let mut c = Command::new(shell);
                c.args(["-l", "-c", &script]);
                (c, false)
            }
        };
        if let Some(dir) = dir.filter(|d| d.is_dir()) {
            command.current_dir(dir);
        }
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        std::thread::spawn(move || {
            // Waited for, so that no finished child is left behind.
            let worked = match command.status() {
                Ok(status) if status.success() => true,
                Ok(status) => {
                    eprintln!("zero: opening {} failed ({status})", path.display());
                    false
                }
                Err(e) => {
                    eprintln!("zero: could not open {}: {e}", path.display());
                    false
                }
            };
            if !worked && fallback {
                open_path(&path);
            }
        });
    }

    /// Open a file or folder the user clicked, in its default application.
    /// Anything that opening would run instead (programs, scripts marked
    /// executable, app bundles, installers) is only shown in its folder.
    pub fn open_path(path: &std::path::Path) {
        const RUNS: &[&str] = &[
            "app", "command", "tool", "pkg", "mpkg", "dmg", "workflow", "action", "scpt", "scptd",
            "terminal", "jar", "webloc", "inetloc", "fileloc", "prefpane", "kext", "osax", "service",
            "shortcut",
        ];
        let Ok(meta) = std::fs::metadata(path) else { return };
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = meta.is_file();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let runs = executable || RUNS.contains(&ext.as_str());
        let mut command = std::process::Command::new(if cfg!(target_os = "macos") { "open" } else { "xdg-open" });
        if runs {
            if !cfg!(target_os = "macos") {
                return;
            }
            command.arg("-R");
        }
        if let Err(e) = command.arg(path).spawn() {
            eprintln!("zero: could not open {}: {e}", path.display());
        }
    }

    /// Show a window on every desktop (Space) and over full-screen apps.
    #[cfg(target_os = "macos")]
    pub fn join_all_spaces(window: &Window) {
        use objc2::msg_send;
        // NSWindowCollectionBehaviorCanJoinAllSpaces | …FullScreenAuxiliary
        const BEHAVIOR: usize = 1 << 0 | 1 << 8;
        if let Some(ns_window) = ns_window(window) {
            unsafe {
                let _: () = msg_send![ns_window, setCollectionBehavior: BEHAVIOR];
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn join_all_spaces(_window: &Window) {}

    /// Make a whole window more or less see-through (1 is opaque).
    #[cfg(target_os = "macos")]
    pub fn set_alpha(window: &Window, alpha: f64) {
        if let Some(ns_window) = ns_window(window) {
            unsafe {
                let _: () = objc2::msg_send![ns_window, setAlphaValue: alpha];
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn set_alpha(_window: &Window, _alpha: f64) {}

    /// Height of the menu bar, in points.
    #[cfg(target_os = "macos")]
    pub fn menu_bar_height() -> f64 {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let menu: *mut AnyObject = msg_send![app, mainMenu];
            if menu.is_null() {
                return 0.0;
            }
            msg_send![menu, menuBarHeight]
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn menu_bar_height() -> f64 {
        0.0
    }

    /// Another application, kept so the focus can be handed back to it.
    pub struct App(#[cfg(target_os = "macos")] *mut objc2::runtime::AnyObject);

    #[cfg(target_os = "macos")]
    impl App {
        /// The application in front, unless that is us.
        pub fn frontmost() -> Option<App> {
            use objc2::runtime::AnyObject;
            use objc2::{class, msg_send};
            unsafe {
                let workspace: *mut AnyObject = msg_send![class!(NSWorkspace), sharedWorkspace];
                let app: *mut AnyObject = msg_send![workspace, frontmostApplication];
                if app.is_null() {
                    return None;
                }
                let pid: i32 = msg_send![app, processIdentifier];
                if pid == std::process::id() as i32 {
                    return None;
                }
                let app: *mut AnyObject = msg_send![app, retain];
                Some(App(app))
            }
        }

        pub fn activate(&self) {
            use objc2::msg_send;
            unsafe {
                let _: bool = msg_send![self.0, activateWithOptions: 0usize];
            }
        }
    }

    #[cfg(target_os = "macos")]
    impl Drop for App {
        fn drop(&mut self) {
            unsafe {
                let _: () = objc2::msg_send![self.0, release];
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    impl App {
        pub fn frontmost() -> Option<App> {
            None
        }
        pub fn activate(&self) {}
    }

    /// Register the system-wide shortcut (Carbon modifier flags and key
    /// code), replacing any earlier one; `None` just removes it. Pressing
    /// it sends [`UserEvent::Hotkey`]. Returns whether a shortcut is now
    /// registered.
    #[cfg(target_os = "macos")]
    pub fn register_hotkey(
        key: Option<(u32, u32)>,
        proxy: winit::event_loop::EventLoopProxy<crate::UserEvent>,
    ) -> bool {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicPtr, Ordering};
        use std::sync::OnceLock;

        #[repr(C)]
        struct EventTypeSpec {
            class: u32,
            kind: u32,
        }
        #[repr(C)]
        struct EventHotKeyId {
            signature: u32,
            id: u32,
        }
        #[link(name = "Carbon", kind = "framework")]
        extern "C" {
            fn GetApplicationEventTarget() -> *mut c_void;
            fn InstallEventHandler(
                target: *mut c_void,
                handler: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
                count: usize,
                types: *const EventTypeSpec,
                user_data: *mut c_void,
                out: *mut *mut c_void,
            ) -> i32;
            fn RegisterEventHotKey(
                code: u32,
                modifiers: u32,
                id: EventHotKeyId,
                target: *mut c_void,
                options: u32,
                out: *mut *mut c_void,
            ) -> i32;
            fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
        }
        static PROXY: OnceLock<winit::event_loop::EventLoopProxy<crate::UserEvent>> = OnceLock::new();
        static REGISTERED: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

        extern "C" fn pressed(_next: *mut c_void, _event: *mut c_void, _data: *mut c_void) -> i32 {
            if let Some(proxy) = PROXY.get() {
                let _ = proxy.send_event(crate::UserEvent::Hotkey);
            }
            0
        }

        unsafe {
            if PROXY.set(proxy).is_ok() {
                // 'keyb', kEventHotKeyPressed
                let spec = EventTypeSpec { class: 0x6b65_7962, kind: 5 };
                let target = GetApplicationEventTarget();
                InstallEventHandler(target, pressed, 1, &spec, std::ptr::null_mut(), std::ptr::null_mut());
            }
            let old = REGISTERED.swap(std::ptr::null_mut(), Ordering::SeqCst);
            if !old.is_null() {
                UnregisterEventHotKey(old);
            }
            let Some((modifiers, code)) = key else { return false };
            let mut hotkey = std::ptr::null_mut();
            let id = EventHotKeyId { signature: 0x5a45_524f, id: 1 }; // 'ZERO'
            let status = RegisterEventHotKey(code, modifiers, id, GetApplicationEventTarget(), 0, &mut hotkey);
            if status != 0 || hotkey.is_null() {
                return false;
            }
            REGISTERED.store(hotkey, Ordering::SeqCst);
            true
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn register_hotkey(
        _key: Option<(u32, u32)>,
        _proxy: winit::event_loop::EventLoopProxy<crate::UserEvent>,
    ) -> bool {
        false
    }

    /// Holding a key must repeat it, as in every terminal, rather than open
    /// the accent menu that macOS shows in text fields.
    #[cfg(target_os = "macos")]
    pub fn disable_press_and_hold() {
        use objc2::runtime::AnyObject;
        use objc2::{class, msg_send};
        unsafe {
            let defaults: *mut AnyObject = msg_send![class!(NSUserDefaults), standardUserDefaults];
            let key: *mut AnyObject =
                msg_send![class!(NSString), stringWithUTF8String: c"ApplePressAndHoldEnabled".as_ptr()];
            if !defaults.is_null() && !key.is_null() {
                let _: () = msg_send![defaults, setBool: false, forKey: key];
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn disable_press_and_hold() {}

    /// Start a helper process without waiting for it or leaving a zombie.
    fn launch(mut command: std::process::Command, what: &str) {
        use std::process::Stdio;
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        match command.spawn() {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => eprintln!("zero: could not {what}: {e}"),
        }
    }

    /// Post a notification (from a trigger).
    pub fn notify(text: &str) {
        // The text is passed as an argument, not spliced into the script.
        let mut command;
        if cfg!(target_os = "macos") {
            command = std::process::Command::new("osascript");
            command.args(["-e", "on run argv", "-e", "display notification (item 1 of argv) with title \"Zero\""]);
            command.args(["-e", "end run", "--", text]);
        } else {
            command = std::process::Command::new("notify-send");
            command.args(["--", "Zero", text]);
        }
        launch(command, "post a notification");
    }

    /// Run a trigger's shell command. The matched text is `$0` and its
    /// groups `$1`…, so it is never interpreted as shell syntax.
    pub fn run_command(script: &str, args: &[String], cwd: Option<&std::path::Path>) {
        let mut command = std::process::Command::new("/bin/sh");
        command.arg("-c").arg(script).args(args);
        if let Some(dir) = cwd.filter(|d| d.is_dir()) {
            command.current_dir(dir);
        }
        launch(command, "run a trigger's command");
    }

    #[cfg(target_os = "macos")]
    pub fn beep() {
        #[link(name = "AppKit", kind = "framework")]
        extern "C" {
            fn NSBeep();
        }
        unsafe { NSBeep() }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn beep() {}
}

struct App {
    proxy: EventLoopProxy<UserEvent>,
    store: Store,
    /// The application that was in front when the hotkey window was shown,
    /// to give the focus back to.
    previous_app: Option<platform::App>,
    /// The system-wide shortcut currently registered.
    hotkey: String,
    /// Diagnostic: steps from ZERO_SCRIPT still to run, with when.
    script: Vec<(Instant, String)>,
    /// Profile for the first window (`--profile`), if not the default.
    first_profile: Option<u32>,
    /// Saved window arrangements, the one last saved or opened, and one
    /// to open at launch instead of the configured one (`--arrangement`).
    book: arrange::Book,
    last_arrangement: String,
    first_arrangement: Option<String>,
    windows: Vec<State>,
    settings: Option<SettingsWindow>,
    /// The AI chat, while it is open.
    chat: Option<chatting::ChatSession>,
    /// The scripting API's socket while it is switched on, the callers
    /// that asked for events, and what they were last told.
    api: Option<api::Server>,
    subscribers: Vec<api::Stream>,
    told: scripting::Told,
    /// The session kept on disk to restore next time, while that is
    /// switched on and this Zero is the one keeping it; and when it is
    /// next written.
    session: Option<session::Session>,
    next_save: Instant,
    /// Saved snippets, and what was lately copied or pasted (in memory
    /// only).
    snippets: clips::Book,
    history: clips::History,
    /// The commands run in every session, as shell integration told them.
    commands: commands::Log,
}

impl App {
    fn open_window(&mut self, event_loop: &ActiveEventLoop, origin: Origin) {
        match State::new(event_loop, self.proxy.clone(), &self.store, origin) {
            Ok(state) => self.windows.push(state),
            Err(e) => eprintln!("zero: could not open a window: {e:#}"),
        }
    }

    /// Register (or change, or drop) the system-wide shortcut to match the
    /// settings.
    fn sync_hotkey(&mut self) {
        let wanted = self.store.default_profile().hotkey.trim().to_string();
        if wanted == self.hotkey {
            return;
        }
        let ok = platform::register_hotkey(keys::hotkey_code(&wanted), self.proxy.clone());
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("zero: hotkey {wanted:?} registered: {ok}");
        }
        if !wanted.is_empty() && !ok {
            eprintln!("zero: could not register the hotkey {wanted:?} (is another application using it?)");
        }
        self.hotkey = wanted;
    }

    /// The hotkey was pressed: show the hotkey window, creating it the
    /// first time, or hide it if it is in front.
    fn toggle_hotkey_window(&mut self, event_loop: &ActiveEventLoop) {
        let index = match self.windows.iter().position(|s| s.hotkey) {
            Some(index) => index,
            None => {
                let name = &self.store.default_profile().hotkey_profile;
                let profile = self.store.profiles.iter().find(|p| !name.is_empty() && p.name == *name).map(|p| p.id);
                self.open_window(event_loop, Origin { profile, hotkey: true, ..Origin::default() });
                match self.windows.iter().position(|s| s.hotkey) {
                    Some(index) => index,
                    None => return,
                }
            }
        };
        let state = &mut self.windows[index];
        if state.shown.is_some() && state.focused {
            self.hide_hotkey_window(index);
        } else {
            // Remember who had the focus, unless we are just being brought
            // back to the front.
            if state.shown.is_none() {
                self.previous_app = platform::App::frontmost();
            }
            state.show_hotkey_window();
        }
    }

    /// Hide the hotkey window and give the focus back to whoever had it.
    fn hide_hotkey_window(&mut self, index: usize) {
        let Some(state) = self.windows.get_mut(index) else { return };
        state.hide_hotkey_window();
        // Another of our own windows may have taken the focus instead.
        let ours = self.windows.iter().any(|s| s.focused && !s.hotkey);
        if let Some(app) = self.previous_app.take() {
            if !ours {
                app.activate();
            }
        }
    }

    fn open_settings(&mut self, event_loop: &ActiveEventLoop, from: usize) {
        if let Some(settings) = &self.settings {
            settings.window.focus_window();
            return;
        }
        let Some(state) = self.windows.get(from) else { return };
        let (device, queue) = (state.gpu.device.clone(), state.gpu.queue.clone());
        let form = settings::SettingsUi::new(&self.store);
        match SettingsWindow::new(event_loop, &state.instance, &state.adapter, device, queue, "Zero Settings", (760.0, 600.0), form)
        {
            Ok(mut settings) => {
                settings.ui.snippets = self.snippets.list.clone();
                settings.ui.arrangements = self.book.list.iter().map(|a| a.name.clone()).collect();
                self.settings = Some(settings);
            }
            Err(e) => eprintln!("zero: could not open settings: {e:#}"),
        }
    }

    /// Apply and save whatever the settings window changed.
    fn sync_settings(&mut self) {
        let Some(settings) = &mut self.settings else { return };
        // Snippets edited there: those that are whole are saved.
        let snippets = settings.ui.snippets_result();
        if snippets != self.snippets.list {
            if let Err(e) = self.snippets.replace(snippets) {
                eprintln!("zero: could not save snippets: {e}");
            }
        }
        let edited = settings.ui.result();
        if edited == self.store {
            return;
        }
        self.store = edited;
        for state in &mut self.windows {
            state.apply_config(&self.store);
        }
        self.sync_hotkey();
        self.sync_api();
        self.sync_session();
        self.commands.set_keep(self.store.default_profile().save_command_history);
        if let Err(e) = self.store.save() {
            eprintln!("zero: could not save settings: {e}");
        }
    }

    /// Save, open or delete a window arrangement, as the panel in the
    /// window at `index` asked.
    fn arrange(&mut self, event_loop: &ActiveEventLoop, index: usize, request: arrange::Request) {
        let saved = match request {
            arrange::Request::Save(name) => {
                let windows: Vec<arrange::Window> = self.windows.iter().filter_map(State::arrangement).collect();
                if windows.is_empty() {
                    return;
                }
                self.last_arrangement = name.clone();
                self.book.put(arrange::Arrangement { name, windows })
            }
            arrange::Request::Restore(name) => {
                self.last_arrangement = name.clone();
                self.restore_arrangement(event_loop, &name);
                Ok(())
            }
            arrange::Request::Delete(name) => {
                let result = self.book.remove(&name);
                // The panel stays open, without it.
                if let Some(state) = self.windows.get_mut(index) {
                    let at = state.arranger.as_ref().map_or(0, |panel| panel.selected);
                    let mut panel = arrange::Panel::new(arrange::Mode::Restore, &self.book, "");
                    panel.selected = at.min(panel.rows.len().saturating_sub(1));
                    state.arranger = Some(panel);
                    state.window.request_redraw();
                }
                result
            }
        };
        if let Err(e) = saved {
            eprintln!("zero: could not save window arrangements: {e}");
        }
        if let Some(settings) = &mut self.settings {
            settings.ui.arrangements = self.book.list.iter().map(|a| a.name.clone()).collect();
        }
    }

    /// Open the windows of a saved arrangement, beside those already open.
    /// Returns how many it opened.
    fn restore_arrangement(&mut self, event_loop: &ActiveEventLoop, name: &str) -> usize {
        let Some(arrangement) = self.book.get(name).cloned() else { return 0 };
        let before = self.windows.len();
        for window in arrangement.windows {
            self.open_saved(event_loop, window, HashMap::new());
        }
        self.windows.len() - before
    }

    /// Open a saved window where it was, its panes showing `contents`.
    fn open_saved(&mut self, event_loop: &ActiveEventLoop, window: arrange::Window, contents: HashMap<String, Vec<u8>>) {
        // A place that is no longer on any screen (a display was
        // unplugged) is left to the system.
        let (x, y) = window.position;
        let on_screen = event_loop.available_monitors().any(|monitor| {
            let (at, size) = (monitor.position(), monitor.size());
            let margin = 60;
            x + margin >= at.x && x + margin < at.x + size.width as i32 && y >= at.y && y + margin < at.y + size.height as i32
        });
        let position = on_screen.then(|| PhysicalPosition::new(x, y));
        self.open_window(event_loop, Origin { position, layout: Some(window), contents, ..Origin::default() });
    }

    // ---- session restoration ----------------------------------------------

    /// Start or stop keeping the session, to match the settings. Switched
    /// off, what was kept is removed.
    fn sync_session(&mut self) {
        let wanted = self.store.default_profile().restore_session;
        if wanted && self.session.is_none() {
            self.session = session::Session::open(config::config_path());
            self.next_save = Instant::now();
        } else if !wanted {
            let old = self.session.take().or_else(|| {
                session::Session::exists(config::config_path()).then(|| session::Session::open(config::config_path()))?
            });
            if let Some(mut session) = old {
                session.clear();
            }
        }
    }

    /// Reopen the windows of the last run. Returns how many it opened.
    fn restore_session(&mut self, event_loop: &ActiveEventLoop) -> usize {
        let Some(mut saved) = self.session.as_ref().and_then(|session| session.load()) else { return 0 };
        let before = self.windows.len();
        for window in std::mem::take(&mut saved.windows) {
            let contents = saved.take(&window);
            self.open_saved(event_loop, window, contents);
        }
        self.windows.len() - before
    }

    /// Write the session as it is now: every window's layout, and the
    /// panes that have changed (or `all` of them).
    fn save_session(&mut self, all: bool) {
        let Some(session) = &mut self.session else { return };
        let (mut windows, mut panes) = (Vec::new(), Vec::new());
        for state in &mut self.windows {
            if let Some((window, contents)) = state.session_state(session, all) {
                windows.push(window);
                panes.extend(contents);
            }
        }
        if windows.is_empty() {
            return session.clear();
        }
        match session.save(windows, panes) {
            Ok(wrote) => {
                if wrote > 0 && std::env::var_os("ZERO_DEBUG").is_some() {
                    eprintln!("zero: session saved ({wrote} file(s) written)");
                }
            }
            Err(e) => eprintln!("zero: could not save the session: {e}"),
        }
    }

    /// Show or hide the status bar, in every window, and remember it.
    fn toggle_status_bar(&mut self) {
        let on = !self.store.default_profile().status_bar;
        for profile in &mut self.store.profiles {
            profile.status_bar = on;
        }
        if let Some(settings) = &mut self.settings {
            settings.ui.set_status_bar(on);
        }
        for state in &mut self.windows {
            state.apply_config(&self.store);
        }
        if let Err(e) = self.store.save() {
            eprintln!("zero: could not save settings: {e}");
        }
    }

    /// Act on what the window at `index` asked the application to do.
    fn serve(&mut self, event_loop: &ActiveEventLoop, index: usize) {
        if self.windows.get(index).is_some_and(|s| s.wants_hide) {
            self.hide_hotkey_window(index);
        }
        // Quitting keeps the session for next time; a window that is
        // closed is gone from it, and with the last one the session.
        if self.windows.get(index).is_some_and(|s| s.quit) {
            self.save_session(false);
            self.settings = None;
            self.windows.clear();
            event_loop.exit();
            return;
        }
        if self.windows.get(index).is_some_and(|s| s.close) {
            self.windows.remove(index);
            self.save_session(false);
            // Closing the last terminal window ends the app.
            if self.windows.is_empty() {
                self.settings = None;
                event_loop.exit();
            }
            return;
        }
        let quick = self.windows.get(index).is_some_and(|s| s.wants_clips == Some(clips::Mode::Quick));
        let places = if quick { self.places(index) } else { Vec::new() };
        let mut go = None;
        let Some(state) = self.windows.get_mut(index) else { return };
        for text in state.remembered.drain(..) {
            self.history.remember(&text);
        }
        for ran in state.ran.drain(..) {
            if let Err(e) = self.commands.record(ran) {
                eprintln!("zero: could not save the command history: {e}");
            }
        }
        if let Some(belt) = &mut state.belt {
            // The command history's newest directories and commands.
            let entries = &self.commands.list;
            belt.dirs = toolbelt::recent(entries.iter().map(|e| e.dir.as_str()), 8);
            belt.commands = toolbelt::recent(entries.iter().map(|e| e.command.as_str()).filter(|c| !c.contains('\n')), 40);
        }
        if std::mem::take(&mut state.wants_complete) {
            // Autocomplete: one suggestion is typed straight away, several
            // are listed, none is a beep. The shortcut again closes the list.
            let open = state.clips.as_ref().is_some_and(|panel| panel.mode == clips::Mode::Complete);
            let history: Vec<String> = self.commands.list.iter().map(|entry| entry.command.clone()).collect();
            let found = state.focused_pane().filter(|_| !open).map(|pane| complete::candidates(&pane.term, &history).1);
            state.clips = None;
            let debug = std::env::var_os("ZERO_DEBUG").is_some();
            if debug {
                let before = state.focused_pane().map(|pane| (pane.term.before_cursor(), pane.term.typed()));
                eprintln!("autocomplete: before the cursor {before:?}; found {found:?}");
            }
            match found.as_deref() {
                None => {}
                // (Quietly, when being debugged.)
                Some([]) if debug => {}
                Some([]) => platform::beep(),
                Some([only]) => {
                    state.type_into(|_| Some(only.insert.clone()));
                }
                Some(list) => {
                    let mut panel = clips::Panel::new(clips::Mode::Complete, &clips::History::default(), &clips::Book::default(), None);
                    let note = |c: &complete::Candidate| if c.command { "history" } else { "on screen" };
                    panel.completions = list.iter().map(|c| (c.text.clone(), note(c).to_string(), c.insert.clone())).collect();
                    (state.picker, state.passwords, state.arranger) = (None, None, None);
                    state.clips = Some(panel);
                }
            }
            state.reset_blink();
            state.window.request_redraw();
        }
        if let Some(mode) = state.wants_clips.take() {
            // The same shortcut again closes the panel; the other one
            // shows the other list.
            let open = state.clips.as_ref().is_some_and(|panel| panel.mode == mode);
            let selection = state.selected_text();
            state.picker = None;
            state.passwords = None;
            state.arranger = None;
            state.clips = (!open).then(|| {
                let mut panel = clips::Panel::new(mode, &self.history, &self.snippets, selection);
                panel.commands = self.commands.rows(clock::now());
                panel.places = places;
                panel
            });
            state.reset_blink();
            state.window.request_redraw();
        }
        if let Some(request) = state.clip_request.take() {
            let saved = match request {
                clips::Request::Save(snippet) => self.snippets.put(snippet),
                clips::Request::DeleteSnippet(title) => self.snippets.remove(&title),
                clips::Request::ForgetCommand(command) => self.commands.forget(&command),
                clips::Request::Forget(text) => {
                    self.history.forget(&text);
                    Ok(())
                }
                clips::Request::Go(key) => {
                    go = Some(key);
                    Ok(())
                }
                clips::Request::Paste(_) | clips::Request::Type(_) | clips::Request::Annotate(_) | clips::Request::Coprocess(_) | clips::Request::AskAi(_) => Ok(()),
            };
            if let Err(e) = saved {
                eprintln!("zero: could not save snippets: {e}");
            }
            if let Some(panel) = &mut state.clips {
                panel.refresh(&self.history, &self.snippets, self.commands.rows(clock::now()));
            }
            state.window.request_redraw();
            if let Some(settings) = &mut self.settings {
                settings.ui.snippets = self.snippets.list.clone();
            }
        }
        let steps = std::mem::take(&mut state.cycle_window);
        let settings = std::mem::take(&mut state.wants_settings);
        let status_bar = std::mem::take(&mut state.wants_status_bar);
        let request = state.arrange_request.take();
        if let Some(mode) = state.wants_arranger.take() {
            // The same shortcut again closes the panel.
            let open = state.arranger.as_ref().is_some_and(|panel| panel.mode == mode);
            state.picker = None;
            state.passwords = None;
            state.clips = None;
            state.arranger = (!open).then(|| arrange::Panel::new(mode, &self.book, &self.last_arrangement));
            state.reset_blink();
            state.window.request_redraw();
        }
        let origin = std::mem::take(&mut state.wants_window).then(|| state.origin());
        let chat = std::mem::take(&mut state.wants_chat);
        if steps != 0 {
            let count = self.windows.len() as isize;
            let next = (index as isize + steps).rem_euclid(count) as usize;
            self.windows[next].window.focus_window();
        }
        if settings {
            self.open_settings(event_loop, index);
        }
        if status_bar {
            self.toggle_status_bar();
        }
        if let Some(request) = request {
            self.arrange(event_loop, index, request);
        }
        if let Some(origin) = origin {
            self.open_window(event_loop, origin);
        }
        if let Some(key) = go {
            self.go(event_loop, index, &key);
        }
        if chat {
            self.open_chat(event_loop, index);
        }
    }

    /// Open Quickly's list, for the window at `index`: every pane (that
    /// window's first), then a new tab with each profile, then each saved
    /// arrangement. Each is a name, a note and a key for [`Self::go`].
    fn places(&self, index: usize) -> Vec<(String, String, String)> {
        let home = std::env::var("HOME").unwrap_or_default();
        let mut order: Vec<usize> = (0..self.windows.len()).collect();
        order.sort_by_key(|i| *i != index);
        let mut out = Vec::new();
        for i in order {
            let state = &self.windows[i];
            for (t, tab) in state.tabs.iter().enumerate() {
                for pane in &tab.panes {
                    let mut note = Vec::new();
                    if let Some(dir) = scripting::pane_cwd(pane) {
                        note.push(match dir.strip_prefix(&home) {
                            Some(rest) if !home.is_empty() => format!("~{rest}"),
                            _ => dir,
                        });
                    }
                    if let Io::Pty(pty) = &pane.io {
                        if let Some(job) = pty.foreground() {
                            note.push(job);
                        }
                    }
                    if let Some(host) = &pane.term.host {
                        note.push(host.clone());
                    }
                    let profile = &self.store.get(pane.profile).name;
                    if pane.profile != self.store.default_profile().id {
                        note.push(profile.clone());
                    }
                    let place = if i == index { format!("tab {}", t + 1) } else { format!("window {} tab {}", state.serial, t + 1) };
                    note.push(place);
                    out.push((pane.display_title(self.store.get(pane.profile)), note.join(" \u{b7} "), format!("pane:{}", api::pane_id(state.serial, pane.id))));
                }
            }
        }
        for profile in &self.store.profiles {
            out.push((format!("New tab: {}", profile.name), "profile".into(), format!("profile:{}", profile.id)));
        }
        for arrangement in &self.book.list {
            out.push((format!("Restore: {}", arrangement.name), arrangement.summary(), format!("arrangement:{}", arrangement.name)));
        }
        out
    }

    /// Go where Open Quickly's `key` leads, from the window at `index`.
    fn go(&mut self, event_loop: &ActiveEventLoop, index: usize, key: &str) {
        if let Some(pane) = key.strip_prefix("pane:") {
            let Some((serial, id)) = api::parse_pane_id(pane) else { return };
            let Some(state) = self.windows.iter_mut().find(|s| s.serial == serial) else { return };
            if state.api_focus(id).is_ok() {
                state.window.set_visible(true);
                state.window.focus_window();
                state.window.request_redraw();
            }
        } else if let Some(profile) = key.strip_prefix("profile:").and_then(|id| id.parse::<u32>().ok()) {
            if let Some(state) = self.windows.get_mut(index) {
                state.new_tab_with(profile);
                state.window.request_redraw();
            }
        } else if let Some(name) = key.strip_prefix("arrangement:") {
            self.arrange(event_loop, index, arrange::Request::Restore(name.to_string()));
        }
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.windows.is_empty() {
            return;
        }
        // The windows of the last run, unless something else was asked
        // for; failing those, the arrangement asked for or set to open at
        // launch; otherwise (or if it is gone) one new window.
        self.sync_session();
        if self.first_arrangement.is_none() && self.first_profile.is_none() {
            let restored = self.restore_session(event_loop);
            if restored > 0 && std::env::var_os("ZERO_DEBUG").is_some() {
                eprintln!("zero: restored {restored} window(s) from the last session");
            }
        }
        let wanted = match (&self.first_arrangement, self.first_profile) {
            _ if !self.windows.is_empty() => String::new(),
            (Some(name), _) => name.clone(),
            (None, None) => self.store.default_profile().startup_arrangement.clone(),
            (None, Some(_)) => String::new(),
        };
        if !wanted.is_empty() && self.restore_arrangement(event_loop, &wanted) > 0 {
            self.last_arrangement = wanted;
        }
        if self.windows.is_empty() {
            self.open_window(event_loop, Origin { profile: self.first_profile, ..Origin::default() });
        }
        if self.windows.is_empty() {
            event_loop.exit();
            return;
        }
        // A config file that could not be read is said in the first window.
        if let Some(problem) = config::problem() {
            if let Some(pane) = self.windows[0].focused_pane() {
                pane.term.notice(&format!("zero: {problem}"));
            }
        }
        self.sync_hotkey();
        self.sync_api();
        // From here on the session on disk is this run's.
        self.save_session(true);
        // Diagnostic: ZERO_TABS=A,B opens a tab per named profile at launch
        // and then walks back through the tabs.
        if let Ok(names) = std::env::var("ZERO_TABS") {
            let state = &mut self.windows[0];
            for name in names.split(',') {
                let found = self.store.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim()));
                if let Some(profile) = found {
                    state.new_tab_with(profile.id);
                }
            }
            for _ in 0..state.tabs.len() {
                state.cycle_tab(-1);
            }
        }
        // Diagnostic: ZERO_SPLITS=A,B splits the first pane once per named
        // profile, then moves the focus back through the panes.
        if let Ok(names) = std::env::var("ZERO_SPLITS") {
            let state = &mut self.windows[0];
            for name in names.split(',') {
                let found = self.store.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim()));
                if let Some(profile) = found {
                    state.split_with(true, profile);
                }
            }
            let panes = state.tabs.get(state.active).map_or(0, |t| t.panes.len());
            for _ in 0..panes {
                state.cycle_pane(-1);
            }
            if let Some(tab) = state.tabs.get(state.active) {
                for pane in &tab.panes {
                    let name = &state.profiles.get(pane.profile).name;
                    eprintln!("zero: pane {name:?}: {}x{} cells of {:?} px", pane.term.cols, pane.term.rows, pane.cell);
                }
            }
        }
        // Diagnostic: ZERO_WINDOWS=n opens n windows at launch, each from
        // the one before, the way Cmd+N does.
        let extra = std::env::var("ZERO_WINDOWS").ok().and_then(|n| n.parse::<usize>().ok()).unwrap_or(1);
        for _ in 1..extra.min(8) {
            let origin = self.windows.last_mut().map(State::origin).unwrap_or_default();
            if std::env::var_os("ZERO_DEBUG").is_some() {
                eprintln!("zero: opening a window at {:?} in {:?}", origin.position, origin.dir);
            }
            self.open_window(event_loop, origin);
        }
        if std::env::var_os("ZERO_DEBUG").is_some() {
            eprintln!("zero: {} window(s) open", self.windows.len());
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        let id = match event {
            UserEvent::Wake(id) => id,
            UserEvent::Hotkey => return self.toggle_hotkey_window(event_loop),
            UserEvent::Api(call) => return self.api_call(event_loop, call),
            UserEvent::Chat(event) => {
                self.chat_event(event);
                return;
            }
            UserEvent::Suggested(id, serial, line, answer) => {
                if let Some(state) = self.windows.iter_mut().find(|s| s.window.id() == id) {
                    state.suggested(serial, line, answer);
                }
                return;
            }
            UserEvent::Ai(id, serial, answer) => {
                if let Some(state) = self.windows.iter_mut().find(|s| s.window.id() == id) {
                    state.ai_answered(serial, answer);
                }
                return;
            }
            UserEvent::Unlocked(id, ok) => {
                if let Some(state) = self.windows.iter_mut().find(|s| s.window.id() == id) {
                    state.unlocked(ok);
                }
                return;
            }
        };
        let Some(index) = self.windows.iter().position(|s| s.window.id() == id) else { return };
        self.windows[index].on_wake();
        // The last shell exiting closes its window.
        self.serve(event_loop, index);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if self.chat.as_ref().is_some_and(|c| c.window.window.id() == id) {
            let close = self.chat.as_mut().is_some_and(|c| c.window.on_event(&event));
            self.sync_chat();
            if close {
                self.chat = None;
            }
            return;
        }
        if self.settings.as_ref().is_some_and(|s| s.window.id() == id) {
            let close = self.settings.as_mut().is_some_and(|s| s.on_event(&event));
            self.sync_settings();
            if close {
                self.settings = None;
            }
            return;
        }

        let Some(index) = self.windows.iter().position(|s| s.window.id() == id) else { return };
        let state = &mut self.windows[index];
        match event {
            WindowEvent::CloseRequested => state.close = true,
            WindowEvent::Resized(size) => state.resize(size),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let zoom = state.gpu.zoom;
                state.gpu.resize_fonts(zoom, scale_factor as f32);
                state.relayout();
            }
            WindowEvent::RedrawRequested => state.redraw(),
            WindowEvent::ModifiersChanged(mods) => {
                state.mods = mods.state();
                state.update_link();
            }
            WindowEvent::KeyboardInput { event, .. } => state.on_key(event),
            WindowEvent::Ime(ime) => state.on_ime(ime),
            WindowEvent::MouseInput { state: s, button, .. } => state.on_mouse_button(s, button),
            WindowEvent::CursorMoved { position, .. } => {
                state.on_mouse_move(position.x as f32, position.y as f32)
            }
            WindowEvent::CursorLeft { .. } => {
                if state.bar_hover.take().is_some() {
                    state.window.request_redraw();
                }
            }
            WindowEvent::MouseWheel { delta, .. } => state.on_wheel(delta),
            WindowEvent::Focused(focused) => state.on_focus(focused),
            _ => {}
        }
        self.serve(event_loop, index);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        let mut deadline: Option<Instant> = None;
        let mut wake_at = |at: Instant| deadline = Some(deadline.map_or(at, |d| d.min(at)));

        while self.script.first().is_some_and(|(due, _)| *due <= now) {
            let (_, step) = self.script.remove(0);
            if step == "hotkey" {
                self.toggle_hotkey_window(event_loop);
                continue;
            }
            if step == "windows" {
                for state in &self.windows {
                    eprintln!("layout: {:?}", state.arrangement());
                    eprintln!(
                        "window: hotkey {} slide {:.2} shown {} focused {} at {:?} size {:?} grid {:?}",
                        state.hotkey,
                        state.slide,
                        state.shown.is_some(),
                        state.focused,
                        state.window.outer_position().ok().map(|p| (p.x, p.y)),
                        (state.config.width, state.config.height),
                        state.tabs.first().and_then(|t| t.panes.first()).map(|p| (p.term.cols, p.term.rows)),
                    );
                }
                continue;
            }
            // The AI chat: `chat` opens it, `chat:text` sends, and
            // `chat_allow`, `chat_always`, `chat_deny` answer what it asks.
            if step == "chat" {
                self.open_chat(event_loop, 0);
                continue;
            }
            if let Some(text) = step.strip_prefix("chat:") {
                self.chat_send(text.replace("\\n", "\n"));
                continue;
            }
            if let Some(how) = step.strip_prefix("chat_").filter(|h| ["allow", "always", "deny"].contains(h)) {
                let asking = self.chat.as_ref().and_then(|c| {
                    c.window.ui.entries.iter().find_map(|e| match e {
                        chat::Entry::Tool { id, status: chat::Status::Asking(_), .. } => Some(id.clone()),
                        _ => None,
                    })
                });
                if let Some(id) = asking {
                    self.chat_decide(&id, how != "deny", how == "always");
                }
                continue;
            }
            if step == "chat_dump" {
                self.chat_dump();
                continue;
            }
            if let Some(state) = self.windows.first_mut() {
                state.debug_step(&step);
            }
            self.serve(event_loop, 0);
        }
        if let Some((due, _)) = self.script.first() {
            wake_at(*due);
        }

        for state in &mut self.windows {
            if state.cfg().cursor_blink {
                if now >= state.next_blink {
                    state.blink_on = !state.blink_on;
                    state.next_blink = now + BLINK;
                    state.window.request_redraw();
                }
                wake_at(state.next_blink);
            }
            if let Some(until) = state.flash_until {
                if now >= until {
                    state.flash_until = None;
                    state.window.request_redraw();
                } else {
                    wake_at(until);
                }
            }
            // The status bar's clock and meters move on their own.
            if let Some(at) = state.status_tick(now) {
                wake_at(at);
            }
            // Closed panes and tabs whose time to be brought back is up.
            if let Some(at) = state.closed_tick(now) {
                wake_at(at);
            }
            // Screens waiting to be recorded for instant replay.
            if let Some(at) = state.replay_tick(now) {
                wake_at(at);
            }
            // AI suggestions while typing.
            if let Some(at) = state.suggest_tick(now) {
                wake_at(at);
            }
            // The toolbelt's list of jobs.
            if let Some(at) = state.belt_tick(now) {
                wake_at(at);
            }
            // Panes whose place may have changed: automatic profile switching.
            if let Some(at) = state.switch_tick(now) {
                wake_at(at);
            }
            // A sliding hotkey window moves every frame.
            if state.slide_step(now) {
                wake_at(now + Duration::from_millis(8));
            }
            if let Some(at) = state.animate_at {
                if now >= at {
                    state.animate_at = None;
                    state.window.request_redraw();
                    if std::env::var_os("ZERO_DEBUG").is_some() {
                        static FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                        let n = FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        if n % 10 == 0 {
                            eprintln!("zero: {n} animation frames shown");
                        }
                    }
                } else {
                    wake_at(at);
                }
            }
        }
        if let Some(chat) = &mut self.chat {
            if let Some(at) = chat.window.repaint_at {
                if now >= at {
                    chat.window.repaint_at = None;
                    chat.window.window.request_redraw();
                } else {
                    wake_at(at);
                }
            }
        }
        if let Some(settings) = &mut self.settings {
            if let Some(at) = settings.repaint_at {
                if now >= at {
                    settings.repaint_at = None;
                    settings.window.request_redraw();
                } else {
                    wake_at(at);
                }
            }
        }
        if self.session.is_some() {
            if now >= self.next_save {
                self.save_session(false);
                self.next_save = now + session::INTERVAL;
            }
            wake_at(self.next_save);
        }
        self.api_events();
        event_loop.set_control_flow(match deadline {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    // `zero api <method> ...` talks to the Zero already running.
    if args.get(1).map(String::as_str) == Some("api") {
        std::process::exit(api::client(&args[2..]));
    }
    let store = config::load();
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        let out = args.get(i + 1).ok_or_else(|| anyhow!("--snapshot needs an output path"))?;
        let exec = args.iter().position(|a| a == "--exec").and_then(|j| args.get(j + 1)).cloned();
        let tabs = args.iter().any(|a| a == "--tabs");
        // `--status` draws the status bar, as if it were switched on.
        let status = args.iter().any(|a| a == "--status");
        // `--arrangements save|restore` shows that panel.
        let arrangements = args.iter().position(|a| a == "--arrangements").and_then(|j| args.get(j + 1)).cloned();
        // `--passwords list|empty|warn|delete|name|secret` shows the
        // password manager in that state, with made-up accounts.
        let passwords = args.iter().position(|a| a == "--passwords").and_then(|j| args.get(j + 1)).cloned();
        // `--copy-mode <keys>` types those keys in copy mode, and
        // `--double-click <col>,<row>` selects what a double-click would.
        // `--clips history|snippets|naming|delete|empty` shows the paste
        // history and snippets panel, with made-up contents.
        let clips = args.iter().position(|a| a == "--clips").and_then(|j| args.get(j + 1)).cloned();
        // `--maximized` marks the pane as maximized over two others.
        let maximized = args.iter().any(|a| a == "--maximized");
        let toolbelt = args.iter().any(|a| a == "--toolbelt");
        // `--replay` draws the instant replay bar.
        let replay = args.iter().any(|a| a == "--replay");
        // `--timestamps` shows when each line was written.
        let timestamps = args.iter().any(|a| a == "--timestamps");
        // `--broadcast` marks the panes as receiving broadcast input.
        let broadcast = args.iter().any(|a| a == "--broadcast");
        let copy = args.iter().position(|a| a == "--copy-mode").and_then(|j| args.get(j + 1)).cloned();
        let smart = args.iter().position(|a| a == "--double-click").and_then(|j| {
            let (col, row) = args.get(j + 1)?.split_once(',')?;
            Some((col.parse().ok()?, row.parse().ok()?))
        });
        // `--badge <format>` gives the pane that badge.
        let badge = args.iter().position(|a| a == "--badge").and_then(|j| args.get(j + 1)).cloned();
        // `--shell <commands>` types the commands into the profile's own
        // shell, started the way a tab starts it, instead of `--exec`.
        let shell = args.iter().position(|a| a == "--shell").and_then(|j| args.get(j + 1)).cloned();
        let find = args.iter().position(|a| a == "--find").and_then(|j| args.get(j + 1)).cloned();
        let regex = args.iter().any(|a| a == "--regex");
        let hover = args.iter().position(|a| a == "--hover").and_then(|j| {
            let (col, row) = args.get(j + 1)?.split_once(',')?;
            Some((col.parse().ok()?, row.parse().ok()?))
        });
        let profiles = args.iter().any(|a| a == "--profiles");
        let split = args.iter().position(|a| a == "--split").and_then(|j| args.get(j + 1)).cloned();
        let preedit = args.iter().position(|a| a == "--preedit").and_then(|j| args.get(j + 1)).cloned();
        // `--time <ms>` renders animated images as they look that long
        // after they appeared.
        let time = args.iter().position(|a| a == "--time").and_then(|j| args.get(j + 1)).and_then(|t| t.parse().ok());
        // `--resize 60x20,90x28` resizes the terminal afterwards, step by step.
        let resize: Vec<(usize, usize)> = args
            .iter()
            .position(|a| a == "--resize")
            .and_then(|j| args.get(j + 1))
            .map(|steps| {
                steps
                    .split(',')
                    .filter_map(|step| step.split_once('x'))
                    .filter_map(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?)))
                    .collect()
            })
            .unwrap_or_default();
        return snapshot::run(out, exec, shell, resize, tabs, status, badge, arrangements, passwords, clips, copy, broadcast, timestamps, replay, maximized, smart, find, regex, hover, profiles, split, preedit, toolbelt, time.unwrap_or(0), &store);
    }
    if let Some(i) = args.iter().position(|a| a == "--snapshot-chat") {
        let out = args.get(i + 1).ok_or_else(|| anyhow!("--snapshot-chat needs an output path"))?;
        return chat::snapshot(out);
    }
    if let Some(i) = args.iter().position(|a| a == "--snapshot-settings") {
        let out = args.get(i + 1).ok_or_else(|| anyhow!("--snapshot-settings needs an output path"))?;
        return settings::snapshot(out, args.get(i + 2).map(String::as_str), &store);
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("zero — GPU-rendered terminal\n\nUSAGE:\n  zero [--profile <name>]\n  zero --snapshot <out.png> [--exec <command> | --shell <commands> [--resize <cols>x<rows>,...]] [--tabs] [--find <text> [--regex]] [--hover <col>,<row>] [--profiles] [--split <profile>]");
        return Ok(());
    }

    let first_profile = match args.iter().position(|a| a == "--profile") {
        Some(i) => {
            let name = args.get(i + 1).ok_or_else(|| anyhow!("--profile needs a profile name"))?;
            let found = store.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(name));
            Some(found.ok_or_else(|| anyhow!("no profile named {name:?}"))?.id)
        }
        None => None,
    };
    // `--arrangement <name>` opens that saved window arrangement.
    let first_arrangement = args.iter().position(|a| a == "--arrangement").and_then(|i| args.get(i + 1)).cloned();
    platform::disable_press_and_hold();
    let event_loop = EventLoop::<UserEvent>::with_user_event().build()?;
    let commands = commands::Log::load(config::config_path(), store.default_profile().save_command_history);
    let mut app = App { proxy: event_loop.create_proxy(), store, first_profile, previous_app: None, hotkey: String::new(), script: debug_script(), book: arrange::Book::load(config::config_path()), last_arrangement: String::new(), first_arrangement, windows: Vec::new(), settings: None, chat: None, api: None, subscribers: Vec::new(), told: scripting::Told::default(), session: None, next_save: Instant::now(), snippets: clips::Book::load(config::config_path()), history: clips::History::default(), commands };
    event_loop.run_app(&mut app)?;
    Ok(())
}
