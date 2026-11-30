//! The window, and the glue between audio engine, tray, shortcuts and config.
//!
//! `logic` runs even while the window is hidden, so tray clicks, shortcuts
//! and notifications are handled without drawing anything.

mod appicon;
mod icons;
mod placement;
mod theme;
mod widgets;

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use egui::{Align, Color32, FontId, Layout, RichText, Sense, Vec2, ViewportCommand};

use crate::audio::{self, AudioHandle, Command, Event, Rules, Snapshot};
use crate::autostart;
use crate::config::{self, Access, Config, FilterEngine};
use crate::filter;
use crate::hotkeys::{self, Action, HotkeyEvent, Hotkeys};
use crate::notify::{BlockRequest, Notifier};
use crate::tray::{Tab, Tray, TrayMessage, TrayState};
use crate::update::{self, Status, Updater};
use appicon::IconCache;
use icons::Icon;
use theme::{
    ACCENT_CHOICES, GAP_L, GAP_M, GAP_S, HINT_LINE, Palette, TEXT_BODY, TEXT_CAPTION, TEXT_SMALL,
    accent_to_hex, parse_accent,
};
use widgets::{chip_button, colour_swatch, icon_button, nav_item, number_field, slider, switch};

pub const WINDOW_WIDTH: f32 = 1100.0;
pub const WINDOW_HEIGHT: f32 = 700.0;
pub const MIN_WIDTH: f32 = 900.0;
pub const MIN_HEIGHT: f32 = 520.0;
const SIDEBAR_WIDTH: f32 = 230.0;
/// Where the window waits before it is first shown.
pub const OFFSCREEN: egui::Pos2 = egui::pos2(-32000.0, -32000.0);

const STATUS_TIMEOUT: Duration = Duration::from_secs(4);
const NUMBER_FIELD_WIDTH: f32 = 58.0;
/// Strength sliders apply to the running filter once they rest this long.
const FILTER_DEBOUNCE: Duration = Duration::from_millis(350);
/// Fixed columns of a program row; the name takes the rest.
const STATUS_WIDTH: f32 = 190.0;
const CONTROLS_WIDTH: f32 = 170.0;
const ROW_ICON: f32 = 32.0;
const ROW_MARGIN: egui::Margin = egui::Margin::symmetric(16, 14);
const SUCCESS: Color32 = Color32::from_rgb(0x3D, 0xDC, 0x97);
const WARNING: Color32 = Color32::from_rgb(0xFF, 0xB4, 0x54);

#[derive(PartialEq, Eq, Clone, Copy)]
enum View {
    Apps,
    Filter,
    Hotkeys,
    Settings,
}

/// Everything `main` builds before the window exists.
pub struct Parts {
    pub audio: AudioHandle,
    pub tray: Tray,
    pub tray_messages: Receiver<TrayMessage>,
    pub hotkeys: Hotkeys,
    pub hotkey_events: Receiver<HotkeyEvent>,
    pub notifier: Notifier,
    pub block_requests: Receiver<BlockRequest>,
    pub updater: Updater,
}

pub struct App {
    parts: Parts,
    config: Config,
    config_path: PathBuf,

    snapshot: Snapshot,
    /// Smoothed meter value, 0.0–1.0.
    peak: f32,
    peak_at: Instant,
    last_rules: Option<Rules>,

    view: View,
    palette: Palette,
    visible: bool,
    /// Placed on screen once; afterwards the window manager keeps it.
    placed: bool,
    status: Option<(String, Instant, bool)>,
    notice: Option<String>,
    show_requested: bool,
    quitting: bool,

    icons: IconCache,
    logo: Option<egui::TextureHandle>,
    editing: Option<(String, String)>,

    /// The shortcut being recorded, if any.
    recording: Option<Action>,
    shortcut_problems: HashMap<Action, String>,
    /// Push-to-talk or push-to-mute key currently held.
    held: Option<Action>,

