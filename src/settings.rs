//! The settings window (Cmd+,): an egui UI on its own wgpu surface. It edits
//! a working copy of the [`Config`]; the app applies and saves every change.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, ModifiersState};
use winit::window::Window;

use crate::config::{
    Config, CursorShape, OptionMeta, Store, Trigger, TriggerAction, WorkingDir, MAX_TRIGGERS, TRIGGER_ACTIONS,
};
use crate::font;
use crate::keys;
use crate::theme::{self, Rgb};

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Profiles,
    General,
    Appearance,
    Text,
    Colors,
    Terminal,
    Triggers,
    Snippets,
    Ai,
    Keys,
}

const TABS: &[(Tab, &str)] = &[
    (Tab::Profiles, "Profiles"),
    (Tab::General, "General"),
    (Tab::Appearance, "Appearance"),
    (Tab::Text, "Text"),
    (Tab::Colors, "Colors"),
    (Tab::Terminal, "Terminal"),
    (Tab::Triggers, "Triggers"),
    (Tab::Snippets, "Snippets"),
    (Tab::Ai, "AI"),
    (Tab::Keys, "Keys"),
];

/// What an [`EguiWindow`] shows.
pub trait Form {
    fn show(&mut self, ctx: &egui::Context);
}

impl Form for SettingsUi {
    fn show(&mut self, ctx: &egui::Context) {
        SettingsUi::show(self, ctx);
    }
}

pub type SettingsWindow = EguiWindow<SettingsUi>;

/// A window of egui UI on its own wgpu surface: the settings, an AI chat.
pub struct EguiWindow<U> {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    ctx: egui::Context,
    input: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    mods: ModifiersState,
    /// When egui next wants a frame (animations, tooltips).
    pub repaint_at: Option<Instant>,
    pub ui: U,
}

/// The settings form itself, independent of any window.
pub struct SettingsUi {
    /// Every profile, and which one is being edited.
    store: Store,
    selected: usize,
    /// The working copy of the selected profile, which the UI edits. Its
    /// shared settings are the ones in effect for every profile.
    config: Config,
    tab: Tab,
    families: Vec<String>,
    all_fonts: bool,
    font_filter: String,
    status: String,
    /// Names of the saved window arrangements, to choose one for launch.
    pub arrangements: Vec<String>,
    /// The saved snippets, as edited here, and the one being edited.
    pub snippets: Vec<crate::clips::Snippet>,
    snippet: usize,
    /// Ask AI: an API key being typed (saved to the Keychain, never to the
    /// config), what became of the last save, and whether the provider
    /// shown has a key in the Keychain.
    ai_key: String,
    ai_note: String,
    ai_has_key: Option<(crate::ai::Provider, bool)>,
    /// The name to save the current model under.
    ai_saved_name: String,
    /// The models the provider offers, fetched when the AI tab shows.
    ai_models: ModelList,
    /// Test: the one running or last run.
    ai_test: ConnectionTest,
}

/// A test request to the provider, run in the background.
#[derive(Default)]
struct ConnectionTest {
    /// What it was run with, so a result is not shown for other settings.
    source: Option<crate::ai::Settings>,
    started: Option<Instant>,
    pending: Option<std::sync::mpsc::Receiver<(Result<String, String>, Duration)>>,
    result: Option<(Result<String, String>, Duration)>,
}

impl ConnectionTest {
    fn start(&mut self, ctx: &egui::Context, settings: crate::ai::Settings) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.source = Some(settings.clone());
        self.started = Some(Instant::now());
        self.pending = Some(rx);
        self.result = None;
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let started = Instant::now();
            let key = crate::ai::keys::get(settings.provider);
            let result = crate::ai::test_request(&settings, key.as_deref()).and_then(|request| {
                // Say where it went: a wrong address is the usual cause.
                crate::ai::send_text(&request).map_err(|e| format!("{e} (sent to {})", request.url))
            });
            let _ = tx.send((result, started.elapsed()));
            ctx.request_repaint();
        });
    }

    fn tick(&mut self, settings: &crate::ai::Settings) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.result = Some(result);
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.result = Some((Err("The test stopped.".into()), Duration::ZERO));
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        // Settings that matter to it changed: what it said no longer holds.
        let same = |a: &crate::ai::Settings, b: &crate::ai::Settings| {
            (a.provider, &a.model, a.endpoint.trim(), a.format, a.timeout) == (b.provider, &b.model, b.endpoint.trim(), b.format, b.timeout)
        };
        if self.pending.is_none() && self.source.as_ref().is_some_and(|s| !same(s, settings)) {
            *self = ConnectionTest::default();
        }
    }

    fn status(&self, provider: crate::ai::Provider, model: &str) -> Option<(String, bool)> {
        if let Some(started) = self.started.filter(|_| self.pending.is_some()) {
            return Some((format!("Asking {}\u{2026} {:.0}s", provider.short(), started.elapsed().as_secs_f32().floor()), true));
        }
        let (result, took) = self.result.as_ref()?;
        Some(match result {
            Ok(answer) => {
                let words = answer.split_whitespace().collect::<Vec<_>>().join(" ");
                let mut answer: String = words.chars().filter(|c| !c.is_control()).take(60).collect();
                if answer.len() < words.len() {
                    answer.push('\u{2026}');
                }
                (format!("Connected: {model} answered \u{201c}{answer}\u{201d} in {:.1}s.", took.as_secs_f32()), true)
            }
            // (The settings font has no arrow.)
            Err(e) => (format!("Failed: {}", e.replace('\u{2192}', ">")), false),
        })
    }
}

type ModelSource = (crate::ai::Provider, String, crate::ai::Format, u32);

/// The models the provider says it has, fetched in the background.
#[derive(Default)]
struct ModelList {
    /// What the list was fetched for: provider, endpoint, format, and how
    /// many times a key was saved or removed.
    source: Option<ModelSource>,
    /// What the settings changed to, and when: typing an endpoint waits
    /// for a pause before asking.
    wanted: Option<(ModelSource, Instant)>,
    pending: Option<std::sync::mpsc::Receiver<Result<Vec<crate::ai::Model>, String>>>,
    result: Option<Result<Vec<crate::ai::Model>, String>>,
    key_changes: u32,
}

impl ModelList {
    const PAUSE: Duration = Duration::from_millis(700);

    /// Take a finished fetch, and start one when the settings call for it.
    fn tick(&mut self, ctx: &egui::Context, settings: crate::ai::Settings) {
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(result) => {
                    self.result = Some(result);
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.result = Some(Err("Listing the models stopped.".into()));
                    self.pending = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if settings.provider == crate::ai::Provider::Off {
            return;
        }
        let source = (settings.provider, settings.endpoint.trim().to_string(), settings.format, self.key_changes);
        if self.source.as_ref() == Some(&source) {
            return;
        }
        // The first time, or after Refresh, at once; after a change, once
        // it has stopped changing.
        let due = match &self.wanted {
            _ if self.source.is_none() => true,
            Some((wanted, since)) if *wanted == source => since.elapsed() >= Self::PAUSE,
            _ => {
                self.wanted = Some((source.clone(), Instant::now()));
                false
            }
        };
        if !due {
            ctx.request_repaint_after(Self::PAUSE);
            return;
        }
        self.source = Some(source);
        self.wanted = None;
        self.result = None;
        let (tx, rx) = std::sync::mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let key = crate::ai::keys::get(settings.provider);
            let _ = tx.send(crate::ai::fetch_models(&settings, key.as_deref()));
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self) {
        self.source = None;
        self.wanted = None;
    }

    fn models(&self) -> &[crate::ai::Model] {
        match &self.result {
            Some(Ok(models)) => models,
            _ => &[],
        }
    }
}

fn style(ctx: &egui::Context) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.slider_width = 220.0;
    });
}

