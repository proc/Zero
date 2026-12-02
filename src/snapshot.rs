//! Headless rendering: draw a terminal to an offscreen texture and save a PNG.
//! Used to verify the GPU pipeline without a window:
//!
//!   zero --snapshot out.png                 # built-in demo content
//!   zero --snapshot out.png --exec 'ls -la' # run a command on a real PTY

use std::time::Duration;

use anyhow::{anyhow, Result};

use crate::layout::Rect;
use crate::pty::{Pty, PtyMsg};
use crate::render::{Gpu, PaneView};
use crate::term::Terminal;

const DEMO: &str = concat!(
    "\x1b[1mzero\x1b[0m \x1b[2m— GPU terminal snapshot\x1b[0m\r\n\r\n",
    "\x1b[31mred \x1b[32mgreen \x1b[33myellow \x1b[34mblue \x1b[35mmagenta \x1b[36mcyan\x1b[0m\r\n",
    "\x1b[91mred \x1b[92mgreen \x1b[93myellow \x1b[94mblue \x1b[95mmagenta \x1b[96mcyan\x1b[0m\r\n",
    "\x1b[1mbold\x1b[0m \x1b[3mitalic\x1b[0m \x1b[1;3mbold-italic\x1b[0m \x1b[4munderline\x1b[0m ",
    "\x1b[9mstrike\x1b[0m \x1b[7minverse\x1b[0m \x1b[2mdim\x1b[0m\r\n\r\n",
    "┌──────────┬──────────┐\r\n",
    "│ box      │ drawing  │\r\n",
    "└──────────┴──────────┘\r\n",
    "wide: 日本語 한국어  symbols: → ✓ λ ≠\r\n\r\n",
);