    /// Filter (re)installation running on a worker thread.
    filter_job: Option<Receiver<Result<(), String>>>,
    /// Make the filter the default input once it appears.
    filter_switch_pending: bool,
    /// Strength changed at this time and not yet applied.
    filter_dirty: Option<Instant>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        parts: Parts,
        config: Config,
        config_path: PathBuf,
    ) -> Self {
        let palette = Palette::new(
            config.settings.oled_black,
            parse_accent(&config.settings.accent),
        );
        theme::apply(&cc.egui_ctx, &palette);

        let mut app = Self {
            parts,
            config,
            config_path,
            snapshot: Snapshot::default(),
            peak: 0.0,
            peak_at: Instant::now(),
            last_rules: None,
            view: View::Apps,
            palette,
            visible: false,
            placed: false,
            status: None,
            notice: None,
            show_requested: false,
            quitting: false,
            icons: IconCache::default(),
            logo: appicon::own_icon(64).map(|image| {
                cc.egui_ctx
                    .load_texture("tacet-logo", image, egui::TextureOptions::LINEAR)
            }),
            editing: None,
            recording: None,
            shortcut_problems: HashMap::new(),
            held: None,
            filter_job: None,
            filter_switch_pending: false,
            filter_dirty: None,
        };

        for action in Action::ALL {
            let shortcut = app.shortcut(action).to_string();
            app.register(action, &shortcut);
        }
        if app.config.shortcuts.push_to_talk_mode {
            app.parts.audio.send(Command::SetMicMuted(true));
        }
        app.send_rules();
        app
    }

    pub fn request_show(&mut self, tab: Option<Tab>) {
        self.show_requested = true;
        if let Some(tab) = tab {
            self.view = view_of(tab);
        }
    }

    // --- Small helpers ------------------------------------------------------

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = Some((text.into(), Instant::now(), false));
    }

    fn set_error(&mut self, text: impl Into<String>) {
        self.status = Some((text.into(), Instant::now(), true));
    }

    fn save(&mut self) {
        if let Err(error) = self.config.save(&self.config_path) {
            self.set_error(format!("Could not save settings: {error}"));
        }
    }

    fn refresh_palette(&mut self, ctx: &egui::Context) {
        self.palette = Palette::new(
            self.config.settings.oled_black,
            parse_accent(&self.config.settings.accent),
        );
        theme::apply(ctx, &self.palette);
    }

    fn shortcut(&self, action: Action) -> &str {
        match action {
            Action::ToggleMute => &self.config.shortcuts.toggle_mute,
            Action::PushToTalk => &self.config.shortcuts.push_to_talk,
            Action::PushToMute => &self.config.shortcuts.push_to_mute,
        }
    }

    fn shortcut_mut(&mut self, action: Action) -> &mut String {
        match action {
            Action::ToggleMute => &mut self.config.shortcuts.toggle_mute,
            Action::PushToTalk => &mut self.config.shortcuts.push_to_talk,
            Action::PushToMute => &mut self.config.shortcuts.push_to_mute,
        }
    }

    fn mic_muted(&self) -> bool {
        self.snapshot.mic_muted()
    }

    fn set_mic_muted(&mut self, muted: bool) {
        self.parts.audio.send(Command::SetMicMuted(muted));
        // Shown at once; the engine's snapshot confirms it a moment later.
        for source in &mut self.snapshot.sources {
            source.muted = muted;
        }
    }

    fn filter_on(&self) -> bool {
        self.snapshot.default_source == filter::SOURCE_NAME
    }

    fn filter_present(&self) -> bool {
        self.snapshot.source(filter::SOURCE_NAME).is_some()
    }

    /// Hardware inputs, for the filter's microphone and the level lock.
    fn hardware_sources(&self) -> Vec<audio::SourceInfo> {
        self.snapshot
            .sources
            .iter()
            .filter(|source| !source.virtual_source)
            .cloned()
            .collect()
    }

    fn source_label(&self, name: &str) -> String {
        if name == filter::SOURCE_NAME {
            return "Noise filter".into();
        }
        self.snapshot
            .source(name)
            .map(|source| source.description.clone())
            .unwrap_or_else(|| name.to_string())
    }

    /// The input the level lock holds.
    fn level_source(&self) -> Option<String> {
        let level = &self.config.level;
        if !level.source.is_empty() {
            return Some(level.source.clone());
        }
        if self.filter_present() && !self.config.filter.microphone.is_empty() {
            return Some(self.config.filter.microphone.clone());
        }
        let default = &self.snapshot.default_source;
        (!default.is_empty() && default != filter::SOURCE_NAME).then(|| default.clone())
    }

    fn rules(&self) -> Rules {
        Rules {
            blocked: self.config.blocked().into_iter().collect(),
            routes: self.config.routes(),
            level: if self.config.level.enabled {
                self.level_source()
                    .map(|source| (source, self.config.level.percent))
            } else {
                None
            },
            filter_source: self
                .filter_present()
                .then(|| filter::SOURCE_NAME.to_string()),
        }
    }

    /// Hand the rules to the engine whenever they change.
    fn send_rules(&mut self) {
        let rules = self.rules();
        if self.last_rules.as_ref() != Some(&rules) {
            self.parts.audio.send(Command::Rules(rules.clone()));
            self.last_rules = Some(rules);
        }
    }

    fn update_tray(&mut self) {
        let state = TrayState {
            muted: self.mic_muted(),
            recording: self
                .snapshot
                .recorders
                .iter()
                .map(|recorder| recorder.label.clone())
                .collect(),
            filter_available: self.filter_present()
                || filter::plugin_path(self.config.filter.engine).is_some(),
            filter_on: self.filter_on(),
            push_to_talk: self.config.shortcuts.push_to_talk_mode,
        };
        self.parts.tray.update(state);
    }

    // --- Window -------------------------------------------------------------

    fn show_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        if !self.placed {
            // The window waits off-screen until it is first shown.
            let size = window_size();
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            if let Some(position) = placement::centred(size, ctx.pixels_per_point()) {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(position));
            }
            self.placed = true;
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.visible = true;
        self.parts.audio.send(Command::Refresh);
        self.parts.audio.send(Command::Meter(true));
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        self.visible = false;
        self.recording = None;
        // The meter keeps the filter running; nobody looks at it now.
        self.parts.audio.send(Command::Meter(false));
        self.peak = 0.0;
    }

    fn quit(&mut self, ctx: &egui::Context) {
        if self.quitting {
            return;
        }
        self.save();
        // Push-to-talk keeps the microphone muted only while Tacet runs.
        if self.config.shortcuts.push_to_talk_mode || self.held.is_some() {
            self.parts.audio.send(Command::SetMicMuted(false));
        }
        self.parts.hotkeys.release_all();
        self.quitting = true;
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    // --- Incoming -----------------------------------------------------------

    fn drain_tray(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.parts.tray_messages.try_recv() {
            match message {
                TrayMessage::Show => self.show_window(ctx),
                TrayMessage::ShowSettings => {
                    self.view = View::Settings;
                    self.show_window(ctx);
                }
                TrayMessage::ShowTab(tab) => {
                    self.view = view_of(tab);
                    self.show_window(ctx);
                }
                TrayMessage::Quit => self.quit(ctx),
                TrayMessage::ToggleMute => {
                    let muted = !self.mic_muted();
                    self.set_mic_muted(muted);
                    self.parts.notifier.osd(muted);
                }
                TrayMessage::SetMuted(muted) => {
                    self.set_mic_muted(muted);
                    self.parts.notifier.osd(muted);
                }
                TrayMessage::ToggleFilter => {
                    let on = !self.filter_on();
                    self.set_filter(on);
                }
                TrayMessage::SetLevel(percent) => {
                    self.config.level.enabled = true;
                    self.config.level.percent = percent;
                    self.save();
                    self.set_status(format!("Input level held at {percent} %"));
                }
            }
        }
    }

    fn drain_audio(&mut self) {
        while let Ok(event) = self.parts.audio.events.try_recv() {
            match event {
                Event::Snapshot(snapshot) => {
                    self.notice = None;
                    // Keep names and icons of running programs in the history,
                    // and give programs that already recorded when Tacet
                    // started a time.
                    let mut changed = false;
                    for recorder in &snapshot.recorders {
                        changed |= self.config.describe(
                            &recorder.key,
                            &recorder.label,
                            recorder.icon.as_deref(),
                            &recorder.detail,
                        );
                        if recorder.active
                            && let Some(entry) = self.config.apps.get_mut(&recorder.key)
                            && entry.last_used == 0
                        {
                            entry.last_used = config::now();
                            changed = true;
                        }
                    }
                    if changed {
                        self.save();
                    }
                    self.snapshot = snapshot;
                    if self.filter_switch_pending && self.filter_present() {
                        self.filter_switch_pending = false;
                        self.parts
                            .audio
                            .send(Command::SetDefaultSource(filter::SOURCE_NAME.into()));
                        self.set_status("Noise filter on");
                    }
                    let on = self.filter_on();
                    // While the filter restarts its input is briefly gone and
                    // the default falls back; that is not the user turning it off.
                    if self.config.filter.enabled != on
                        && !self.filter_switch_pending
                        && self.filter_job.is_none()
                    {
                        self.config.filter.enabled = on;
                        self.save();
                    }
                }
                Event::Started {
                    key,
                    label,
                    blocked,
                } => {
                    let new = self.config.seen(&key, &label, config::now());
                    self.save();
                    if blocked {
                        if self.config.settings.notify_blocked {
                            self.parts.notifier.blocked(&label);
                        }
                    } else if new && self.config.settings.notify_new {
                        self.parts.notifier.new_program(&key, &label);
                    }
                }
                Event::Peak(peak) => {
                    // Fast attack, slow release, so speech reads as a level.
                    let elapsed = self.peak_at.elapsed().as_secs_f32();
                    self.peak_at = Instant::now();
                    let decayed = self.peak * (-elapsed * 6.0).exp();
                    self.peak = peak.max(decayed);
                }
                Event::Problem(message) => self.notice = Some(message),
            }
        }
    }

    fn drain_hotkeys(&mut self) {
        while let Ok(event) = self.parts.hotkey_events.try_recv() {
            let ptt = self.config.shortcuts.push_to_talk_mode;
            match event {
                HotkeyEvent::Pressed(Action::ToggleMute) => {
                    let muted = !self.mic_muted();
                    self.set_mic_muted(muted);
                    self.parts.notifier.osd(muted);
                }
                HotkeyEvent::Pressed(Action::PushToTalk) if ptt => {
                    self.held = Some(Action::PushToTalk);
                    self.set_mic_muted(false);
                }
                HotkeyEvent::Released(Action::PushToTalk) if ptt => {
                    self.held = None;
                    self.set_mic_muted(true);
                }
                HotkeyEvent::Pressed(Action::PushToMute) if !ptt => {
                    self.held = Some(Action::PushToMute);
                    self.set_mic_muted(true);
                }
                HotkeyEvent::Released(Action::PushToMute) if !ptt => {
                    self.held = None;
                    self.set_mic_muted(false);
                }
                HotkeyEvent::Changed(action, shortcut) if *self.shortcut(action) != shortcut => {
                    *self.shortcut_mut(action) = shortcut;
                    self.save();
                }
                _ => {}
            }
        }
    }

    fn drain_notifications(&mut self) {
        while let Ok(BlockRequest(key)) = self.parts.block_requests.try_recv() {
            self.set_access(&key, Access::Block);
        }
    }

    // --- Actions ------------------------------------------------------------

    fn set_access(&mut self, key: &str, access: Access) {
        let label = {
            let entry = self.config.apps.entry(key.to_string()).or_default();
            entry.access = access;
            if entry.label.is_empty() {
                key.to_string()
            } else {
                entry.label.clone()
            }
        };
        self.save();
        self.send_rules();
        self.set_status(match access {
            Access::Block => format!("{label} blocked"),
            Access::Allow => format!("{label} allowed"),
        });
    }

    fn set_route(&mut self, key: &str, source: Option<String>) {
        self.config.apps.entry(key.to_string()).or_default().source = source.clone();
        self.save();
        self.parts.audio.send(Command::MoveApp {
            key: key.to_string(),
            source,
        });
        self.send_rules();
    }

    /// Microphone the filter listens to: the configured one, else the
    /// default input if that is hardware, else the first hardware input.
    fn filter_microphone(&self) -> Option<String> {
        if !self.config.filter.microphone.is_empty() {
            return Some(self.config.filter.microphone.clone());
        }
        let hardware = self.hardware_sources();
        hardware
            .iter()
            .find(|source| source.name == self.snapshot.default_source)
            .or(hardware.first())
            .map(|source| source.name.clone())
    }

    fn set_filter(&mut self, on: bool) {
        if on {
            if filter::plugin_path(self.config.filter.engine).is_none() {
                self.set_error(format!(
                    "{} is not installed. Install {}.",
                    filter::engine_name(self.config.filter.engine),
                    filter::package_hint(self.config.filter.engine)
                ));
                return;
            }
            let Some(microphone) = self.filter_microphone() else {
                self.set_error("No microphone found");
                return;
            };
            self.config.filter.microphone = microphone;
            self.config.filter.enabled = true;
            self.save();
            if filter::is_installed() && self.filter_present() {
                self.filter_switch_pending = false;
                self.parts
                    .audio
                    .send(Command::SetDefaultSource(filter::SOURCE_NAME.into()));
                self.set_status("Noise filter on");
            } else {
                // Switched over once the new filter input appears.
                self.filter_switch_pending = true;
                self.reinstall_filter();
            }
        } else {
            self.filter_switch_pending = false;
            self.config.filter.enabled = false;
            self.save();
            if let Some(microphone) = self.filter_microphone() {
                self.parts.audio.send(Command::SetDefaultSource(microphone));
            }
            self.set_status("Noise filter off");
        }
        self.send_rules();
    }

    /// Write the filter file and restart PipeWire's filter service.
    fn reinstall_filter(&mut self) {
        if self.filter_job.is_some() {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        let config = self.config.filter.clone();
        std::thread::spawn(move || {
            let _ = tx.send(filter::install(&config));
        });
        self.filter_job = Some(rx);
        self.set_status("Setting up the noise filter...");
    }

    fn follow_filter_jobs(&mut self, ctx: &egui::Context) {
        if let Some(job) = &self.filter_job {
            match job.try_recv() {
                Ok(Ok(())) => {
                    self.filter_job = None;
                    self.parts.audio.send(Command::Refresh);
                    if self.config.filter.enabled {
                        self.filter_switch_pending = true;
                    }
                }
                Ok(Err(error)) => {
                    self.filter_job = None;
                    self.filter_switch_pending = false;
                    self.set_error(error);
                }
                Err(_) => ctx.request_repaint_after(Duration::from_millis(200)),
            }
        }

        if let Some(since) = self.filter_dirty {
            if since.elapsed() >= FILTER_DEBOUNCE {
                self.filter_dirty = None;
                let config = self.config.filter.clone();
                let running = self.filter_present();
                std::thread::spawn(move || {
                    let result = if running {
                        filter::update_live(&config)
                    } else {
                        filter::write(&config)
                    };
                    if let Err(error) = result {
                        eprintln!("tacet: filter update: {error}");
                    }
                });
            } else {
                ctx.request_repaint_after(FILTER_DEBOUNCE);
            }
        }
    }

    fn register(&mut self, action: Action, shortcut: &str) {
        if !self.parts.hotkeys.available() {
            return;
        }
        match self.parts.hotkeys.set(action, shortcut) {
            Ok(held) => {
                if !shortcut.is_empty() && held.is_empty() {
                    self.shortcut_problems.insert(
                        action,
                        format!("{shortcut} is already used by another shortcut"),
                    );
                } else {
                    self.shortcut_problems.remove(&action);
                }
                if held != self.shortcut(action) {
                    *self.shortcut_mut(action) = held;
                    self.save();
                }
            }
            Err(error) => {
                self.shortcut_problems.insert(action, error);
            }
        }
    }

    fn follow_updater(&mut self, ctx: &egui::Context) {
        let last = self.parts.updater.last_check();
        if last != self.config.settings.last_update_check {
            self.config.settings.last_update_check = last;
            self.save();
        }
        if self.parts.updater.wants_exit() {
            self.quit(ctx);
        }
    }

    /// Record a shortcut from the next key pressed in the window.
    fn capture_shortcut(&mut self, ctx: &egui::Context) {
        let Some(action) = self.recording else {
            return;
        };
        let pressed = ctx.input(|input| {
            input.events.iter().find_map(|event| match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => Some((*key, *modifiers)),
                _ => None,
            })
        });
        let Some((key, modifiers)) = pressed else {
            return;
        };
        if key == egui::Key::Escape {
            self.recording = None;
            return;
        }
        if let Some(shortcut) = hotkeys::from_egui(key, modifiers) {
            self.recording = None;
            *self.shortcut_mut(action) = shortcut.clone();
            self.register(action, &shortcut);
            self.save();
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.palette.background.to_normalized_gamma_f32()
    }

    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if self.show_requested {
            self.show_requested = false;
            self.show_window(ctx);
        }

        // Closing the window keeps the gate running in the tray unless the
        // user turned that off; "Quit" in the tray menu ends it for real.
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting {
            if self.config.settings.close_to_tray {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.hide_window(ctx);
            } else {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.quit(ctx);
            }
        }

        self.drain_tray(ctx);
        self.drain_audio();
        self.drain_hotkeys();
        self.drain_notifications();
        self.follow_filter_jobs(ctx);
        self.follow_updater(ctx);
        self.send_rules();
        self.update_tray();

        // eframe force-shows the window once after its first frame. Hiding it
        // again here keeps Tacet in the tray when started with --background. Only sent while the X
        // server reports the window as mapped: every viewport command asks
        // for another frame, which would otherwise spin while hidden.
        if !self.visible && window_is_shown(frame) {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }

        if let Some((_, since, _)) = self.status
            && since.elapsed() > STATUS_TIMEOUT
        {
            self.status = None;
        }

        if !self.visible {
            return;
        }

        if self.recording.is_some() {
            self.capture_shortcut(ctx);
        }

        if self.status.is_some() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        // Let the meter fall back to zero when the input goes quiet.
        if self.peak > 0.01 {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let palette = self.palette;

        egui::Panel::left("navigation")
            .exact_size(SIDEBAR_WIDTH)
            .frame(egui::Frame {
                fill: palette.surface,
                inner_margin: egui::Margin::symmetric(16, 22),
                stroke: egui::Stroke::new(1.0, palette.border),
                ..Default::default()
            })
            .show(ui, |ui| self.sidebar(ui));

        let frame = egui::Frame {
            fill: palette.background,
            inner_margin: egui::Margin::symmetric(36, 28),
            ..Default::default()
        };
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            let title = match self.view {
                View::Apps => "Programs",
                View::Filter => "Noise filter and level",
                View::Hotkeys => "Shortcuts",
                View::Settings => "Settings",
            };
            ui.label(RichText::new(title).size(22.0).strong().color(palette.text));
            ui.add_space(GAP_M);

            if let Some(message) = &self.notice {
                ui.label(
                    RichText::new(message)
                        .size(TEXT_SMALL)
                        .color(palette.danger),
                );
                ui.add_space(GAP_S);
            }

            // The status line sits at the bottom; the page gets the rest.
            let status_height = if self.status.is_some() { 26.0 } else { 0.0 };
            let height = (ui.available_height() - status_height).max(80.0);
            ui.allocate_ui(Vec2::new(ui.available_width(), height), |ui| {
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Long lines are hard to read on a wide window; the
                        // program table uses the full width.
                        if self.view != View::Apps {
                            ui.set_max_width(ui.available_width().min(720.0));
                        }
                        match self.view {
                            View::Apps => self.apps_view(ui),
                            View::Filter => self.filter_view(ui),
                            View::Hotkeys => self.hotkeys_view(ui),
                            View::Settings => self.settings_view(ui, &ctx),
                        }
                    });
            });

            if let Some((text, _, error)) = &self.status {
                ui.add_space(GAP_S);
                let colour = if *error {
                    palette.danger
                } else {
                    palette.text_dim
                };
                ui.add(
                    egui::Label::new(RichText::new(text).size(TEXT_SMALL).color(colour)).truncate(),
                );
            }
        });
    }
}