impl<U: Form> EguiWindow<U> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_loop: &ActiveEventLoop,
        instance: &wgpu::Instance,
        adapter: &wgpu::Adapter,
        device: wgpu::Device,
        queue: wgpu::Queue,
        title: &str,
        size: (f64, f64),
        ui: U,
    ) -> Result<EguiWindow<U>> {
        let attrs = Window::default_attributes()
            .with_title(title)
            .with_inner_size(LogicalSize::new(size.0, size.1))
            .with_min_inner_size(LogicalSize::new(size.0 * 0.7, size.1 * 0.6));
        let window = Arc::new(event_loop.create_window(attrs)?);
        let surface = instance.create_surface(window.clone())?;
        let caps = surface.get_capabilities(adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .or(caps.formats.first().copied())
            .ok_or_else(|| anyhow!("surface reports no supported formats"))?;
        let size = window.inner_size();
        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: wgpu::CompositeAlphaMode::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let ctx = egui::Context::default();
        style(&ctx);
        let scale = window.scale_factor() as f32;
        let input =
            egui_winit::State::new(ctx.clone(), egui::ViewportId::ROOT, &window, Some(scale), None, None);
        let renderer = egui_wgpu::Renderer::new(&device, format, None, 1, false);

        Ok(EguiWindow {
            window,
            surface,
            surface_config,
            device,
            queue,
            ctx,
            input,
            renderer,
            mods: ModifiersState::empty(),
            repaint_at: None,
            ui,
        })
    }

    /// Handle a window event. Returns true when the window should close.
    pub fn on_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => return true,
            WindowEvent::ModifiersChanged(mods) => self.mods = mods.state(),
            WindowEvent::KeyboardInput { event: key, .. } => {
                let is_w = matches!(&key.logical_key, Key::Character(c) if c.eq_ignore_ascii_case("w"));
                if key.state == ElementState::Pressed && self.mods.super_key() && is_w {
                    return true;
                }
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.surface_config.width = size.width;
                    self.surface_config.height = size.height;
                    self.surface.configure(&self.device, &self.surface_config);
                }
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                return false;
            }
            _ => {}
        }
        if self.input.on_window_event(&self.window, event).repaint {
            self.window.request_redraw();
        }
        false
    }

    fn redraw(&mut self) {
        let raw = self.input.take_egui_input(&self.window);
        let ctx = self.ctx.clone();
        let output = ctx.run(raw, |ctx| self.ui.show(ctx));
        self.input.handle_platform_output(&self.window, output.platform_output);

        match output.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.repaint_delay) {
            Some(delay) if delay.is_zero() => self.window.request_redraw(),
            Some(delay) if delay < Duration::from_secs(3600) => {
                self.repaint_at = Some(Instant::now() + delay)
            }
            _ => {}
        }

        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                self.surface.configure(&self.device, &self.surface_config);
                self.window.request_redraw();
                return;
            }
            Err(_) => return,
        };
        let view = frame.texture.create_view(&Default::default());
        let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point: output.pixels_per_point,
        };
        for (id, delta) in &output.textures_delta.set {
            self.renderer.update_texture(&self.device, &self.queue, *id, delta);
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let extra =
            self.renderer.update_buffers(&self.device, &self.queue, &mut encoder, &primitives, &screen);
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("settings"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                })
                .forget_lifetime();
            self.renderer.render(&mut pass, &primitives, &screen);
        }
        self.queue.submit(extra.into_iter().chain(Some(encoder.finish())));
        self.window.pre_present_notify();
        frame.present();
        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
    }

}

impl SettingsUi {
    pub fn new(store: &Store) -> SettingsUi {
        SettingsUi {
            store: store.clone(),
            selected: store.default,
            config: store.default_profile().clone(),
            tab: Tab::Profiles,
            families: font::list_families(true),
            all_fonts: false,
            font_filter: String::new(),
            status: String::new(),
            arrangements: Vec::new(),
            snippets: Vec::new(),
            snippet: 0,
            ai_key: String::new(),
            ai_note: String::new(),
            ai_has_key: None,
            ai_saved_name: String::new(),
            ai_models: ModelList::default(),
            ai_test: ConnectionTest::default(),
        }
    }

    /// The settings as edited so far, ready to apply and save.
    pub fn result(&self) -> Store {
        let mut store = self.store.clone();
        store.profiles[self.selected] = self.config.clone();
        store.sanitize(self.selected);
        store
    }

    /// The status bar was switched from a window's shortcut.
    pub fn set_status_bar(&mut self, on: bool) {
        self.config.status_bar = on;
        for profile in &mut self.store.profiles {
            profile.status_bar = on;
        }
    }