pub fn run(
    out: &str,
    exec: Option<String>,
    shell: Option<String>,
    resize: Vec<(usize, usize)>,
    tabs: bool,
    status: bool,
    badge: Option<String>,
    arrangements: Option<String>,
    passwords: Option<String>,
    clips: Option<String>,
    copy: Option<String>,
    broadcast: bool,
    timestamps: bool,
    replay: bool,
    maximized: bool,
    smart: Option<(usize, usize)>,
    find: Option<String>,
    regex: bool,
    hover: Option<(usize, usize)>,
    profiles: bool,
    split: Option<String>,
    preedit: Option<String>,
    toolbelt: bool,
    time_ms: u64,
    store: &crate::config::Store,
) -> Result<()> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .ok_or_else(|| anyhow!("no GPU adapter available"))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))?;
    let config = store.default_profile();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    // A PNG of a translucent window would itself be translucent.
    let config = crate::config::Config { opacity: 1.0, ..config.clone() };
    let mut gpu = Gpu::new(device, queue, format, &config, 2.0)?;

    // Diagnostic: ZERO_SNAPSHOT_GRID=<cols>x<rows> sets the terminal's size.
    let (mut cols, mut rows) = std::env::var("ZERO_SNAPSHOT_GRID")
        .ok()
        .and_then(|v| v.split_once('x').and_then(|(c, r)| Some((c.parse().ok()?, r.parse().ok()?))))
        .unwrap_or((90usize, 28usize));
    let mut term = Terminal::new(cols, rows);
    (term.cell_px, term.px_scale) = ((gpu.cell_w, gpu.cell_h), gpu.scale);
    gpu.clock_offset = Duration::from_millis(time_ms);
    // `--shell` runs the login shell with shell integration, as a tab does,
    // and types the given commands into it.
    // With `--resize`, the shell is left at its prompt and the terminal is
    // then resized through the given sizes, as dragging the window would.
    let typed = shell.map(|commands| if resize.is_empty() { format!("{commands}\nexit\n") } else { format!("{commands}\n") });
    let login = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let (exec, env) = match &typed {
        Some(_) => (Some(format!("exec {login} -l")), crate::shell::env(&login)),
        None => (exec, Vec::new()),
    };
    match exec {
        Some(cmd) => {
            let argv = vec!["/bin/sh".to_string(), "-c".to_string(), cmd];
            let pty = Pty::spawn(cols, rows, std::env::current_dir().ok(), Some(argv), &config.term, &env, || {})?;
            if let Some(typed) = &typed {
                pty.write(typed.as_str());
            }
            // Stop at exit, or once an interactive program has gone quiet.
            let mut wait = Duration::from_secs(15);
            // The profile's triggers run as they would in a window, except
            // that bells and notifications are only reported.
            let triggers = crate::triggers::compile(store).remove(&config.id).unwrap_or_default();
            let mut fired = crate::triggers::Fired::default();
            loop {
                match pty.rx.recv_timeout(wait) {
                    Ok(PtyMsg::Data(d)) => {
                        term.feed(&d);
                        for effect in crate::triggers::run(&mut term, &triggers, &mut fired) {
                            use crate::triggers::Effect;
                            match effect {
                                Effect::Send(text) => pty.write(text),
                                Effect::Run { command, args } => crate::platform::run_command(&command, &args, None),
                                other => println!("trigger: {other:?}"),
                            }
                        }
                        wait = Duration::from_millis(2500);
                        if !term.responses.is_empty() {
                            pty.write(std::mem::take(&mut term.responses));
                        }
                    }
                    Ok(PtyMsg::Exit) | Err(_) => break,
                }
            }
            for (c, r) in &resize {
                term.resize(*c, *r);
                pty.resize(*c, *r);
                (cols, rows) = (term.cols, term.rows);
                while let Ok(PtyMsg::Data(d)) = pty.rx.recv_timeout(Duration::from_millis(1200)) {
                    term.feed(&d);
                    if !term.responses.is_empty() {
                        pty.write(std::mem::take(&mut term.responses));
                    }
                }
            }
        }
        None => {
            term.feed(DEMO.as_bytes());
            // 256-colour cube and a truecolor gradient.
            let mut s = String::new();
            for i in 16..232 {
                s.push_str(&format!("\x1b[48;5;{i}m "));
                if (i - 15) % 72 == 0 {
                    s.push_str("\x1b[0m\r\n");
                }
            }
            for i in 0..80 {
                let (r, b) = (255 - i * 3, i * 3);
                s.push_str(&format!("\x1b[48;2;{r};80;{b}m "));
            }
            s.push_str("\x1b[0m\r\n\r\n$ echo hello");
            term.feed(s.as_bytes());
        }
    }

    // With `--split <profile>`, a second pane using that profile is drawn
    // beside the first, the way a split with another profile looks.
    let other = match &split {
        Some(name) => Some(
            store
                .profiles
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(name))
                .ok_or_else(|| anyhow!("no profile named {name:?}"))?,
        ),
        None => None,
    };
    let pane_w = (cols as f32 * gpu.cell_w + 2.0 * gpu.pad) as u32;
    let gap = gpu.scale.round() as u32;
    if typed.is_some() {
        for mark in &term.marks {
            println!("mark: prompt line {}, output {:?}..{:?}, exit {:?}", mark.prompt, mark.output, mark.end, mark.exit);
        }
        println!("cwd: {:?}", term.cwd);
    }
    // With `--toolbelt`, the toolbelt is drawn to the right, with sample
    // jobs and history and the terminal's own notes.
    let belt_w = if toolbelt { crate::toolbelt::width(f32::MAX, gpu.scale) as u32 } else { 0 };
    let width = if other.is_some() { 2 * pane_w + gap } else { pane_w } + belt_w;
    // With `--tabs`, a sample tab bar is drawn above the terminal.
    let bar_h = if tabs { (crate::tabbar::HEIGHT_PT * gpu.scale).round() } else { 0.0 };
    let status_h = if status { (crate::statusbar::HEIGHT_PT * gpu.scale).round() } else { 0.0 };
    let height = (rows as f32 * gpu.cell_h + 2.0 * gpu.pad + bar_h + status_h) as u32;
    let rect = Rect { x: 0.0, y: bar_h, w: pane_w as f32, h: height as f32 - bar_h - status_h };

    let mut insts = Vec::new();
    // With `--find`, the find bar is shown with that query typed into it.
    let search = find.map(|query| {
        let mut search = crate::findbar::Search::open(regex);
        search.push(&query);
        search.refresh(&mut term);
        search
    });
    // With `--hover col,row`, the link under that cell is shown as hovered.
    let link = hover.and_then(|(col, row)| {
        crate::links::at(&term, term.top_id() + row as i64, col, || std::env::current_dir().ok())
    });
    // The badge: `--badge`, else what the program or the profile set.
    let badge = badge.or_else(|| term.badge.clone()).unwrap_or_else(|| config.badge.clone());
    let badge = crate::badge::expand(&badge, |name| match name {
        "session.name" => Some(term.title.clone()),
        "session.path" => term.cwd.clone(),
        "session.hostname" => term.host.clone().or_else(crate::statusbar::host_name),
        "session.columns" => Some(term.cols.to_string()),
        "session.rows" => Some(term.rows.to_string()),
        "session.profileName" => Some(config.name.clone()),
        _ => term.user_vars.get(name.strip_prefix("user.")?).cloned(),
    });
    // `--copy-mode <keys>` types those keys in copy mode; `--double-click
    // <col>,<row>` selects what a double-click there would.
    let mut selection = smart.map(|(col, row)| term.smart_range(term.top_id() + row as i64, col));
    let copy = copy.map(|typed| {
        let mut mode = crate::copymode::CopyMode::new(&term);
        for c in typed.chars() {
            mode.key(&mut term, crate::copymode::Input::Char(c));
        }
        selection = mode.selection(&term).or(selection);
        mode
    });
    let notes = term.note_spans();
    let note = match (&link, hover) {
        (None, Some((col, row))) => term.note_at((term.top_id() + row as i64, col)).map(|n| n.text.clone()),
        _ => None,
    };
    let view = PaneView {
        coprocess: std::env::var_os("ZERO_SNAPSHOT_COPROCESS").is_some(),
        notes: &notes,
        note: note.as_deref(),
        term: &term,
        rect,
        focused: true,
        blink_on: true,
        selection,
        copy: copy.as_ref().map(|mode| (mode.cursor, mode.label())),
        broadcast,
        timestamps,
        replay: replay.then_some((0.62, "INSTANT REPLAY    18:07:40    2m 13s ago    frame 62 of 100")),
        maximized: maximized.then_some(2),
        matches: search.as_ref().map_or(&[], |s| &s.matches),
        current_match: search.as_ref().and_then(|s| s.current_match()),
        link: link.as_ref(),
        dim: false,
        badge: Some(badge.as_str()),
    };
    gpu.pane(&mut insts, &view);
    // ZERO_SNAPSHOT_GHOST=text shows that AI suggestion after the cursor.
    if let Ok(ghost) = std::env::var("ZERO_SNAPSHOT_GHOST") {
        gpu.ghost(&mut insts, rect, &term, &ghost);
    }
    if let Some(search) = &search {
        if let Some(geo) = crate::findbar::Geometry::new(rect, gpu.scale) {
            crate::findbar::draw(&mut gpu, &mut insts, &geo, search, true, None, preedit.as_deref().unwrap_or(""));
        }
    }
    // With `--preedit`, that text is shown as if being composed with an
    // input method: in the find field if it is open, else at the cursor.
    if let (Some(text), None) = (&preedit, &search) {
        gpu.preedit(&mut insts, rect, &term, text, None);
    }
    if let Some(other) = other {
        let right = Rect { x: (pane_w + gap) as f32, ..rect };
        gpu.rect(&mut insts, Rect { x: pane_w as f32, w: gap as f32, ..rect }, crate::theme::rgba(config.theme.divider(), 1.0));
        gpu.use_config(&crate::config::Config { opacity: 1.0, ..other.clone() });
        let (cols, rows) = gpu.grid_size(right);
        let mut term = Terminal::new(cols, rows);
        // Diagnostic: ZERO_SNAPSHOT_SPLIT_EXEC=<command> runs it in this pane.
        match std::env::var("ZERO_SNAPSHOT_SPLIT_EXEC") {
            Ok(cmd) => {
                let argv = vec!["/bin/sh".to_string(), "-c".to_string(), cmd];
                let pty = Pty::spawn(cols, rows, std::env::current_dir().ok(), Some(argv), &other.term, &[], || {})?;
                while let Ok(PtyMsg::Data(d)) = pty.rx.recv_timeout(Duration::from_secs(10)) {
                    term.feed(&d);
                    if !term.responses.is_empty() {
                        pty.write(std::mem::take(&mut term.responses));
                    }
                }
            }
            Err(_) => {
                term.feed(DEMO.as_bytes());
                term.feed(format!("$ # profile: {}", other.name).as_bytes());
            }
        }
        let view = PaneView {
            term: &term,
            rect: right,
            focused: false,
            blink_on: true,
            selection: None,
            matches: &[],
            current_match: None,
            link: None,
            dim: false,
            badge: Some(other.badge.as_str()).filter(|b| !b.contains('\\')),
            copy: None,
            broadcast,
            timestamps,
            replay: replay.then_some((0.62, "INSTANT REPLAY    18:07:40    2m 13s ago    frame 62 of 100")),
            maximized: None,
            notes: &[],
            note: None,
            coprocess: false,
        };
        gpu.pane(&mut insts, &view);
        gpu.use_config(&config);
    }
    if tabs {
        use crate::tabbar::{self, Hit, TabInfo};
        let bar = Rect { x: 0.0, y: 0.0, w: width as f32, h: bar_h };
        let tab = |title, activity, bell| TabInfo { title, activity, bell };
        // Diagnostic: ZERO_SNAPSHOT_TABS="one|*two|three" names the tabs; a
        // `*` marks the one in front.
        let named = std::env::var("ZERO_SNAPSHOT_TABS").ok();
        let names: Vec<(String, bool)> = named
            .as_deref()
            .map(|v| v.split('|').map(|t| (t.trim_start_matches('*').to_string(), t.starts_with('*'))).collect())
            .unwrap_or_default();
        let mut infos = vec![
            tab("zsh", false, false),
            tab("~/src/esper — nvim src/main.rs", false, false),
            tab("cargo build --release", true, false),
            tab("ssh prod-db-1 🔋 a very long title that has to be truncated somewhere", false, true),
        ];
        let mut active = 1;
        if !names.is_empty() {
            infos = names.iter().map(|(t, _)| tab(t.as_str(), false, false)).collect();
            active = names.iter().position(|(_, front)| *front).unwrap_or(0);
        }
        // Title-bar mode leaves room for the window buttons.
        let inset = if config.tabs_in_titlebar { tabbar::TITLEBAR_INSET_PT * gpu.scale } else { 0.0 };
        let geo = tabbar::Geometry::new(bar, infos.len(), gpu.scale, inset);
        let hover = if names.is_empty() { Some(Hit::Close(0)) } else { None };
        tabbar::draw(&mut gpu, &mut insts, &geo, &infos, active, hover, false);
    }

    // With `--status`, the status bar is drawn below the terminal, saying
    // what it would say about this process's directory.
    if status {
        use crate::statusbar::{self, Context, System};
        let components = statusbar::parse(&config.status_bar_components);
        let cwd = term.cwd.clone().map(std::path::PathBuf::from).or_else(|| std::env::current_dir().ok());
        // Two samples, as if a refresh apart, so the CPU meter has a reading.
        let mut system = System::default();
        let now = std::time::Instant::now();
        system.refresh(&components, cwd.as_deref(), now);
        std::thread::sleep(Duration::from_millis(200));
        system.refresh(&components, cwd.as_deref(), now + statusbar::REFRESH);
        let context = Context { cwd: cwd.as_deref(), job: Some("zsh".into()), host: term.host.as_deref(), size: (cols, rows) };
        let items = statusbar::items(&components, &context, &system);
        println!("status: {items:?}");
        let bar = Rect { x: 0.0, y: height as f32 - status_h, w: width as f32, h: status_h };
        statusbar::draw(&mut gpu, &mut insts, bar, &items, false);
    }
    if toolbelt {
        let spans = term.note_spans();
        let belt = crate::toolbelt::Belt {
            jobs: vec![(48213, "cargo".into()), (48220, "rustc".into())],
            notes: term.notes.iter().zip(&spans).rev().map(|(n, (a, b))| (n.line, n.text.clone(), term.selection_text(*a, *b))).collect(),
            dirs: vec![format!("{}/src/zero", std::env::var("HOME").unwrap_or_default()), "/usr/local/etc".into()],
            commands: vec!["cargo test --offline".into(), "git status".into(), "ssh prod-db1".into()],
            hover: Some(1),
        };
        let rect = Rect { x: (width - belt_w) as f32, y: bar_h, w: belt_w as f32, h: height as f32 - bar_h - status_h };
        let rows = belt.rows(rect, gpu.scale);
        crate::toolbelt::draw(&mut gpu, &mut insts, rect, &rows, belt.hover);
    }

    // With `--profiles`, the profile picker is shown over the terminal.
    if profiles {
        use crate::picker::{self, Picker, Row};
        let rows: Vec<Row> = store
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| Row { name: &p.name, default: i == store.default, current: i == store.default })
            .collect();
        let geo = picker::Geometry::new(width as f32, height as f32, rows.len(), gpu.scale);
        let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
        gpu.rect(&mut insts, full, crate::theme::rgba(config.theme.bg, 0.35));
        picker::draw(&mut gpu, &mut insts, &geo, &rows, &Picker { selected: rows.len().min(2) - 1, hover: None });
    }

    // With `--arrangements save|restore`, that panel is shown, listing the
    // saved window arrangements.
    if let Some(mode) = arrangements {
        use crate::arrange::{self, Book, Mode, Panel};
        let book = Book::load(crate::config::config_path());
        let mode = if mode == "save" { Mode::Save } else { Mode::Restore };
        let panel = Panel::new(mode, &book, book.list.first().map_or("", |a| a.name.as_str()));
        let geo = arrange::Geometry::new(width as f32, height as f32, &panel, gpu.scale);
        let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
        gpu.rect(&mut insts, full, crate::theme::rgba(config.theme.bg, 0.35));
        arrange::draw(&mut gpu, &mut insts, &geo, &panel, true);
    }

    // With `--clips history|snippets|naming|delete|empty`, the paste
    // history and snippets panel is shown, with made-up contents.
    if let Some(state) = clips {
        use crate::clips::{self, Book, History, Mode, Panel, Snippet};
        let mut history = History::default();
        let mut book = Book::default();
        if state != "empty" {
            for text in ["ls -la\n", "SELECT id, name\nFROM users\nWHERE active;", "https://example.com/docs/setup", "cargo test --offline"] {
                history.remember(text);
            }
            for (title, text) in [("Restart the app", "ssh prod\nsudo systemctl restart app\n"), ("Tail the log", "tail -f /var/log/app.log\n"), ("Git: last ten", "git log --oneline -10")] {
                book.list.push(Snippet { title: title.into(), text: text.into() });
            }
        }
        let mode = match state.as_str() {
            "history" | "naming" => Mode::History,
            "commands" => Mode::Commands,
            "complete" => Mode::Complete,
            "ai" | "ai-asking" => Mode::Ai,
            _ => Mode::Snippets,
        };
        let mut panel = Panel::new(mode, &history, &book, None);
        if state != "empty" {
            let now = crate::clock::now();
            let made = |command: &str, exit, took_ms, ago: u64, dir: &str| crate::commands::Entry { command: command.into(), exit, took_ms, at: now - ago, dir: dir.into() };
            let entries = [
                made("cargo test --offline", Some(0), 41_300, 120, "/Users/me/src/zero"),
                made("git push origin main", Some(128), 900, 900, "/Users/me/src/zero"),
                made("ssh prod 'sudo systemctl restart app'", Some(0), 6_200, 7_200, "/Users/me"),
                made("for f in *.log\ndo gzip $f\ndone", None, 75_000, 200_000, "/var/log"),
            ];
            panel.commands = entries.iter().map(|e| (e.command.clone(), crate::commands::note(e, now, "/Users/me"))).collect();
        }
        if state == "complete" {
            panel.completions = [("git commit -m wip", "history", "mmit -m wip"), ("git config --list", "history", "nfig --list"), ("commands.rs", "on screen", "mmands.rs"), ("complete.rs", "on screen", "mplete.rs"), ("config", "on screen", "nfig")]
                .map(|(text, note, insert)| (text.to_string(), note.to_string(), insert.to_string()))
                .to_vec();
        }
        match state.as_str() {
            "naming" => {
                panel.step(2);
                panel.save();
                panel.push("Active users");
            }
            "delete" => {
                panel.step(1);
                panel.delete();
            }
            "ai" => {
                panel.push("undo my last commit but keep the changes");
                panel.asked = panel.title.clone();
                panel.answer = Some(match std::env::var("ZERO_SNAPSHOT_AI_LONG") {
                    Ok(_) => (
                        "./tools/pgo.sh --install".into(),
                        "It runs the project's PGO build (instrumented build, training run, optimized build) and installs the resulting binary into ~/.local/bin, replacing the one there. Run it from the repository's root; it takes a few minutes the first time, since the training run exercises the parser on the sample corpus.".into(),
                    ),
                    Err(_) => ("git reset --soft HEAD~1".into(), "Moves the branch back one commit and keeps its changes staged.".into()),
                });
            }
            "ai-asking" => {
                panel.push("undo my last commit but keep the changes");
                panel.busy = true;
                panel.naming = Some("Asking Claude\u{2026}".into());
            }
            _ => {}
        }
        let geo = clips::Geometry::new(width as f32, height as f32, &panel, gpu.scale, &mut |t| gpu.ui_text_width(t));
        let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
        gpu.rect(&mut insts, full, crate::theme::rgba(config.theme.bg, 0.35));
        clips::draw(&mut gpu, &mut insts, &geo, &panel, true);
    }

    // With `--passwords <state>`, the password manager is shown with
    // made-up accounts (never the Keychain's).
    if let Some(state) = passwords {
        use crate::passwords::{self, Panel};
        let names = ["db prod", "db staging", "router admin", "me@build-server"];
        let accounts = if state == "empty" { Vec::new() } else { names.map(String::from).to_vec() };
        let mut panel = Panel::new(accounts);
        match state.as_str() {
            "warn" => {
                panel.step(1);
                panel.accept(true, true);
            }
            "delete" => {
                panel.push("db");
                panel.delete();
            }
            "name" => {
                panel.add();
                panel.push("jump host");
            }
            "secret" => {
                panel.add();
                panel.push("jump host");
                panel.accept(false, true);
                panel.push("not a real one");
            }
            _ => {}
        }
        let geo = passwords::Geometry::new(width as f32, height as f32, &panel, gpu.scale);
        let full = Rect { x: 0.0, y: 0.0, w: width as f32, h: height as f32 };
        gpu.rect(&mut insts, full, crate::theme::rgba(config.theme.bg, 0.35));
        passwords::draw(&mut gpu, &mut insts, &geo, &panel, true);
    }

    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("snapshot"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let target = texture.create_view(&Default::default());
    gpu.draw(&target, width, height, &insts);

    save_texture(&gpu.device, &gpu.queue, &texture, width, height, out)?;

    let info = adapter.get_info();
    println!(
        "wrote {out} ({width}x{height}, {} quads) via {} [{:?}]",
        insts.len(),
        info.name,
        info.backend
    );
    Ok(())
}

/// Read an RGBA8 texture back from the GPU and write it as a PNG.
pub fn save_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    out: &str,
) -> Result<()> {
    // Rows in the readback buffer must be padded to 256 bytes.
    let stride = (width * 4).div_ceil(256) * 256;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (stride * height) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    queue.submit(Some(encoder.finish()));

    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device.poll(wgpu::Maintain::Wait);
    rx.recv()??;
    let data = slice.get_mapped_range();
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for row in 0..height {
        let start = (row * stride) as usize;
        pixels.extend_from_slice(&data[start..start + (width * 4) as usize]);
    }

    let file = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(&pixels)?;

    Ok(())
}