impl App {
    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        ui.horizontal(|ui| {
            if let Some(texture) = &self.logo {
                ui.add(egui::Image::new(texture).fit_to_exact_size(Vec2::splat(26.0)));
            }
            ui.label(
                RichText::new("Tacet")
                    .size(19.0)
                    .strong()
                    .color(palette.text),
            );
        });
        ui.add_space(GAP_L);

        let update_ready = self.parts.updater.available().is_some();
        for (view, icon, label) in [
            (View::Apps, Icon::Mic, "Programs"),
            (View::Filter, Icon::Wave, "Noise filter"),
            (View::Hotkeys, Icon::Keyboard, "Shortcuts"),
            (View::Settings, Icon::Settings, "Settings"),
        ] {
            let dot = view == View::Settings && update_ready;
            if nav_item(ui, icon, label, self.view == view, dot, &palette).clicked() {
                self.view = view;
                self.recording = None;
            }
            ui.add_space(GAP_S);
        }

        // State at a glance, whatever page is open.
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            let muted = self.mic_muted();
            let filter = if self.filter_on() {
                "Noise filter on"
            } else {
                "Noise filter off"
            };
            ui.label(
                RichText::new(filter)
                    .size(TEXT_SMALL)
                    .color(palette.text_dim),
            );
            let recording = self.snapshot.recorders.len();
            let line = match recording {
                0 => "Nothing recording".to_string(),
                1 => "1 program recording".to_string(),
                n => format!("{n} programs recording"),
            };
            ui.label(RichText::new(line).size(TEXT_SMALL).color(palette.text_dim));
            ui.label(
                RichText::new(if muted {
                    "Microphone muted"
                } else {
                    "Microphone on"
                })
                .size(TEXT_SMALL)
                .strong()
                .color(if muted {
                    palette.danger
                } else {
                    palette.accent
                }),
            );
        });
    }

    /// Heading of a group of settings. Brings its own space above, so
    /// callers never add any before it.
    fn section(&self, ui: &mut egui::Ui, title: impl Into<String>) {
        ui.add_space(GAP_L - GAP_M);
        ui.label(
            RichText::new(title.into().to_uppercase())
                .size(TEXT_CAPTION)
                .color(self.palette.text_dim)
                .extra_letter_spacing(0.6),
        );
        ui.add_space(GAP_S);
    }

    /// Explanation under a control, wrapped with room between the lines.
    fn hint(&self, ui: &mut egui::Ui, text: impl Into<String>) {
        ui.add(
            egui::Label::new(
                RichText::new(text.into())
                    .size(TEXT_SMALL)
                    .line_height(Some(HINT_LINE))
                    .color(self.palette.text_dim),
            )
            .wrap(),
        );
    }

    // --- Programs -------------------------------------------------------------

    /// Every program to list: recording ones from the engine, the rest from
    /// the history, active first.
    fn program_rows(&self) -> Vec<ProgramRow> {
        let mut rows: Vec<ProgramRow> = self
            .snapshot
            .recorders
            .iter()
            .map(|recorder| {
                let entry = self.config.apps.get(&recorder.key);
                ProgramRow {
                    key: recorder.key.clone(),
                    label: recorder.label.clone(),
                    icon: recorder.icon.clone(),
                    detail: recorder.detail.clone(),
                    state: if recorder.muted {
                        RowState::Muted
                    } else if recorder.active {
                        RowState::Recording
                    } else {
                        RowState::Open
                    },
                    source: Some(recorder.source.clone()),
                    route: entry.and_then(|e| e.source.clone()),
                    access: entry.map(|e| e.access).unwrap_or_default(),
                    last_used: entry.map(|e| e.last_used).unwrap_or(0),
                    pid: recorder.pid,
                    streams: recorder.streams,
                }
            })
            .collect();
        for (key, entry) in &self.config.apps {
            if rows.iter().any(|row| &row.key == key) {
                continue;
            }
            rows.push(ProgramRow {
                key: key.clone(),
                label: if entry.label.is_empty() {
                    key.clone()
                } else {
                    entry.label.clone()
                },
                icon: entry.icon.clone(),
                detail: entry.detail.clone(),
                state: RowState::Closed,
                source: None,
                route: entry.source.clone(),
                access: entry.access,
                last_used: entry.last_used,
                pid: 0,
                streams: 0,
            });
        }
        rows.sort_by(|a, b| {
            a.state
                .rank()
                .cmp(&b.state.rank())
                .then(b.last_used.cmp(&a.last_used))
                .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
        });
        rows
    }

    fn apps_view(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        self.mic_card(ui);
        ui.add_space(GAP_L);

        let rows = self.program_rows();
        if rows.is_empty() {
            self.hint(
                ui,
                "No program has used the microphone yet. Programs appear here as soon \
                 as they open it.",
            );
            return;
        }

        let mut action = None;
        for row in &rows {
            if let Some(chosen) = self.program_row(ui, row) {
                action = Some((row.key.clone(), row.label.clone(), chosen));
            }
        }
        if let Some((key, label, chosen)) = action {
            self.apply_row_action(&key, &label, chosen);
        }

        ui.add_space(GAP_M);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("More options per program: the … button or a right-click.")
                    .size(TEXT_SMALL)
                    .color(palette.text_dim),
            );
            let history = rows
                .iter()
                .filter(|r| {
                    r.state == RowState::Closed && r.access == Access::Allow && r.route.is_none()
                })
                .count();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if history > 0
                    && chip_button(ui, "Clear history", false, &palette)
                        .on_hover_text(
                            "Forget programs that are not running and have no rule. \
                             They come back when they use the microphone again.",
                        )
                        .clicked()
                {
                    let keep: Vec<String> = self
                        .snapshot
                        .recorders
                        .iter()
                        .map(|r| r.key.clone())
                        .collect();
                    self.config.clear_history(&keep);
                    self.save();
                    self.set_status(format!("{history} programs forgotten"));
                }
            });
        });
    }

    /// One program: icon, name, state, and a switch for its access. The
    /// rest (mute now, microphone, forget) is in the … menu and on a
    /// right-click.
    fn program_row(&mut self, ui: &mut egui::Ui, row: &ProgramRow) -> Option<RowAction> {
        let palette = self.palette;
        let ctx = ui.ctx().clone();
        let texture = row
            .icon
            .clone()
            .and_then(|name| self.icons.get(&ctx, &name).cloned());
        let blocked = row.access == Access::Block;
        let running = row.state != RowState::Closed;
        let mut action = None;

        let (status, colour) = if blocked {
            ("Blocked".to_string(), palette.danger)
        } else {
            match row.state {
                RowState::Recording => ("Recording".to_string(), SUCCESS),
                RowState::Open => ("Microphone open, idle".to_string(), palette.text_dim),
                RowState::Muted => ("Muted".to_string(), WARNING),
                RowState::Closed => (
                    match ago(row.last_used).as_str() {
                        "" => "Not running".to_string(),
                        when => format!("Used {when}"),
                    },
                    palette.text_dim,
                ),
            }
        };

        let inner = row_frame(ui, &palette, |ui| {
            ui.horizontal(|ui| {
                // Icon, or the first letter on a tile.
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(ROW_ICON), Sense::hover());
                match &texture {
                    Some(texture) => {
                        egui::Image::new(texture).paint_at(ui, rect);
                    }
                    None => {
                        ui.painter().rect_filled(rect, 8.0, palette.surface_hover);
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            initial(&row.label),
                            FontId::proportional(16.0),
                            palette.text,
                        );
                    }
                }
                ui.add_space(GAP_S);

                let spacing = ui.spacing().item_spacing.x;
                let name_width =
                    (ui.available_width() - STATUS_WIDTH - CONTROLS_WIDTH - 2.0 * spacing)
                        .max(80.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(name_width, ROW_ICON),
                    Layout::top_down(Align::Min),
                    |ui| {
                        ui.set_width(name_width);
                        ui.spacing_mut().item_spacing.y = 1.0;
                        if row.detail.is_empty() {
                            // One line: centre it on the icon.
                            ui.add_space(GAP_S);
                        }
                        let name_colour = if running {
                            palette.text
                        } else {
                            palette.text.gamma_multiply(0.8)
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(&row.label).size(TEXT_BODY).color(name_colour),
                            )
                            .truncate(),
                        );
                        if !row.detail.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&row.detail)
                                        .size(TEXT_SMALL)
                                        .color(palette.text_dim),
                                )
                                .truncate(),
                            );
                        }
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(STATUS_WIDTH, ROW_ICON),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_width(STATUS_WIDTH);
                        let (dot, _) = ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                        if running || blocked {
                            ui.painter().circle_filled(dot.center(), 4.0, colour);
                        }
                        ui.add(
                            egui::Label::new(RichText::new(&status).size(TEXT_SMALL).color(colour))
                                .truncate(),
                        );
                    },
                );

                ui.allocate_ui_with_layout(
                    Vec2::new(CONTROLS_WIDTH, ROW_ICON),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        ui.set_width(CONTROLS_WIDTH);
                        let more = icon_button(ui, Icon::More, "More options", false, &palette);
                        egui::Popup::menu(&more).show(|ui| {
                            if let Some(chosen) = self.row_menu(ui, row) {
                                action = Some(chosen);
                            }
                        });
                        ui.add_space(GAP_S);
                        let tip = if blocked {
                            "Allow this program to hear the microphone"
                        } else {
                            "Block: the program only receives silence"
                        };
                        if switch(ui, !blocked, &palette).on_hover_text(tip).clicked() {
                            action = Some(RowAction::SetBlocked(!blocked));
                        }
                        ui.label(
                            RichText::new(if blocked { "Blocked" } else { "Allowed" })
                                .size(TEXT_SMALL)
                                .color(if blocked {
                                    palette.danger
                                } else {
                                    palette.text_dim
                                }),
                        );
                    },
                );
            });
        });

        let rect = inner.response.rect;
        ui.painter().hline(
            rect.x_range(),
            rect.bottom(),
            egui::Stroke::new(1.0, palette.border),
        );
        inner.response.context_menu(|ui| {
            if let Some(chosen) = self.row_menu(ui, row) {
                action = Some(chosen);
            }
        });
        action
    }

    /// Contents of a program's menu.
    fn row_menu(&self, ui: &mut egui::Ui, row: &ProgramRow) -> Option<RowAction> {
        let mut action = None;
        let running = row.state != RowState::Closed;
        let blocked = row.access == Access::Block;
        ui.set_min_width(240.0);
        ui.label(RichText::new(&row.label).strong());
        let mut facts = Vec::new();
        if !row.detail.is_empty() {
            facts.push(row.detail.clone());
        }
        if row.pid != 0 {
            facts.push(format!("PID {}", row.pid));
        }
        if row.streams > 1 {
            facts.push(format!("{} streams", row.streams));
        }
        if !facts.is_empty() {
            ui.label(RichText::new(facts.join(" · ")).size(TEXT_SMALL).weak());
        }
        if running && let Some(source) = &row.source {
            ui.label(
                RichText::new(format!("Records from {}", self.source_label(source)))
                    .size(TEXT_SMALL)
                    .weak(),
            );
        }
        ui.separator();

        if running && !blocked {
            let muted = row.state == RowState::Muted;
            if ui
                .button(if muted { "Unmute now" } else { "Mute now" })
                .on_hover_text("Until the program closes the microphone")
                .clicked()
            {
                action = Some(RowAction::Mute(!muted));
                ui.close();
            }
            ui.separator();
        }

        ui.label(
            RichText::new("Microphone for this program")
                .size(TEXT_SMALL)
                .weak(),
        );
        if ui
            .selectable_label(row.route.is_none(), "Default input")
            .clicked()
        {
            action = Some(RowAction::Route(None));
            ui.close();
        }
        for source in audio::selectable_sources(&self.snapshot) {
            let label = self.source_label(&source.name);
            if ui
                .selectable_label(row.route.as_deref() == Some(&source.name), label)
                .clicked()
            {
                action = Some(RowAction::Route(Some(source.name.clone())));
                ui.close();
            }
        }

        if !running {
            ui.separator();
            if ui.button("Forget this program").clicked() {
                action = Some(RowAction::Forget);
                ui.close();
            }
        }
        action
    }

    fn apply_row_action(&mut self, key: &str, label: &str, action: RowAction) {
        match action {
            RowAction::SetBlocked(block) => {
                self.set_access(key, if block { Access::Block } else { Access::Allow });
                if let Some(entry) = self.config.apps.get_mut(key)
                    && entry.label.is_empty()
                {
                    entry.label = label.to_string();
                }
            }
            RowAction::Mute(muted) => self.parts.audio.send(Command::SetAppMuted {
                key: key.to_string(),
                muted,
            }),
            RowAction::Route(route) => self.set_route(key, route),
            RowAction::Forget => {
                self.config.apps.remove(key);
                self.save();
                self.send_rules();
            }
        }
    }

    fn mic_card(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        let muted = self.mic_muted();
        let ptt = self.config.shortcuts.push_to_talk_mode;
        let default = self.snapshot.default_source.clone();
        let default_label = if default.is_empty() {
            "No input".to_string()
        } else {
            self.source_label(&default)
        };
        let mut chosen = None;

        egui::Frame::NONE
            .fill(palette.surface)
            .corner_radius(theme::ROW_CORNER)
            .inner_margin(egui::Margin::same(20))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if big_mic_button(ui, muted, &palette)
                        .on_hover_text(if muted { "Unmute" } else { "Mute" })
                        .clicked()
                    {
                        self.set_mic_muted(!muted);
                    }
                    ui.add_space(GAP_M);
                    ui.vertical(|ui| {
                        let title = if muted {
                            if ptt {
                                "Muted · push-to-talk"
                            } else {
                                "Microphone muted"
                            }
                        } else if self.held == Some(Action::PushToTalk) {
                            "Talking"
                        } else {
                            "Microphone on"
                        };
                        ui.label(RichText::new(title).size(18.0).strong().color(if muted {
                            palette.danger
                        } else {
                            palette.text
                        }));
                        let hint = self.shortcut_hint();
                        ui.label(
                            RichText::new(if hint.is_empty() {
                                "Click the microphone to mute every input".to_string()
                            } else {
                                hint
                            })
                            .size(TEXT_SMALL)
                            .color(palette.text_dim),
                        );
                    });
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        egui::ComboBox::from_id_salt("default-input")
                            .width(260.0)
                            .selected_text(default_label)
                            .show_ui(ui, |ui| {
                                for source in audio::selectable_sources(&self.snapshot) {
                                    let label = self.source_label(&source.name);
                                    if ui.selectable_label(source.name == default, label).clicked()
                                    {
                                        chosen = Some(source.name.clone());
                                    }
                                }
                            });
                        ui.label(
                            RichText::new("Default input")
                                .size(TEXT_SMALL)
                                .color(palette.text_dim),
                        );
                    });
                });
                ui.add_space(GAP_M);
                level_meter(ui, if muted { 0.0 } else { self.peak }, &palette);
            });

        if let Some(name) = chosen {
            self.parts.audio.send(Command::SetDefaultSource(name));
        }
    }

    fn shortcut_hint(&self) -> String {
        let shortcuts = &self.config.shortcuts;
        let mut parts = Vec::new();
        if shortcuts.push_to_talk_mode {
            if shortcuts.push_to_talk.is_empty() {
                parts.push("Push-to-talk has no key yet".to_string());
            } else {
                parts.push(format!("Hold {} to talk", shortcuts.push_to_talk));
            }
        } else if !shortcuts.push_to_mute.is_empty() {
            parts.push(format!("Hold {} to mute", shortcuts.push_to_mute));
        }
        if !shortcuts.toggle_mute.is_empty() {
            parts.push(format!("{} toggles mute", shortcuts.toggle_mute));
        }
        parts.join(" · ")
    }

    // --- Filter ---------------------------------------------------------------

    fn filter_view(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        self.section(ui, "Noise filter");

        let engine = self.config.filter.engine;
        let plugin = filter::plugin_path(engine);
        let busy = self.filter_job.is_some() || self.filter_switch_pending;
        let mut on = self.filter_on() || self.filter_switch_pending;
        ui.add_enabled_ui(!busy && (plugin.is_some() || on), |ui| {
            if ui
                .checkbox(
                    &mut on,
                    RichText::new("Filter the microphone").size(TEXT_BODY),
                )
                .changed()
            {
                self.set_filter(on);
            }
        });
        if busy {
            self.hint(ui, "Starting the filter...");
        } else if plugin.is_none() {
            self.hint(
                ui,
                format!(
                    "{} is not installed. Install {} or pick the other engine.",
                    filter::engine_name(engine),
                    filter::package_hint(engine)
                ),
            );
        } else {
            self.hint(
                ui,
                "Removes background noise, keyboard and fans. Programs on the default \
                 input hear the filtered microphone; the filter only runs while one records.",
            );
        }

        ui.add_space(GAP_M);
        ui.label(
            RichText::new("Engine")
                .size(TEXT_SMALL)
                .color(palette.text_dim),
        );
        ui.horizontal(|ui| {
            for candidate in [FilterEngine::DeepFilter, FilterEngine::Rnnoise] {
                let installed = filter::plugin_path(candidate).is_some();
                let response = ui
                    .add_enabled_ui(installed && !busy, |ui| {
                        chip_button(
                            ui,
                            filter::engine_name(candidate),
                            engine == candidate,
                            &palette,
                        )
                    })
                    .inner;
                let response = if installed {
                    response
                } else {
                    response.on_disabled_hover_text(format!(
                        "Not installed: {}",
                        filter::package_hint(candidate)
                    ))
                };
                if response.clicked() && engine != candidate {
                    self.config.filter.engine = candidate;
                    self.save();
                    if filter::is_installed() {
                        self.reinstall_filter();
                    }
                }
            }
        });

        ui.add_space(GAP_M);
        ui.label(
            RichText::new("Microphone")
                .size(TEXT_SMALL)
                .color(palette.text_dim),
        );
        let microphone = self.filter_microphone().unwrap_or_default();
        let label = if microphone.is_empty() {
            "None".to_string()
        } else {
            self.source_label(&microphone)
        };
        let mut chosen = None;
        egui::ComboBox::from_id_salt("filter-microphone")
            .width(320.0)
            .selected_text(label)
            .show_ui(ui, |ui| {
                for source in self.hardware_sources() {
                    if ui
                        .selectable_label(source.name == microphone, &source.description)
                        .clicked()
                    {
                        chosen = Some(source.name.clone());
                    }
                }
            });
        if let Some(name) = chosen
            && name != self.config.filter.microphone
        {
            self.config.filter.microphone = name;
            self.save();
            if filter::is_installed() {
                self.reinstall_filter();
            }
            self.send_rules();
        }

        ui.add_space(GAP_M);
        let mut changed = false;
        match engine {
            FilterEngine::DeepFilter => {
                let mut value = i32::from(self.config.filter.attenuation_db);
                if self.slider_row(ui, "Noise reduction (dB)", &mut value, (0, 100), "att") {
                    self.config.filter.attenuation_db = value as u8;
                    changed = true;
                }
                self.hint(ui, "How far noise is pushed down. 100 removes it entirely.");
                ui.add_space(GAP_M);
                let mut value = i32::from(self.config.filter.min_threshold_db);
                if self.slider_row(ui, "Speech threshold (dB)", &mut value, (-15, 35), "thr") {
                    self.config.filter.min_threshold_db = value as i8;
                    changed = true;
                }
                self.hint(
                    ui,
                    "Quieter frames count as silence and are not processed. Raise it if \
                     breathing or faint noise still comes through.",
                );
            }
            FilterEngine::Rnnoise => {
                let mut value = i32::from(self.config.filter.vad_threshold);
                if self.slider_row(ui, "Voice threshold (%)", &mut value, (0, 99), "vad") {
                    self.config.filter.vad_threshold = value as u8;
                    changed = true;
                }
                self.hint(
                    ui,
                    "How sure RNNoise must be that you speak before sound passes.",
                );
            }
        }
        if changed {
            self.save();
            self.filter_dirty = Some(Instant::now());
        }

        self.section(ui, "Input level");
        let mut enabled = self.config.level.enabled;
        if ui
            .checkbox(
                &mut enabled,
                RichText::new("Hold the level").size(TEXT_BODY),
            )
            .changed()
        {
            self.config.level.enabled = enabled;
            self.save();
            self.send_rules();
        }
        self.hint(
            ui,
            "Discord, browsers and others lower the microphone with automatic gain \
             control. Tacet puts it back at once.",
        );
        let target = self.level_source();
        ui.add_enabled_ui(enabled, |ui| {
            let mut value = i32::from(self.config.level.percent);
            if self.slider_row(ui, "Level (%)", &mut value, (0, 300), "lvl") {
                self.config.level.percent = value as u16;
                self.save();
                self.send_rules();
            }
        });
        if let Some(target) = target {
            let current = self
                .snapshot
                .source(&target)
                .map(|source| format!(" · now {} %", source.volume))
                .unwrap_or_default();
            self.hint(ui, format!("{}{current}", self.source_label(&target)));
        }
    }

    /// Label, slider and number field. Returns whether the value changed.
    fn slider_row(
        &mut self,
        ui: &mut egui::Ui,
        label: &str,
        value: &mut i32,
        range: (i32, i32),
        id: &str,
    ) -> bool {
        let palette = self.palette;
        ui.label(RichText::new(label).size(TEXT_SMALL).color(palette.text));
        let mut changed = false;
        ui.horizontal(|ui| {
            let width =
                (ui.available_width() - NUMBER_FIELD_WIDTH - ui.spacing().item_spacing.x).max(60.0);
            changed |= ui
                .scope(|ui| {
                    ui.set_width(width);
                    slider(ui, value, range.0, range.1, &palette, ui.is_enabled())
                })
                .inner
                .changed();
            let mut editing = self.editing.take();
            // The field accepts more than the slider shows (up to 400 % level).
            let field_range = if id == "lvl" {
                (0, i32::from(audio::MAX_PERCENT))
            } else {
                range
            };
            if let Some(typed) = number_field(
                ui,
                *value,
                field_range,
                id,
                &mut editing,
                &palette,
                NUMBER_FIELD_WIDTH,
            ) && typed != *value
            {
                *value = typed;
                changed = true;
            }
            self.editing = editing;
        });
        changed
    }

    // --- Shortcuts --------------------------------------------------------------

    fn hotkeys_view(&mut self, ui: &mut egui::Ui) {
        let palette = self.palette;
        self.section(ui, "Mode");
        let ptt = self.config.shortcuts.push_to_talk_mode;
        ui.horizontal(|ui| {
            if chip_button(ui, "Open microphone", !ptt, &palette).clicked() && ptt {
                self.config.shortcuts.push_to_talk_mode = false;
                self.save();
                self.set_mic_muted(false);
            }
            if chip_button(ui, "Push-to-talk", ptt, &palette).clicked() && !ptt {
                self.config.shortcuts.push_to_talk_mode = true;
                self.save();
                self.set_mic_muted(true);
            }
        });
        self.hint(
            ui,
            if ptt {
                "The microphone stays muted for every program until you hold the \
                 push-to-talk key."
            } else {
                "The microphone is on. Push-to-mute silences it while the key is held."
            },
        );

        self.section(ui, "Shortcuts");
        if let Some(problem) = &self.parts.hotkeys.problem {
            ui.label(
                RichText::new(problem)
                    .size(TEXT_SMALL)
                    .color(palette.danger),
            );
        }
        for action in Action::ALL {
            let relevant = match action {
                Action::ToggleMute => true,
                Action::PushToTalk => ptt,
                Action::PushToMute => !ptt,
            };
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(action.label())
                        .size(TEXT_BODY)
                        .color(if relevant {
                            palette.text
                        } else {
                            palette.text_dim
                        }),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let current = self.shortcut(action).to_string();
                    let enabled = self.parts.hotkeys.available();
                    if !current.is_empty()
                        && enabled
                        && icon_button(ui, Icon::Close, "Remove", false, &palette).clicked()
                    {
                        self.shortcut_mut(action).clear();
                        self.register(action, "");
                        self.save();
                    }
                    let recording = self.recording == Some(action);
                    let text = if recording {
                        "Press a key...".to_string()
                    } else if current.is_empty() {
                        "Set".to_string()
                    } else {
                        current
                    };
                    let response = ui
                        .add_enabled_ui(enabled, |ui| chip_button(ui, &text, recording, &palette))
                        .inner;
                    if response.clicked() {
                        self.recording = if recording { None } else { Some(action) };
                    }
                });
            });
            if let Some(problem) = self.shortcut_problems.get(&action) {
                ui.label(
                    RichText::new(problem)
                        .size(TEXT_SMALL)
                        .color(palette.danger),
                );
            }
        }
        ui.add_space(GAP_S);
        self.hint(
            ui,
            "Esc cancels. Shortcuts also appear in System Settings > Keyboard > \
             Shortcuts > Tacet. A key used here no longer reaches other programs, so \
             pick one you do not type with (F13–F24, Pause, a combination).",
        );

        self.section(ui, "Command line");
        self.hint(
            ui,
            "For other desktops or scripts, these control the running Tacet:",
        );
        ui.label(
            RichText::new(
                "tacet --toggle-mute | --mute | --unmute\ntacet --toggle-filter | --level 150",
            )
            .size(TEXT_SMALL)
            .family(egui::FontFamily::Monospace)
            .color(palette.text),
        );
    }

    // --- Settings -------------------------------------------------------------

    fn settings_view(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut changed = false;
        self.section(ui, "Notifications");
        changed |= ui
            .checkbox(
                &mut self.config.settings.notify_new,
                RichText::new("When a program records for the first time").size(TEXT_BODY),
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut self.config.settings.notify_blocked,
                RichText::new("When a blocked program tries to record").size(TEXT_BODY),
            )
            .changed();

        self.section(ui, "Appearance");
        changed |= ui
            .checkbox(
                &mut self.config.settings.oled_black,
                RichText::new("True black").size(TEXT_BODY),
            )
            .changed();
        ui.add_space(GAP_S);
        ui.horizontal(|ui| {
            let current = parse_accent(&self.config.settings.accent);
            for (name, hex) in ACCENT_CHOICES {
                let colour = parse_accent(hex);
                if colour_swatch(ui, colour, colour == current, &self.palette)
                    .on_hover_text(*name)
                    .clicked()
                {
                    self.config.settings.accent = accent_to_hex(colour);
                    changed = true;
                }
            }
        });

        self.section(ui, "System");
        changed |= ui
            .checkbox(
                &mut self.config.settings.close_to_tray,
                RichText::new("Keep running in the tray when the window is closed").size(TEXT_BODY),
            )
            .changed();
        self.hint(
            ui,
            "Blocking, shortcuts and the level lock only work while Tacet runs. \
             Quit from the tray menu.",
        );
        ui.add_space(GAP_S);
        let mut autostart_enabled = self.config.settings.start_at_login;
        if ui
            .checkbox(
                &mut autostart_enabled,
                RichText::new("Start at login").size(TEXT_BODY),
            )
            .changed()
        {
            match autostart::set(autostart_enabled) {
                Ok(()) => {
                    self.config.settings.start_at_login = autostart_enabled;
                    changed = true;
                }
                Err(error) => self.set_error(format!("Autostart: {error}")),
            }
        }

        self.section(ui, "Updates");
        changed |= self.updates(ui, ctx);

        if changed {
            self.refresh_palette(ctx);
            self.save();
        }
    }

    fn updates(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) -> bool {
        let dim = self.palette.text_dim;
        let status = self.parts.updater.status();
        let line = match &status {
            Status::Idle => String::new(),
            Status::Checking => "Checking...".to_string(),
            Status::UpToDate => "Up to date".to_string(),
            Status::Available(release) => format!("Version {} is available", release.version),
            Status::Downloading(received, Some(total)) if *total > 0 => {
                format!("Downloading... {} %", received * 100 / total)
            }
            Status::Downloading(..) => "Downloading...".to_string(),
            Status::Installing => "Installing, Tacet restarts...".to_string(),
            Status::Failed(error) => error.clone(),
        };

        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Version {}", update::CURRENT_VERSION))
                    .size(TEXT_BODY)
                    .color(self.palette.text),
            );
            if !line.is_empty() {
                let colour = match status {
                    Status::Available(_) => self.palette.accent,
                    Status::Failed(_) => self.palette.danger,
                    _ => dim,
                };
                ui.add(
                    egui::Label::new(RichText::new(line).size(TEXT_SMALL).color(colour)).truncate(),
                );
            }
        });

        ui.add_space(GAP_S);
        let busy = matches!(
            status,
            Status::Checking | Status::Downloading(..) | Status::Installing
        );
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        ui.add_enabled_ui(!busy, |ui| match &status {
            Status::Available(release) => {
                let label = format!("Download and install {}", release.version);
                if chip_button(ui, &label, true, &self.palette).clicked() {
                    self.parts.updater.install(release.clone(), wake);
                }
            }
            _ => {
                if chip_button(ui, "Check for updates", false, &self.palette).clicked() {
                    self.parts.updater.check(wake);
                }
            }
        });

        ui.add_space(GAP_S);
        let changed = ui
            .checkbox(
                &mut self.config.settings.check_updates,
                RichText::new("Check automatically once a day").size(TEXT_BODY),
            )
            .changed();
        if changed {
            self.parts
                .updater
                .set_automatic(self.config.settings.check_updates);
        }
        if busy {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        changed
    }
}

