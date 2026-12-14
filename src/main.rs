//! Tacet — a gate between the microphone and the programs that record it.
//!
//! Lives in the tray. The window is created hidden and shown on demand.

use tacet::config::Config;
use tacet::{audio, autostart, config, hotkeys, instance, notify, tray, ui, update};

const HELP: &str = "\
Tacet — see and control which programs use the microphone.

Usage: tacet [option]

  --show [page]    open the window, optionally on a page:
                   programs, filter, shortcuts or settings
  --background     start in the tray without opening the window
  --mute           mute the microphone
  --unmute         unmute the microphone
  --toggle-mute    toggle mute
  --toggle-filter  switch the noise filter on or off
  --level <0-400>  hold the input level at this percent
  --quit           quit the running copy
  --release        unmute programs still muted after a crash (Tacet not running)
  --version        print the version

Without an option Tacet opens its window. The control options talk to the
running copy; bind them to keys on desktops without KDE's shortcut service.
";

fn renderer_options() -> egui_wgpu::WgpuConfiguration {
    use egui_wgpu::wgpu;

    let mut configuration = egui_wgpu::WgpuConfiguration {
        surface: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        ..Default::default()
    };
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut configuration.wgpu_setup {
        // `WGPU_BACKEND=gl` forces OpenGL, e.g. for a broken Vulkan driver.
        setup.instance_descriptor.backends =
            wgpu::Backends::from_env().unwrap_or(wgpu::Backends::VULKAN | wgpu::Backends::GL);
        // An integrated GPU is plenty and does not wake a discrete card.
        setup.power_preference = wgpu::PowerPreference::LowPower;
    }
    configuration
}

/// The window runs through XWayland even in a Wayland session: Tacet keeps
/// running in the tray with its window hidden, and winit cannot hide a
/// Wayland window.
fn event_loop_builder() -> Option<eframe::EventLoopBuilderHook> {
    use winit::platform::x11::EventLoopBuilderExtX11;

    Some(Box::new(|builder| {
        builder.with_x11();
    }))
}

/// Handle the control options. Returns `Some(exit code)` when done.
fn command_line() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(String::as_str)?;
    let request = match first {
        "--help" | "-h" => {
            print!("{HELP}");
            return Some(0);
        }
        "--version" => {
            println!("tacet {}", env!("CARGO_PKG_VERSION"));
            return Some(0);
        }
        "--release" => return Some(release()),
        "--quit" => "quit".to_string(),
        "--mute" => "mute".to_string(),
        "--unmute" => "unmute".to_string(),
        "--toggle-mute" => "toggle-mute".to_string(),
        "--toggle-filter" => "toggle-filter".to_string(),
        "--level" => {
            let Some(percent) = args.get(1).and_then(|value| value.parse::<u16>().ok()) else {
                eprintln!("tacet: --level needs a number from 0 to 400");
                return Some(2);
            };
            format!("level {}", percent.min(audio::MAX_PERCENT))
        }
        _ => return None,
    };
    if instance::request(&request) {
        Some(0)
    } else {
        // `--quit` without a running copy is not an error: nothing to quit.
        if request == "quit" {
            return Some(0);
        }
        eprintln!("tacet: Tacet is not running");
        Some(1)
    }
}

/// Start the audio engine with no rules and stop it again: that gives back
/// every mute noted by an earlier run.
fn release() -> i32 {
    let Some(_instance) = instance::acquire() else {
        eprintln!("tacet: Tacet is running; quit it instead");
        return 1;
    };
    let muted = config::muted_path(&config::config_path());
    let audio = audio::spawn(muted, || {});
    audio.send(audio::Command::Rules(audio::Rules::default()));
    drop(audio);
    0
}

/// Logging out, shutting down and Ctrl+C quit like the tray menu does, so no
/// program is left muted.
fn stop_cleanly_on_signals() {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

    let Ok(mut signals) = signal_hook::iterator::Signals::new([SIGHUP, SIGINT, SIGTERM]) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("tacet-signals".into())
        .spawn(move || {
            for _ in signals.forever() {
                tray::notify(tray::TrayMessage::Quit);
            }
        });
}

fn main() -> eframe::Result<()> {
    // Overlays such as MangoHud hook every Vulkan application when enabled
    // globally; over a tray window they are noise and keep it redrawing.
    // SAFETY: nothing else runs yet, so no other thread reads the environment.
    unsafe {
        std::env::set_var("DISABLE_MANGOHUD", "1");
        std::env::set_var("DISABLE_VKBASALT", "1");
    }

    if let Some(code) = command_line() {
        std::process::exit(code);
    }

    let args: Vec<String> = std::env::args().collect();
    let show_on_start = !args.iter().any(|argument| argument == "--background");
    let tab = args
        .iter()
        .position(|argument| argument == "--show")
        .and_then(|at| args.get(at + 1))
        .filter(|name| tray::Tab::parse(name).is_some())
        .cloned();
    // Started by an update: the previous copy still holds the instance slot
    // for a moment.
    let updated = std::env::args().any(|argument| argument == "--updated");

    let mut instance = instance::acquire();
    for _ in 0..50 {
        if instance.is_some() || !updated {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        instance = instance::acquire();
    }
    let Some(_instance) = instance else {
        // Started again from the menu: bring the running copy's window up.
        if show_on_start {
            instance::signal_existing(tab.as_deref());
        }
        return Ok(());
    };

    let config_path = config::config_path();
    let mut loaded = Config::load(&config_path);
    if loaded.migrate() {
        let _ = loaded.save(&config_path);
    }
    autostart::repair();
    loaded.settings.start_at_login = autostart::is_enabled();

    stop_cleanly_on_signals();

    let size = ui::window_size();
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size(size)
        // eframe shows the window once after its first frame no matter what;
        // it starts far off-screen so that forced show is never seen when
        // Tacet starts in the background. The first real show centres it.
        .with_position(ui::OFFSCREEN)
        .with_min_inner_size(egui::vec2(ui::MIN_WIDTH, ui::MIN_HEIGHT))
        .with_visible(false)
        .with_title("Tacet")
        .with_app_id("tacet");
    if let Some(icon) = ui::window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let muted_path = config::muted_path(&config_path);
    let options = eframe::NativeOptions {
        viewport,
        run_and_return: false,
        event_loop_builder: event_loop_builder(),
        wgpu_options: renderer_options(),
        ..Default::default()
    };

    let result = eframe::run_native(
        "Tacet",
        options,
        Box::new(move |cc| {
            let waker = |ctx: &egui::Context| {
                let ctx = ctx.clone();
                move || ctx.request_repaint()
            };
            let audio = audio::spawn(muted_path, waker(&cc.egui_ctx));
            let (tray, tray_messages) = tray::spawn(waker(&cc.egui_ctx));
            let (hotkeys, hotkey_events) = hotkeys::Hotkeys::start(waker(&cc.egui_ctx));
            let (notifier, block_requests) = notify::Notifier::start(waker(&cc.egui_ctx));
            let updater = update::Updater::new(
                loaded.settings.check_updates,
                loaded.settings.last_update_check,
                waker(&cc.egui_ctx),
            );

            let mut app = ui::App::new(
                cc,
                ui::Parts {
                    audio,
                    tray,
                    tray_messages,
                    hotkeys,
                    hotkey_events,
                    notifier,
                    block_requests,
                    updater,
                },
                loaded,
                config_path,
            );
            if show_on_start || updated {
                app.request_show(tab.as_deref().and_then(tray::Tab::parse));
            }
            Ok(Box::new(app))
        }),
    );

    if let Err(error) = &result {
        eprintln!("tacet: {error}");
    }
    result
}