    /// Edit another profile.
    fn select(&mut self, index: usize) {
        if index == self.selected || index >= self.store.profiles.len() {
            return;
        }
        self.store.profiles[self.selected] = self.config.clone();
        let shared = std::mem::replace(&mut self.config, self.store.profiles[index].clone());
        self.config.copy_shared(&shared);
        self.selected = index;
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                for (tab, label) in TABS {
                    ui.selectable_value(&mut self.tab, *tab, egui::RichText::new(*label).size(14.0));
                }
                // Which profile the other tabs are editing.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let mut pick = self.selected;
                    egui::ComboBox::from_id_salt("editing_profile")
                        .selected_text(format!("Profile: {}", self.config.name))
                        .show_ui(ui, |ui| {
                            for i in 0..self.store.profiles.len() {
                                let name = if i == self.selected { &self.config.name } else { &self.store.profiles[i].name };
                                ui.selectable_value(&mut pick, i, name.clone());
                            }
                        })
                        .response
                        .on_hover_text("The profile the other tabs are editing");
                    self.select(pick);
                });
            });
            ui.add_space(4.0);
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.weak("Changes apply immediately and are saved to ~/.config/zero/config.json");
                if !self.status.is_empty() {
                    ui.separator();
                    ui.label(&self.status);
                }
            });
            ui.add_space(4.0);
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
            // Diagnostic: ZERO_SNAPSHOT_SCROLL=<points> renders further down.
            if let Some(offset) = std::env::var("ZERO_SNAPSHOT_SCROLL").ok().and_then(|v| v.parse::<f32>().ok()) {
                area = area.vertical_scroll_offset(offset);
            }
            area.show(ui, |ui| {
                ui.add_space(8.0);
                match self.tab {
                    Tab::Profiles => self.profiles(ui),
                    Tab::General => self.general(ui),
                    Tab::Appearance => self.appearance(ui),
                    Tab::Text => self.text(ui),
                    Tab::Colors => self.colors(ui),
                    Tab::Terminal => self.terminal(ui),
                    Tab::Triggers => self.triggers(ui),
                    Tab::Snippets => self.snippets(ui),
                    Tab::Ai => self.ai_tab(ui),
                    Tab::Keys => self.keys(ui),
                }
                ui.add_space(12.0);
            });
        });
    }

    fn profiles(&mut self, ui: &mut egui::Ui) {
        section(ui, "Profiles");
        ui.label(
            "A profile is a complete set of settings: font, colours, window, command and \
             terminal behaviour. Each pane uses one. Press Cmd+O in a terminal window to open \
             a tab, window or split with a profile, or to switch the focused pane to it.",
        );
        ui.add_space(4.0);

        let mut pick = self.selected;
        for i in 0..self.store.profiles.len() {
            let name = if i == self.selected { &self.config.name } else { &self.store.profiles[i].name };
            let label = if i == self.store.default { format!("{name}   (default)") } else { name.clone() };
            ui.selectable_value(&mut pick, i, label);
        }
        self.select(pick);

        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui.button("New profile").on_hover_text("Starts as a copy of the selected profile.").clicked() {
                self.store.profiles[self.selected] = self.config.clone();
                let mut copy = self.config.clone();
                copy.id = self.store.fresh_id();
                copy.name = self.store.fresh_name(&format!("{} copy", self.config.name.trim()));
                self.status = format!("Created {}.", copy.name);
                self.store.profiles.push(copy);
                self.select(self.store.profiles.len() - 1);
            }
            let only = self.store.profiles.len() == 1;
            if ui.add_enabled(!only, egui::Button::new("Delete")).clicked() {
                // Tabs using it fall back to the default profile.
                let shared = self.config.clone();
                self.store.profiles.remove(self.selected);
                if self.store.default > self.selected || self.store.default >= self.store.profiles.len() {
                    self.store.default = self.store.default.saturating_sub(1);
                }
                self.selected = self.selected.min(self.store.profiles.len() - 1);
                self.status = format!("Deleted {}.", shared.name);
                self.config = self.store.profiles[self.selected].clone();
                self.config.copy_shared(&shared);
            }
            let is_default = self.store.default == self.selected;
            if ui.add_enabled(!is_default, egui::Button::new("Make default")).clicked() {
                self.store.default = self.selected;
            }
            if ui.button("Import from iTerm2").on_hover_text("Adds iTerm2's profiles that are not here yet.").clicked() {
                self.store.profiles[self.selected] = self.config.clone();
                let added = self.store.import_iterm2();
                self.status = match added {
                    0 => "No new iTerm2 profiles found.".into(),
                    n => format!("Imported {n} profile(s) from iTerm2."),
                };
            }
        });

        section(ui, "Selected profile");
        grid(ui, "profile", |ui| {
            ui.label("Name");
            ui.add(egui::TextEdit::singleline(&mut self.config.name).desired_width(260.0));
            ui.end_row();
        });
        ui.add_space(4.0);
        ui.weak(
            "The General, Text, Colors and Terminal tabs, and the window settings in \
             Appearance, edit the selected profile. The tab bar, title-bar theme, pane \
             dimming and keys are shared by all profiles.",
        );
    }

    fn general(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.config;
        section(ui, "Session");
        grid(ui, "general", |ui| {
            ui.label("Command");
            ui.add(
                egui::TextEdit::singleline(&mut c.command)
                    .hint_text("Login shell")
                    .desired_width(360.0),
            )
            .on_hover_text("Leave empty to run your login shell. Applies to new tabs and panes.");
            ui.end_row();

            ui.label("Working directory");
            ui.vertical(|ui| {
                ui.radio_value(&mut c.working_dir, WorkingDir::Home, "Home directory");
                ui.radio_value(&mut c.working_dir, WorkingDir::Reuse, "Reuse previous pane's directory");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut c.working_dir, WorkingDir::Custom, "Directory:");
                    ui.add_enabled(
                        c.working_dir == WorkingDir::Custom,
                        egui::TextEdit::singleline(&mut c.custom_dir)
                            .hint_text("~/src")
                            .desired_width(250.0),
                    );
                });
            });
            ui.end_row();
        });

        section(ui, "Startup");
        grid(ui, "startup", |ui| {
            ui.label("When Zero starts");
            ui.vertical(|ui| {
                let shown = if c.startup_arrangement.is_empty() { "Open a new window" } else { c.startup_arrangement.as_str() };
                egui::ComboBox::from_id_salt("startup_arrangement").selected_text(shown.to_string()).show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.startup_arrangement, String::new(), "Open a new window");
                    for name in &self.arrangements {
                        ui.selectable_value(&mut c.startup_arrangement, name.clone(), format!("Open arrangement “{name}”"));
                    }
                });
                ui.weak("Arrangements are saved with Cmd+Shift+S and opened with Cmd+Shift+R.");
            });
            ui.end_row();
            ui.label("Last session");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.restore_session, "Reopen windows, tabs and scrollback after quitting");
                ui.weak("Also after a crash or restart. Programs are started afresh, under what they showed.");
                ui.weak("What sessions show is kept in ~/.config/zero/session while Zero runs.");
            });
            ui.end_row();
        });

        section(ui, "Closing");
        grid(ui, "closing", |ui| {
            ui.label("Undo close");
            ui.vertical(|ui| {
                ui.add(egui::Slider::new(&mut c.undo_close_seconds, 0..=60).suffix(" s"));
                ui.weak("Cmd+Z brings back a pane or tab closed within this time, still running. 0 closes at once.");
            });
            ui.end_row();
        });

        section(ui, "Instant replay");
        grid(ui, "replay", |ui| {
            ui.label("Memory per session");
            ui.vertical(|ui| {
                ui.add(egui::Slider::new(&mut c.instant_replay_mb, 0..=64).suffix(" MB"));
                ui.weak("Cmd+Opt+B steps back through what a session's screen showed. 0 records nothing.");
            });
            ui.end_row();
        });

        section(ui, "Command history");
        grid(ui, "commands", |ui| {
            ui.label("Commands you run");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.save_command_history, "Remember them after Zero quits");
                ui.weak("Cmd+Shift+; lists them, with how each ended. It needs shell integration.");
                ui.weak("Kept in ~/.config/zero/command_history. A command typed after a space is left out.");
            });
            ui.end_row();
        });

        section(ui, "Password manager");
        grid(ui, "passwords", |ui| {
            ui.label("Opening it");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.password_manager_auth, "Requires Touch ID or your login password");
                ui.weak("Cmd+Opt+F opens it. Passwords are kept in the macOS Keychain.");
            });
            ui.end_row();
        });

        section(ui, "Scripting");
        grid(ui, "scripting", |ui| {
            ui.label("Scripting API");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.scripting_api, "Let other programs control Zero");
                ui.weak("Programs you run can then type into sessions and read their screens.");
                ui.weak("Try `zero api list`. The socket is ~/.config/zero/api.sock.");
            });
            ui.end_row();
        });

        section(ui, "Selection and keyboard");
        grid(ui, "general2", |ui| {
            ui.label("Selection");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.copy_on_select, "Copy to clipboard on selection");
                ui.checkbox(&mut c.smart_selection, "Double-click selects URLs, quoted strings and brackets whole");
                ui.weak("Cmd+Shift+C selects with the keyboard (copy mode).");
            });
            ui.end_row();

            ui.label("Option key acts as Meta");
            egui::ComboBox::from_id_salt("option_meta")
                .selected_text(match c.option_meta {
                    OptionMeta::Neither => "Neither (types symbols)",
                    OptionMeta::Left => "Left Option only",
                    OptionMeta::Right => "Right Option only",
                    OptionMeta::Both => "Both Option keys",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut c.option_meta, OptionMeta::Neither, "Neither (types symbols)");
                    ui.selectable_value(&mut c.option_meta, OptionMeta::Left, "Left Option only");
                    ui.selectable_value(&mut c.option_meta, OptionMeta::Right, "Right Option only");
                    ui.selectable_value(&mut c.option_meta, OptionMeta::Both, "Both Option keys");
                });
            ui.end_row();
        });

        section(ui, "Profile");
        ui.horizontal(|ui| {
            if ui.button("Import iTerm2 default profile").clicked() {
                self.status = if self.config.import_iterm2() {
                    "Imported font, colours and behaviour from iTerm2.".into()
                } else {
                    "No iTerm2 profile found.".into()
                };
            }
            if ui.button("Reset this profile to defaults").clicked() {
                let (name, id) = (self.config.name.clone(), self.config.id);
                self.config = Config { name, id, import_iterm2: false, ..Config::default() };
                self.status = "This profile and the shared settings were reset.".into();
            }
        });
    }

    fn appearance(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.config;
        section(ui, "Window");
        grid(ui, "appearance", |ui| {
            ui.label("Transparency");
            let mut transparency = 1.0 - c.opacity;
            ui.add(egui::Slider::new(&mut transparency, 0.0..=0.9).show_value(true).fixed_decimals(2));
            c.opacity = 1.0 - transparency;
            ui.end_row();

            ui.label("Blur");
            ui.horizontal(|ui| {
                ui.checkbox(&mut c.blur, "Blur what is behind the window");
            });
            ui.end_row();

            ui.label("Blur radius");
            ui.add_enabled(c.blur, egui::Slider::new(&mut c.blur_radius, 0.0..=64.0).fixed_decimals(0));
            ui.end_row();

            ui.label("Side margins");
            ui.add(egui::Slider::new(&mut c.padding, 0.0..=40.0).fixed_decimals(0).suffix(" pt"));
            ui.end_row();

            ui.label("New window size");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut c.columns).range(20..=500).suffix(" columns"));
                ui.label("×");
                ui.add(egui::DragValue::new(&mut c.rows).range(5..=200).suffix(" rows"));
            });
            ui.end_row();
        });
        if c.opacity >= 1.0 && c.blur {
            ui.weak("Blur is only visible when transparency is above zero.");
        }

        section(ui, "Title");
        grid(ui, "title", |ui| {
            ui.label("Title");
            ui.vertical(|ui| {
                ui.add(egui::TextEdit::singleline(&mut c.title_format).desired_width(420.0).hint_text("The title the program sets"));
                ui.weak("Shown on the tab and the window. Empty: the title the program in it sets (most shells: user@host: directory).");
                ui.weak("e.g. \\(session.dirName) \\(session.jobName), or \\(session.remoteHostname) \\(session.directory) to name the host only when away.");
                ui.weak("Variables: \\(session.name) (the program's title), \\(session.directory), \\(session.dirName), \\(session.path),");
                ui.weak("\\(session.jobName), \\(session.username), \\(session.hostname), \\(session.remoteHostname), \\(profile.name), \\(user.NAME).");
            });
            ui.end_row();

            ui.label("");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.title_hide_local_host, "Leave out this Mac's name");
                let name = crate::title::local_names().first().cloned().unwrap_or_else(|| "this Mac".into());
                ui.weak(format!("\u{201c}you@{name}: ~/src\u{201d} shows as \u{201c}~/src\u{201d}. Other machines' names stay."));
            });
            ui.end_row();
        });

        section(ui, "Badge");
        grid(ui, "badge", |ui| {
            ui.label("Badge");
            ui.vertical(|ui| {
                ui.add(egui::TextEdit::singleline(&mut c.badge).desired_width(420.0).hint_text("None"));
                ui.weak("A large faint label in the corner of each pane with this profile.");
                ui.weak("Variables: the same as the title's.");
            });
            ui.end_row();

            ui.label("Colour");
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut c.badge_color);
                ui.add(egui::Slider::new(&mut c.badge_opacity, 0.0..=1.0).text("opacity").fixed_decimals(2));
            });
            ui.end_row();
        });

        section(ui, "Tabs");
        grid(ui, "tabs", |ui| {
            ui.label("Theme");
            ui.vertical(|ui| {
                ui.radio_value(&mut c.tabs_in_titlebar, true, "Minimal: tabs in the title bar");
                ui.radio_value(&mut c.tabs_in_titlebar, false, "Regular: tab bar below the title bar");
            });
            ui.end_row();

            // These only apply to the separate tab bar.
            let separate = !c.tabs_in_titlebar;
            ui.label("Tab bar");
            ui.add_enabled(
                separate,
                egui::Checkbox::new(&mut c.tab_bar_always, "Show even when there is only one tab"),
            );
            ui.end_row();

            ui.label("Tab bar location");
            ui.add_enabled_ui(separate, |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut c.tab_bar_bottom, false, "Top");
                    ui.radio_value(&mut c.tab_bar_bottom, true, "Bottom");
                });
            });
            ui.end_row();
        });

        section(ui, "Status bar");
        grid(ui, "status_bar", |ui| {
            ui.label("Status bar");
            ui.checkbox(&mut c.status_bar, "Show a status bar");
            ui.end_row();

            ui.label("Location");
            ui.add_enabled_ui(c.status_bar, |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut c.status_bar_top, false, "Bottom");
                    ui.radio_value(&mut c.status_bar_top, true, "Top");
                });
            });
            ui.end_row();

            ui.label("Shows");
            ui.add_enabled_ui(c.status_bar, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut c.status_bar_components).desired_width(520.0));
                        if ui.button("Default").clicked() {
                            c.status_bar_components = crate::statusbar::DEFAULT.to_string();
                        }
                    });
                    let names: Vec<&str> = crate::statusbar::NAMES.iter().map(|(name, _)| *name).collect();
                    ui.weak(format!("In order, separated by commas: {}.", names.join(", ")));
                    ui.weak("Anything else is shown as written.");
                });
            });
            ui.end_row();
        });

        section(ui, "Panes");
        grid(ui, "panes", |ui| {
            ui.label("Inactive split panes");
            ui.checkbox(&mut c.dim_inactive, "Dim");
            ui.end_row();

            ui.label("Dimming amount");
            ui.add_enabled(
                c.dim_inactive,
                egui::Slider::new(&mut c.dim_amount, 0.0..=0.9).fixed_decimals(2),
            );
            ui.end_row();
        });
    }

    fn text(&mut self, ui: &mut egui::Ui) {
        section(ui, "Font");
        let current = self.config.font.clone().unwrap_or_else(|| "Menlo (default)".into());
        ui.horizontal(|ui| {
            ui.label("Current:");
            ui.strong(&current);
        });
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.font_filter)
                    .hint_text("Filter fonts…")
                    .desired_width(240.0),
            );
            if ui.checkbox(&mut self.all_fonts, "Include proportional fonts").changed() {
                self.families = font::list_families(!self.all_fonts);
            }
        });
        let filter = self.font_filter.to_lowercase();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("fonts").max_height(170.0).auto_shrink([false, false]).show(
                ui,
                |ui| {
                    let mut shown = 0;
                    for family in &self.families {
                        if !filter.is_empty() && !family.to_lowercase().contains(&filter) {
                            continue;
                        }
                        shown += 1;
                        let selected = self.config.font.as_deref() == Some(family.as_str());
                        if ui.selectable_label(selected, family).clicked() {
                            self.config.font = Some(family.clone());
                        }
                    }
                    if shown == 0 {
                        ui.weak("No matching fonts.");
                    }
                },
            );
        });

        let c = &mut self.config;
        grid(ui, "text", |ui| {
            ui.label("Size");
            ui.add(egui::DragValue::new(&mut c.font_size).range(6.0..=72.0).speed(0.25).suffix(" pt"));
            ui.end_row();

            ui.label("Character spacing");
            ui.add(egui::Slider::new(&mut c.h_spacing, 0.5..=2.0).fixed_decimals(2));
            ui.end_row();

            ui.label("Line spacing");
            ui.add(egui::Slider::new(&mut c.v_spacing, 0.5..=2.0).fixed_decimals(2));
            ui.end_row();

            ui.label("Styles");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.bold_font, "Use bold fonts");
                ui.checkbox(&mut c.italic_font, "Use italic fonts");
            });
            ui.end_row();

            ui.label("Rendering");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.antialias, "Anti-aliased");
                ui.checkbox(&mut c.font_smoothing, "Font smoothing (thicker strokes)");
                ui.checkbox(&mut c.builtin_powerline, "Draw powerline glyphs with built-in shapes")
                    .on_hover_text("Separators fill the cell exactly instead of using the font's glyphs.");
                ui.checkbox(&mut c.ligatures, "Use ligatures")
                    .on_hover_text("Joins sequences like -> and != when the font has ligatures for them.");
            });
            ui.end_row();
        });

        section(ui, "Cursor");
        grid(ui, "cursor", |ui| {
            ui.label("Shape");
            ui.horizontal(|ui| {
                ui.radio_value(&mut c.cursor_shape, CursorShape::Block, "Box");
                ui.radio_value(&mut c.cursor_shape, CursorShape::Bar, "Vertical bar");
                ui.radio_value(&mut c.cursor_shape, CursorShape::Underline, "Underline");
            });
            ui.end_row();

            ui.label("Blinking");
            ui.checkbox(&mut c.cursor_blink, "Blinking cursor");
            ui.end_row();
        });
    }

    fn colors(&mut self, ui: &mut egui::Ui) {
        section(ui, "Colour presets");
        ui.horizontal_wrapped(|ui| {
            for (name, preset) in theme::presets() {
                if ui.button(name).clicked() {
                    self.config.theme = preset;
                    self.status = format!("Loaded the {name} preset.");
                }
            }
            if ui.button("iTerm2 profile").clicked() {
                let mut imported = self.config.clone();
                self.status = if imported.import_iterm2() {
                    self.config.theme = imported.theme;
                    "Loaded colours from iTerm2.".into()
                } else {
                    "No iTerm2 profile found.".into()
                };
            }
        });

        let t = &mut self.config.theme;
        section(ui, "Basic colours");
        grid(ui, "basic", |ui| {
            ui.label("Foreground");
            ui.color_edit_button_srgb(&mut t.fg);
            ui.label("Background");
            ui.color_edit_button_srgb(&mut t.bg);
            ui.end_row();

            ui.label("Cursor");
            ui.color_edit_button_srgb(&mut t.cursor);
            ui.label("Cursor text");
            optional_color(ui, &mut t.cursor_text, t.bg);
            ui.end_row();

            ui.label("Selection");
            ui.color_edit_button_srgb(&mut t.selection);
            ui.label("Selected text");
            optional_color(ui, &mut t.selection_text, t.fg);
            ui.end_row();

            ui.label("Bold");
            optional_color(ui, &mut t.bold, t.fg);
            ui.end_row();
        });

        section(ui, "ANSI colours");
        const NAMES: [&str; 8] = ["Black", "Red", "Green", "Yellow", "Blue", "Magenta", "Cyan", "White"];
        egui::Grid::new("ansi").spacing([14.0, 8.0]).show(ui, |ui| {
            ui.label("");
            for name in NAMES {
                ui.weak(name);
            }
            ui.end_row();
            ui.label("Normal");
            for c in &mut t.ansi[..8] {
                ui.color_edit_button_srgb(c);
            }
            ui.end_row();
            ui.label("Bright");
            for c in &mut t.ansi[8..] {
                ui.color_edit_button_srgb(c);
            }
            ui.end_row();
        });

        section(ui, "Text contrast");
        grid(ui, "contrast", |ui| {
            ui.label("Bold text");
            ui.checkbox(&mut t.brighten_bold, "Brighten bold text");
            ui.end_row();

            ui.label("Minimum contrast");
            ui.add(egui::Slider::new(&mut t.minimum_contrast, 0.0..=1.0).fixed_decimals(2))
                .on_hover_text("Lightens or darkens text that is too close to its background.");
            ui.end_row();
        });
    }

    fn ai_tab(&mut self, ui: &mut egui::Ui) {
        use crate::ai::{Permission, Provider, CAPABILITIES};
        let c = &mut self.config;
        section(ui, "Consent");
        grid(ui, "ai_consent", |ui| {
            ui.label("Generative AI");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.ai_enabled, "Enable generative AI features");
                ui.weak("Off, nothing from your terminal is ever sent. On, Zero sends only what each feature below says, to the provider you choose.");
            });
            ui.end_row();
        });

        section(ui, "Model");
        let (ai_key, ai_note, ai_has_key) = (&mut self.ai_key, &mut self.ai_note, &mut self.ai_has_key);
        let saved_name = &mut self.ai_saved_name;
        let models = &mut self.ai_models;
        models.tick(ui.ctx(), c.ai());
        let test = &mut self.ai_test;
        test.tick(&c.ai());
        if test.pending.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        grid(ui, "ai", |ui| {
            use crate::ai::{Format, Provider, Share, PROVIDERS};
            ui.label("Provider");
            egui::ComboBox::from_id_salt("ai_provider").selected_text(c.ai_provider.label()).show_ui(ui, |ui| {
                for provider in PROVIDERS {
                    ui.selectable_value(&mut c.ai_provider, *provider, provider.label());
                }
            });
            ui.end_row();
            let provider = c.ai_provider;
            if provider == Provider::Off {
                return;
            }
            ui.label("Model");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    let hint = if provider == Provider::Custom { "e.g. llama3.1".to_string() } else { provider.default_model().to_string() };
                    ui.add(egui::TextEdit::singleline(&mut c.ai_model).hint_text(hint).desired_width(260.0));
                    let list = models.models();
                    ui.add_enabled_ui(!list.is_empty(), |ui| {
                        egui::ComboBox::from_id_salt("ai_models").selected_text("Choose").width(90.0).height(360.0).show_ui(ui, |ui| {
                            for model in list {
                                let label = if model.name != model.id { format!("{}  \u{2014}  {}", model.name, model.id) } else { model.id.clone() };
                                if ui.selectable_label(c.ai_model.trim() == model.id, label).clicked() {
                                    c.ai_model = model.id.clone();
                                }
                            }
                        });
                    });
                    if ui.add_enabled(models.pending.is_none(), egui::Button::new("Refresh")).on_hover_text("Ask for the list of models again").clicked() {
                        models.refresh();
                    }
                });
                let status = match &models.result {
                    _ if models.pending.is_some() => format!("Asking {} for its models\u{2026}", provider.short()),
                    Some(Ok(list)) if list.is_empty() => format!("{} listed no models.", capitalized(provider.short())),
                    Some(Ok(list)) => {
                        let mut status = format!("{} model{} from {}.", list.len(), if list.len() == 1 { "" } else { "s" }, provider.short());
                        let chosen = c.ai_model.trim();
                        if !chosen.is_empty() && !list.iter().any(|m| m.id == chosen) {
                            status.push_str(&format!(" \u{201c}{chosen}\u{201d} is not one of them."));
                        }
                        status
                    }
                    Some(Err(e)) => e.clone(),
                    None => String::new(),
                };
                if !status.is_empty() {
                    ui.weak(status);
                }
            });
            ui.end_row();

            ui.label("Endpoint");
            ui.vertical(|ui| {
                let hint = match provider {
                    Provider::Claude => "https://api.anthropic.com/v1/messages",
                    Provider::OpenAi => "https://api.openai.com/v1/chat/completions",
                    Provider::Gemini => "Google's address for the model",
                    _ => "http://localhost:11434",
                };
                ui.add(egui::TextEdit::singleline(&mut c.ai_endpoint).hint_text(hint).desired_width(420.0));
                let endpoint = c.ai_endpoint.trim();
                if !endpoint.is_empty() {
                    // What it is completed to, when it names only the server.
                    match crate::ai::request_url(&c.ai()) {
                        Ok(url) if url != endpoint => {
                            ui.weak(format!("Requests go to {url}"));
                        }
                        Ok(_) => {}
                        Err(e) => {
                            ui.colored_label(ui.visuals().error_fg_color, e.replace('\u{2192}', ">"));
                        }
                    }
                }
                if provider == Provider::Custom {
                    ui.weak("The server's address is enough: /v1 and the path for the format are added when missing.");
                } else {
                    ui.weak("Leave empty for the provider's own address; set it to go through a proxy.");
                }
            });
            ui.end_row();

            if provider == Provider::Custom {
                ui.label("Request format");
                egui::ComboBox::from_id_salt("ai_format")
                    .selected_text(if c.ai_format == Format::OpenAi { "OpenAI chat completions" } else { "Anthropic messages" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut c.ai_format, Format::OpenAi, "OpenAI chat completions");
                        ui.selectable_value(&mut c.ai_format, Format::Anthropic, "Anthropic messages");
                    });
                ui.end_row();
            }

            ui.label("API key");
            ui.vertical(|ui| {
                if ai_has_key.is_none_or(|(shown, _)| shown != provider) {
                    *ai_has_key = Some((provider, crate::ai::keys::stored(provider).is_some()));
                }
                let saved = ai_has_key.is_some_and(|(_, has)| has);
                let env = provider.env_key().filter(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()));
                let state = match (saved, env) {
                    (true, _) => "A key is saved in the Keychain.".to_string(),
                    (false, Some(name)) => format!("Using ${name} from the environment Zero started in."),
                    (false, None) if provider == Provider::Custom => "None (not every endpoint needs one).".to_string(),
                    (false, None) => "None yet.".to_string(),
                };
                ui.label(state);
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(ai_key).password(true).hint_text("Paste a key").desired_width(260.0));
                    if ui.add_enabled(!ai_key.trim().is_empty(), egui::Button::new("Save")).clicked() {
                        models.key_changes += 1;
                        *ai_note = match crate::ai::keys::set(provider, ai_key) {
                            Ok(()) => "Saved in the Keychain.".to_string(),
                            Err(e) => e,
                        };
                        crate::passwords::wipe(unsafe { ai_key.as_bytes_mut() });
                        ai_key.clear();
                        *ai_has_key = None;
                    }
                    if ui.add_enabled(saved, egui::Button::new("Remove")).clicked() {
                        models.key_changes += 1;
                        *ai_note = match crate::ai::keys::delete(provider) {
                            Ok(()) => "Removed from the Keychain.".to_string(),
                            Err(e) => e,
                        };
                        *ai_has_key = None;
                    }
                });
                if !ai_note.is_empty() {
                    ui.weak(ai_note.as_str());
                }
                ui.weak("Keys are kept in the macOS Keychain, never in the config file.");
            });
            ui.end_row();

            ui.label("Connection");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    if ui.add_enabled(test.pending.is_none(), egui::Button::new("Test")).clicked() {
                        test.start(ui.ctx(), c.ai());
                    }
                    ui.weak("Asks the model to reply \u{201c}OK\u{201d}, with nothing from your terminal.");
                });
                let settings = c.ai();
                if let Some((status, ok)) = test.status(provider, &settings.model()) {
                    let colour = if ok { ui.visuals().weak_text_color() } else { ui.visuals().error_fg_color };
                    ui.add(egui::Label::new(egui::RichText::new(status).color(colour)).wrap());
                }
            });
            ui.end_row();

            ui.label("Saved models");
            ui.vertical(|ui| {
                saved_models(ui, c, saved_name);
            });
            ui.end_row();

            ui.label("Timeout");
            ui.add(egui::DragValue::new(&mut c.ai_timeout).range(5..=3600).suffix(" seconds"));
            ui.end_row();

            ui.label("Send along");
            ui.vertical(|ui| {
                egui::ComboBox::from_id_salt("ai_share").selected_text(c.ai_share.label()).show_ui(ui, |ui| {
                    for share in [Share::Nothing, Share::Directory, Share::Screen] {
                        ui.selectable_value(&mut c.ai_share, share, share.label());
                    }
                });
                ui.weak("Requests go from Zero straight to the provider. Suggested commands are typed at the prompt, never run.");
            });
            ui.end_row();
        });


        section(ui, "Features");
        grid(ui, "ai_features", |ui| {
            ui.label("Ask AI");
            ui.weak("\u{2318}Y: describe what to do; the suggested command is typed at the prompt, not run.");
            ui.end_row();

            ui.label("Suggestions");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.ai_suggest, "Suggest the rest of the command line as I type (\u{2192} accepts)");
                ui.weak("When on, what you type at a shell prompt is sent to the provider after a short pause. Never at a password prompt, nor for lines starting with a space.");
            });
            ui.end_row();

            ui.label("Chat");
            ui.weak("\u{2318}\u{21e7}Y opens a chat about the focused session. Its tools act only as the permissions below allow.");
            ui.end_row();

            ui.label("Safety");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.ai_check_safety, "Use AI to check the safety of commands before a chat runs them");
                ui.weak("A command judged unsafe always asks first, whatever its permission.");
            });
            ui.end_row();
        });

        section(ui, "Chat permissions");
        ui.weak("The default permissions for new chats; a chat can be allowed more as it goes.");
        grid(ui, "ai_permissions", |ui| {
            for capability in CAPABILITIES {
                ui.label(capability.label()).on_hover_text(capability.explain());
                let slot = &mut c.ai_allow[capability.index()];
                egui::ComboBox::from_id_salt(("ai_allow", capability.key())).selected_text(slot.label()).width(170.0).show_ui(ui, |ui| {
                    for permission in [Permission::Ask, Permission::Allow, Permission::Never] {
                        ui.selectable_value(slot, permission, permission.label());
                    }
                });
                ui.end_row();
            }
        });

        section(ui, "Prompts");
        ui.weak(r"Variables: \(shell), \(uname), \(cwd), \(ai.prompt) (what you asked), \(line) (the command line typed). Empty uses the built-in prompt.");
        for (label, text, default) in [
            ("Ask AI (\u{2318}Y)", &mut c.ai_prompt_command, crate::ai::DEFAULT_COMMAND_PROMPT),
            ("Suggestions while typing", &mut c.ai_prompt_suggest, crate::ai::DEFAULT_SUGGEST_PROMPT),
            ("Chat (its system prompt)", &mut c.ai_prompt_chat, crate::ai::DEFAULT_CHAT_PROMPT),
        ] {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.strong(label);
                if ui.add_enabled(!text.is_empty(), egui::Button::new("Use built-in")).clicked() {
                    text.clear();
                }
                if ui.add_enabled(text.is_empty(), egui::Button::new("Edit a copy")).clicked() {
                    *text = default.to_string();
                }
            });
            ui.add(egui::TextEdit::multiline(text).hint_text(default).desired_rows(4).desired_width(f32::INFINITY).font(egui::TextStyle::Monospace));
        }
        let _ = Provider::Off;
    }

    fn terminal(&mut self, ui: &mut egui::Ui) {
        let c = &mut self.config;
        section(ui, "Scrollback");
        grid(ui, "terminal", |ui| {
            ui.label("Scrollback lines");
            ui.add(egui::DragValue::new(&mut c.scrollback).range(0..=1_000_000).speed(100.0));
            ui.end_row();
        });

        section(ui, "Clicked files");
        grid(ui, "files", |ui| {
            ui.label("Cmd+click a file to open it in");
            ui.vertical(|ui| {
                egui::ComboBox::from_id_salt("open_files_with")
                    .selected_text(c.open_files_with.label())
                    .show_ui(ui, |ui| {
                        for editor in crate::editor::ALL {
                            ui.selectable_value(&mut c.open_files_with, *editor, editor.label());
                        }
                    });
                use crate::editor::Editor;
                match c.open_files_with {
                    Editor::Default => {
                        ui.weak("Opens without the line number. Programs and scripts are shown in Finder, not run.");
                    }
                    Editor::Command | Editor::Tab => {
                        ui.add(
                            egui::TextEdit::singleline(&mut c.open_files_command)
                                .hint_text(crate::editor::DEFAULT_COMMAND)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(420.0),
                        );
                        ui.weak(
                            "Run by your login shell, in the session's directory. {file}, {line}, {column} \
                             and {dir} are filled in, already quoted: don't put quotes around them.",
                        );
                    }
                    _ => {
                        ui.weak("Opens at the line and column after the name, as in src/main.rs:12:5.");
                    }
                }
            });
            ui.end_row();
        });

        section(ui, "Automatic profile switching");
        grid(ui, "autoswitch", |ui| {
            ui.label("Switch to this profile in");
            ui.vertical(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut c.switch_rules)
                        .hint_text("prod-*, root@, ~/work/*, &vim")
                        .font(egui::TextStyle::Monospace)
                        .desired_width(420.0),
                );
                ui.weak(
                    "Comma-separated rules of the form user@host:/path &job; every part is optional and \
                     * matches anything. A pane takes on the profile whose rule matches best, and goes back \
                     to its own when none do. Needs shell integration for users, hosts and directories.",
                );
            });
            ui.end_row();
        });

        section(ui, "Emulation");
        grid(ui, "emulation", |ui| {
            ui.label("Report terminal type");
            ui.add(egui::TextEdit::singleline(&mut c.term).desired_width(200.0))
                .on_hover_text("The TERM variable. Applies to new tabs and panes.");
            ui.end_row();

            ui.label("Mouse");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.mouse_reporting, "Enable mouse reporting");
                ui.checkbox(
                    &mut c.alternate_scroll,
                    "Scroll wheel sends arrow keys in alternate screen mode",
                );
            });
            ui.end_row();
        });

        section(ui, "Shell integration");
        grid(ui, "shell", |ui| {
            ui.label("Shell");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.shell_integration, "Load shell integration")
                    .on_hover_text("Applies to new tabs and panes.");
                ui.weak(
                    "The shell reports its prompts, each command's exit status and its \
                     directory. zsh loads this by itself. For bash, add to ~/.bashrc:",
                );
                ui.add(
                    egui::TextEdit::singleline(
                        &mut "[ -n \"$ZERO_SHELL_INTEGRATION\" ] && source \"$ZERO_SHELL_INTEGRATION/zero.bash\"",
                    )
                    .font(egui::TextStyle::Monospace)
                    .desired_width(560.0),
                );
                ui.weak("fish has a zero.fish in the same folder (~/.config/zero/shell).");
            });
            ui.end_row();

            ui.label("Prompt marks");
            ui.checkbox(&mut c.show_marks, "Show a mark beside each prompt (blue: succeeded, red: failed)");
            ui.end_row();

            ui.label("Long commands");
            ui.checkbox(
                &mut c.notify_finished,
                "Notify when a command that ran 10 seconds or more finishes out of view",
            );
            ui.end_row();
        });

        section(ui, "Notifications");
        grid(ui, "bell", |ui| {
            ui.label("Bell");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.audible_bell, "Audible bell");
                ui.checkbox(&mut c.visual_bell, "Flash visual bell");
            });
            ui.end_row();
        });
    }

    fn triggers(&mut self, ui: &mut egui::Ui) {
        section(ui, &format!("Triggers for the profile \"{}\"", self.config.name));
        ui.label(
            "A trigger watches this profile's output for a regular expression and acts when a \
             line matches. Lines are checked when they are finished; tick Instant to also check \
             the line still being written, which prompts need.",
        );
        ui.weak(
            "In notifications and sent text, \\0 is the match, \\1 to \\9 its groups, and \\n is \
             Return. A command gets them as $0, $1 … instead, so quote them: say \"$1\".",
        );
        ui.add_space(6.0);

        let mut remove = None;
        let triggers = &mut self.config.triggers;
        for (i, trigger) in triggers.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    let valid = regex::Regex::new(&trigger.regex).is_ok();
                    let mut field = egui::TextEdit::singleline(&mut trigger.regex)
                        .hint_text("Regular expression")
                        .font(egui::TextStyle::Monospace)
                        .desired_width(200.0);
                    if !valid {
                        field = field.text_color(egui::Color32::from_rgb(240, 110, 110));
                    }
                    ui.add(field).on_hover_text(if valid {
                        "Matched against each line of output. Case matters; start with (?i) to ignore it."
                    } else {
                        "This is not a valid regular expression, so the trigger is off."
                    });

                    let label = TRIGGER_ACTIONS.iter().find(|a| a.0 == trigger.action).map_or("", |a| a.2);
                    egui::ComboBox::from_id_salt("action").selected_text(label).width(140.0).show_ui(ui, |ui| {
                        for (action, _, label) in TRIGGER_ACTIONS {
                            ui.selectable_value(&mut trigger.action, *action, *label);
                        }
                    });

                    match trigger.action {
                        TriggerAction::Highlight => {
                            ui.label("Text");
                            optional_color(ui, &mut trigger.fg, [0, 0, 0]);
                            ui.label("Back");
                            optional_color(ui, &mut trigger.bg, [255, 225, 60]);
                        }
                        TriggerAction::Bell => {
                            ui.weak("Plays the alert sound");
                        }
                        other => {
                            let hint = match other {
                                TriggerAction::Notify => "Notification text",
                                TriggerAction::SendText => "Text to type, e.g. yes\\n",
                                _ => "Shell command, e.g. say \"$1\"",
                            };
                            ui.add(
                                egui::TextEdit::singleline(&mut trigger.text)
                                    .hint_text(hint)
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(215.0),
                            );
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                        ui.checkbox(&mut trigger.instant, "Instant");
                    });
                });
            });
        }
        if let Some(i) = remove {
            triggers.remove(i);
        }
        if triggers.is_empty() {
            ui.weak("This profile has no triggers.");
        }
        ui.add_space(4.0);
        if ui.add_enabled(triggers.len() < MAX_TRIGGERS, egui::Button::new("Add trigger")).clicked() {
            triggers.push(Trigger::default());
        }
    }

    /// The snippets worth saving: those with both a title and text.
    pub fn snippets_result(&self) -> Vec<crate::clips::Snippet> {
        use crate::clips::{clean_title, Snippet, MAX_TEXT};
        self.snippets
            .iter()
            .map(|s| Snippet { title: clean_title(&s.title), text: s.text.clone() })
            .filter(|s| !s.title.is_empty() && !s.text.is_empty() && s.text.len() <= MAX_TEXT)
            .collect()
    }

    fn snippets(&mut self, ui: &mut egui::Ui) {
        section(ui, "Snippets");
        ui.label("Pieces of text to paste again. Cmd+Opt+S lists them in a terminal window; Return pastes the one chosen.");
        ui.weak("End a snippet with an empty line to have it run when pasted. They are kept in ~/.config/zero/snippets.");
        ui.add_space(6.0);
        self.snippet = self.snippet.min(self.snippets.len().saturating_sub(1));
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(200.0);
                for (i, snippet) in self.snippets.iter().enumerate() {
                    let title = if snippet.title.trim().is_empty() { "Untitled" } else { snippet.title.as_str() };
                    ui.selectable_value(&mut self.snippet, i, title);
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("+").on_hover_text("New snippet").clicked() {
                        self.snippets.push(crate::clips::Snippet::default());
                        self.snippet = self.snippets.len() - 1;
                    }
                    if ui.add_enabled(!self.snippets.is_empty(), egui::Button::new("-")).on_hover_text("Delete this snippet").clicked() {
                        self.snippets.remove(self.snippet);
                        self.snippet = self.snippet.min(self.snippets.len().saturating_sub(1));
                    }
                });
            });
            ui.separator();
            ui.vertical(|ui| match self.snippets.get_mut(self.snippet) {
                Some(snippet) => {
                    ui.add(egui::TextEdit::singleline(&mut snippet.title).hint_text("Title").desired_width(f32::INFINITY));
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut snippet.text)
                            .hint_text("Text to paste")
                            .font(egui::TextStyle::Monospace)
                            .desired_rows(12)
                            .desired_width(f32::INFINITY),
                    );
                    if snippet.title.trim().is_empty() || snippet.text.is_empty() {
                        ui.weak("Saved once it has a title and some text.");
                    }
                }
                None => {
                    ui.weak("No snippets yet. Press + to write one.");
                }
            });
        });
    }

    fn keys(&mut self, ui: &mut egui::Ui) {
        section(ui, "Hotkey window");
        ui.label(
            "A terminal that drops down from the top of the screen when you press a shortcut \
             anywhere, in any application, and goes away when you press it again.",
        );
        let names: Vec<String> = self.store.profiles.iter().map(|p| p.name.clone()).collect();
        let c = &mut self.config;
        grid(ui, "hotkey", |ui| {
            ui.label("Shortcut");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut c.hotkey).desired_width(160.0).hint_text("none"));
                if ui.button("Use alt+space").clicked() {
                    c.hotkey = "alt+space".into();
                }
                if !c.hotkey.trim().is_empty() && keys::hotkey_code(&c.hotkey).is_none() {
                    let warn = egui::Color32::from_rgb(0xf0, 0xa0, 0x60);
                    ui.colored_label(warn, "Needs a modifier and a key, like ctrl+`");
                }
            });
            ui.end_row();

            ui.label("Height");
            ui.add(egui::Slider::new(&mut c.hotkey_height, 10.0..=100.0).suffix("% of the screen").fixed_decimals(0));
            ui.end_row();

            ui.label("Profile");
            let shown = if c.hotkey_profile.is_empty() { "Default profile" } else { c.hotkey_profile.as_str() };
            egui::ComboBox::from_id_salt("hotkey_profile").selected_text(shown.to_string()).show_ui(ui, |ui| {
                ui.selectable_value(&mut c.hotkey_profile, String::new(), "Default profile");
                for name in &names {
                    ui.selectable_value(&mut c.hotkey_profile, name.clone(), name);
                }
            });
            ui.end_row();

            ui.label("Behaviour");
            ui.vertical(|ui| {
                ui.checkbox(&mut c.hotkey_autohide, "Hide when it loses the keyboard focus");
                ui.checkbox(&mut c.hotkey_animate, "Slide in and out");
            });
            ui.end_row();
        });

        section(ui, "Shortcuts");
        ui.horizontal(|ui| {
            ui.weak("Write shortcuts like cmd+shift+d; separate alternatives with a space.");
            if ui.button("Restore defaults").clicked() {
                self.config.bindings = keys::default_bindings();
            }
        });
        ui.add_space(6.0);

        // Count how many actions claim each shortcut, to flag conflicts.
        let mut owners = std::collections::HashMap::<String, usize>::new();
        for binding in &self.config.bindings {
            for combo in binding.split_whitespace().filter_map(keys::normalize) {
                *owners.entry(combo).or_default() += 1;
            }
        }
        let warn = egui::Color32::from_rgb(0xf0, 0xa0, 0x60);
        grid(ui, "keys", |ui| {
            for (info, binding) in keys::ACTIONS.iter().zip(self.config.bindings.iter_mut()) {
                ui.label(info.label);
                ui.add(egui::TextEdit::singleline(binding).desired_width(280.0).hint_text("none"));
                let invalid = keys::invalid_combos(binding);
                let clash = binding
                    .split_whitespace()
                    .filter_map(keys::normalize)
                    .any(|combo| owners.get(&combo).copied().unwrap_or(0) > 1);
                if !invalid.is_empty() {
                    ui.colored_label(warn, format!("Not a shortcut: {}", invalid.join(" ")));
                } else if clash {
                    ui.colored_label(warn, "Also used by another action");
                } else {
                    ui.label("");
                }
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ui.weak("Cmd+1 … Cmd+9 always select tabs.");
    }
}

/// The saved models: switch to one, delete one, or save the current one.
fn saved_models(ui: &mut egui::Ui, c: &mut Config, name: &mut String) {
    let mut chosen = None;
    let mut removed = None;
    for (i, saved) in c.ai_saved.iter().enumerate() {
        ui.horizontal(|ui| {
            let current = saved.provider == c.ai_provider && saved.model == c.ai_model && saved.endpoint == c.ai_endpoint;
            if ui.selectable_label(current, &saved.name).on_hover_text(format!("{} \u{b7} {}", saved.provider.label(), if saved.model.is_empty() { "default model" } else { &saved.model })).clicked() {
                chosen = Some(i);
            }
            if ui.small_button("\u{2715}").on_hover_text("Delete").clicked() {
                removed = Some(i);
            }
        });
    }
    if let Some(i) = chosen {
        let saved = c.ai_saved[i].clone();
        (c.ai_provider, c.ai_model, c.ai_endpoint, c.ai_format) = (saved.provider, saved.model, saved.endpoint, saved.format);
    }
    if let Some(i) = removed {
        c.ai_saved.remove(i);
    }
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(name).hint_text("Name").desired_width(160.0));
        let clean = name.trim().to_string();
        if ui.add_enabled(!clean.is_empty() && c.ai_saved.len() < 50, egui::Button::new("Save current")).clicked() {
            c.ai_saved.retain(|s| s.name != clean);
            c.ai_saved.push(crate::ai::Saved {
                name: clean,
                provider: c.ai_provider,
                model: c.ai_model.clone(),
                endpoint: c.ai_endpoint.clone(),
                format: c.ai_format,
            });
            name.clear();
        }
    });
    ui.weak("Keys stay per provider, in the Keychain.");
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(10.0);
    ui.label(egui::RichText::new(title).strong().size(15.0));
    ui.separator();
}