/// What the user did with a program row.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RowAction {
    SetBlocked(bool),
    Mute(bool),
    Route(Option<String>),
    Forget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowState {
    Recording,
    /// Holds the microphone, paused.
    Open,
    Muted,
    /// Not running; known from the history.
    Closed,
}

impl RowState {
    fn rank(self) -> u8 {
        match self {
            RowState::Recording => 0,
            RowState::Muted => 1,
            RowState::Open => 2,
            RowState::Closed => 3,
        }
    }
}

struct ProgramRow {
    key: String,
    label: String,
    icon: Option<String>,
    detail: String,
    state: RowState,
    /// Input it records from now, if running.
    source: Option<String>,
    /// Input it is pinned to.
    route: Option<String>,
    access: Access,
    last_used: u64,
    pid: u32,
    streams: usize,
}

/// First letter, for programs without an icon.
fn initial(label: &str) -> String {
    label
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into())
}

/// Frame of one program row. The returned response is the row's own, for
/// the right-click menu. It is registered as the background of the row, so
/// the switch and the … button inside stay on top and get their clicks; a
/// row-sized response added after the contents would swallow them.
fn row_frame<R>(
    ui: &mut egui::Ui,
    palette: &Palette,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> egui::InnerResponse<R> {
    let scope = ui.scope_builder(egui::UiBuilder::new().sense(Sense::click()), |ui| {
        egui::Frame::NONE
            .inner_margin(ROW_MARGIN)
            .show(ui, add_contents)
            .inner
    });
    if scope.response.hovered() {
        ui.painter().rect_filled(
            scope.response.rect,
            theme::ROW_CORNER,
            palette.surface.gamma_multiply(0.5),
        );
    }
    scope
}

fn view_of(tab: Tab) -> View {
    match tab {
        Tab::Programs => View::Apps,
        Tab::Filter => View::Filter,
        Tab::Shortcuts => View::Hotkeys,
        Tab::Settings => View::Settings,
    }
}

/// "5 min ago", "3 h ago", "2 days ago".
fn ago(time: u64) -> String {
    if time == 0 {
        return String::new();
    }
    let seconds = config::now().saturating_sub(time);
    match seconds {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", seconds / 60),
        3600..86_400 => format!("{} h ago", seconds / 3600),
        86_400..172_800 => "yesterday".into(),
        _ => format!("{} days ago", seconds / 86_400),
    }
}

/// Round button with the microphone, filled red while muted.
fn big_mic_button(ui: &mut egui::Ui, muted: bool, palette: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(46.0), Sense::click());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if muted {
            palette
                .danger
                .gamma_multiply(if response.hovered() { 0.35 } else { 0.25 })
        } else {
            palette
                .accent
                .gamma_multiply(if response.hovered() { 0.3 } else { 0.2 })
        };
        let colour = if muted {
            palette.danger
        } else {
            palette.accent
        };
        painter.circle_filled(rect.center(), 23.0, fill);
        painter.circle_stroke(rect.center(), 22.5, egui::Stroke::new(1.0, colour));
        icons::draw(
            painter,
            rect.shrink(4.0),
            if muted { Icon::MicMuted } else { Icon::Mic },
            colour,
            palette.background,
        );
    }
    response
}