fn grid(ui: &mut egui::Ui, id: &str, contents: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([24.0, 12.0]).show(ui, contents);
}

/// A colour that can be switched off (falling back to `fallback`).
fn optional_color(ui: &mut egui::Ui, value: &mut Option<Rgb>, fallback: Rgb) {
    ui.horizontal(|ui| {
        let mut enabled = value.is_some();
        ui.checkbox(&mut enabled, "");
        let mut colour = value.unwrap_or(fallback);
        ui.add_enabled_ui(enabled, |ui| ui.color_edit_button_srgb(&mut colour));
        *value = enabled.then_some(colour);
    });
}

/// Render one settings tab to a PNG without opening a window, so the UI can
/// be checked headlessly: `zero --snapshot-settings out.png [tab]`.
pub fn snapshot(out: &str, tab: Option<&str>, store: &Store) -> Result<()> {
    let mut ui = SettingsUi::new(store);
    // (Made-up snippets, to show that tab with something in it.)
    ui.snippets = vec![
        crate::clips::Snippet { title: "Restart the app".into(), text: "ssh prod\nsudo systemctl restart app\n".into() },
        crate::clips::Snippet { title: "Tail the log".into(), text: "tail -f /var/log/app.log\n".into() },
    ];
    if let Some(name) = tab {
        ui.tab = TABS
            .iter()
            .find(|(_, label)| label.eq_ignore_ascii_case(name))
            .map(|(tab, _)| *tab)
            .ok_or_else(|| anyhow!("unknown settings tab {name:?}"))?;
    }

    if ui.tab == Tab::Ai {
        // Let the model list arrive, so the picture shows it.
        let ctx = egui::Context::default();
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            ui.ai_models.tick(&ctx, ui.config.ai());
            if ui.ai_models.pending.is_none() || Instant::now() > until {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // Diagnostic: ZERO_SNAPSHOT_AI_TEST=1 presses Test and shows its result.
        if std::env::var_os("ZERO_SNAPSHOT_AI_TEST").is_some() {
            ui.ai_test.start(&ctx, ui.config.ai());
            while ui.ai_test.pending.is_some() && Instant::now() < until + Duration::from_secs(20) {
                ui.ai_test.tick(&ui.config.ai());
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    render_form(out, &mut ui, egui::vec2(760.0, 600.0))
}

/// Render a form to a PNG without opening a window, at this size in points.
pub fn render_form<U: Form>(out: &str, ui: &mut U, points: egui::Vec2) -> Result<()> {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .ok_or_else(|| anyhow!("no GPU adapter available"))?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))?;
    let scale = 2.0;
    let (width, height) = ((points.x * scale) as u32, (points.y * scale) as u32);
    let ctx = egui::Context::default();
    style(&ctx);
    let input = || {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(scale);
        raw
    };
    // The first pass only measures (and uploads the font atlas); the second
    // lays out with real sizes.
    let first = ctx.run(input(), |ctx| ui.show(ctx));
    let output = ctx.run(input(), |ctx| ui.show(ctx));

    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = egui_wgpu::Renderer::new(&device, format, None, 1, false);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("settings snapshot"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
    let screen = egui_wgpu::ScreenDescriptor {
        size_in_pixels: [width, height],
        pixels_per_point: output.pixels_per_point,
    };
    for (id, delta) in first.textures_delta.set.iter().chain(&output.textures_delta.set) {
        renderer.update_texture(&device, &queue, *id, delta);
    }
    let mut encoder = device.create_command_encoder(&Default::default());
    let extra = renderer.update_buffers(&device, &queue, &mut encoder, &primitives, &screen);
    {
        let mut pass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("settings snapshot"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            })
            .forget_lifetime();
        renderer.render(&mut pass, &primitives, &screen);
    }
    queue.submit(extra.into_iter().chain(Some(encoder.finish())));
    crate::snapshot::save_texture(&device, &queue, &texture, width, height, out)?;
    println!("wrote {out} ({width}x{height})");
    Ok(())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}