/// Horizontal bar of the input level, with a scale suited to speech.
fn level_meter(ui: &mut egui::Ui, peak: f32, palette: &Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0, palette.track);
    // dBFS from -60 to 0, so quiet speech still shows.
    let db = 20.0 * peak.max(1e-6).log10();
    let fraction = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if fraction > 0.0 {
        let mut filled = rect;
        filled.set_width(rect.width() * fraction);
        painter.rect_filled(filled, 3.0, palette.accent);
    }
}

pub fn window_icon() -> Option<egui::IconData> {
    let image = appicon::own_icon(64)?;
    Some(egui::IconData {
        width: image.width() as u32,
        height: image.height() as u32,
        rgba: image.as_raw().to_vec(),
    })
}

/// Whether the X server currently maps the window.
fn window_is_shown(frame: &eframe::Frame) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = frame.window_handle() else {
        return false;
    };
    match handle.as_raw() {
        RawWindowHandle::Xlib(xlib) => placement::is_mapped(xlib.window as u32),
        RawWindowHandle::Xcb(xcb) => placement::is_mapped(xcb.window.get()),
        _ => false,
    }
}

pub fn window_size() -> Vec2 {
    Vec2::new(WINDOW_WIDTH, WINDOW_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_naturally() {
        assert_eq!(ago(0), "");
        let now = config::now();
        assert_eq!(ago(now), "just now");
        assert_eq!(ago(now - 600), "10 min ago");
        assert_eq!(ago(now - 7200), "2 h ago");
        assert_eq!(ago(now - 90_000), "yesterday");
        assert_eq!(ago(now - 3 * 86_400), "3 days ago");
    }
}

#[cfg(test)]
mod click_tests {
    use super::*;

    /// Lay out `build` three times: once to settle, then press and release
    /// the mouse at `at`. Returns whether `build` reported a click.
    fn click(at: egui::Pos2, mut build: impl FnMut(&mut egui::Ui) -> bool) -> bool {
        let ctx = egui::Context::default();
        let mut clicked = false;
        let frames = [
            vec![],
            vec![egui::Event::PointerMoved(at)],
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        ];
        for events in frames {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(800.0, 200.0),
                )),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                clicked |= build(ui);
            });
            output.textures_delta.clear();
        }
        clicked
    }

    #[test]
    fn the_switch_in_a_program_row_takes_clicks() {
        let palette = Palette::new(true, theme::DEFAULT_ACCENT);
        let mut switch_rect = egui::Rect::NOTHING;
        // First pass only to learn where the switch is.
        let _ = click(egui::pos2(-10.0, -10.0), |ui| {
            row_frame(ui, &palette, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(400.0);
                    let response = switch(ui, true, &palette);
                    switch_rect = response.rect;
                });
            });
            false
        });
        assert!(switch_rect.is_positive());
        let clicked = click(switch_rect.center(), |ui| {
            let mut hit = false;
            row_frame(ui, &palette, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(400.0);
                    hit = switch(ui, true, &palette).clicked();
                });
            });
            hit
        });
        assert!(clicked, "a click on the switch must reach it, not the row");
    }

    #[test]
    fn the_more_button_in_a_program_row_takes_clicks() {
        let palette = Palette::new(true, theme::DEFAULT_ACCENT);
        let mut at = egui::Rect::NOTHING;
        let _ = click(egui::pos2(-10.0, -10.0), |ui| {
            row_frame(ui, &palette, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(500.0);
                    at = icon_button(ui, Icon::More, "More", false, &palette).rect;
                });
            });
            false
        });
        let clicked = click(at.center(), |ui| {
            let mut hit = false;
            row_frame(ui, &palette, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(500.0);
                    hit = icon_button(ui, Icon::More, "More", false, &palette).clicked();
                });
            });
            hit
        });
        assert!(clicked);
    }
}
