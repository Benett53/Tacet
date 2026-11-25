//! Noise suppression through PipeWire's filter-chain.
//!
//! Tacet writes one filter-chain file: microphone → LADSPA plugin → a new
//! virtual input "Microphone (noise filter)". PipeWire's `filter-chain`
//! service loads it. The filter's capture side is passive, so the plugin only
//! runs while something records from the filtered input.
//!
//! Strength changes are applied to the running filter with `pw-cli` (no
//! dropout) and written to the file as well, so they survive a restart.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{FilterEngine, NoiseFilter};

/// Name of the filtered input. Programs record from this.
pub const SOURCE_NAME: &str = "tacet_noise";
/// Name of the filter's capture stream, which carries the plugin controls.
pub const INPUT_NAME: &str = "tacet_noise_input";
pub const DESCRIPTION: &str = "Microphone (noise filter)";
const FILE_NAME: &str = "tacet-noise.conf";
const SERVICE: &str = "filter-chain.service";

struct Plugin {
    file: &'static str,
    label: &'static str,
    /// Prefix of the control names in the running graph (`node:control`).
    node: &'static str,
}

fn plugin(engine: FilterEngine) -> Plugin {
    match engine {
        FilterEngine::DeepFilter => Plugin {
            file: "libdeep_filter_ladspa.so",
            label: "deep_filter_mono",
            node: "df",
        },
        FilterEngine::Rnnoise => Plugin {
            file: "librnnoise_ladspa.so",
            label: "noise_suppressor_mono",
            node: "rnnoise",
        },
    }
}

/// The plugin package to install, as most distributions name it.
pub fn package_hint(engine: FilterEngine) -> &'static str {
    match engine {
        FilterEngine::DeepFilter => "deepfilternet-ladspa (DeepFilterNet LADSPA plugin)",
        FilterEngine::Rnnoise => "noise-suppression-for-voice (RNNoise LADSPA plugin)",
    }
}

pub fn engine_name(engine: FilterEngine) -> &'static str {
    match engine {
        FilterEngine::DeepFilter => "DeepFilterNet",
        FilterEngine::Rnnoise => "RNNoise",
    }
}

fn ladspa_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("LADSPA_PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".ladspa"));
    }
    for dir in [
        "/usr/lib/ladspa",
        "/usr/lib64/ladspa",
        "/usr/local/lib/ladspa",
        "/usr/lib/x86_64-linux-gnu/ladspa",
        "/usr/lib/aarch64-linux-gnu/ladspa",
    ] {
        dirs.push(PathBuf::from(dir));
    }
    dirs
}

/// Full path of the plugin for `engine`, if it is installed.
pub fn plugin_path(engine: FilterEngine) -> Option<PathBuf> {
    let file = plugin(engine).file;
    ladspa_dirs()
        .into_iter()
        .map(|dir| dir.join(file))
        .find(|path| path.is_file())
}

pub fn conf_path() -> PathBuf {
    crate::config::config_dir()
        .join("pipewire")
        .join("filter-chain.conf.d")
        .join(FILE_NAME)
}

pub fn is_installed() -> bool {
    conf_path().is_file()
}

/// Quote a string for PipeWire's SPA-JSON.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

fn controls(config: &NoiseFilter) -> Vec<(&'static str, f32)> {
    match config.engine {
        FilterEngine::DeepFilter => vec![
            ("Attenuation Limit (dB)", f32::from(config.attenuation_db)),
            (
                "Min processing threshold (dB)",
                f32::from(config.min_threshold_db),
            ),
            ("Post Filter Beta", 0.02),
        ],
        FilterEngine::Rnnoise => vec![("VAD Threshold (%)", f32::from(config.vad_threshold))],
    }
}

/// The filter-chain file for `config`, reading from `microphone`.
pub fn render(config: &NoiseFilter, plugin_file: &Path) -> String {
    let plugin = plugin(config.engine);
    let controls: String = controls(config)
        .iter()
        .map(|(name, value)| format!("              {} {value}\n", quoted(name)))
        .collect();
    let target = if config.microphone.is_empty() {
        String::new()
    } else {
        format!("        target.object = {}\n", quoted(&config.microphone))
    };
    format!(
        "# Written by Tacet. Changes made here are overwritten; use the app instead.\n\
         # Microphone -> {engine} -> virtual input \"{DESCRIPTION}\".\n\
         context.modules = [\n\
         \x20 {{ name = libpipewire-module-filter-chain\n\
         \x20   args = {{\n\
         \x20     node.description = {description}\n\
         \x20     media.name       = {description}\n\
         \x20     filter.graph = {{\n\
         \x20       nodes = [\n\
         \x20         {{ type = ladspa\n\
         \x20           name = {node}\n\
         \x20           plugin = {plugin_path}\n\
         \x20           label = {label}\n\
         \x20           control = {{\n\
         {controls}\
         \x20           }}\n\
         \x20         }}\n\
         \x20       ]\n\
         \x20     }}\n\
         \x20     audio.rate = 48000\n\
         \x20     audio.position = [ MONO ]\n\
         \x20     capture.props = {{\n\
         \x20       node.name = {INPUT_NAME}\n\
         \x20       node.passive = true\n\
         {target}\
         \x20       stream.dont-remix = true\n\
         \x20     }}\n\
         \x20     playback.props = {{\n\
         \x20       node.name = {SOURCE_NAME}\n\
         \x20       media.class = Audio/Source\n\
         \x20     }}\n\
         \x20   }}\n\
         \x20 }}\n\
         ]\n",
        engine = engine_name(config.engine),
        description = quoted(DESCRIPTION),
        node = plugin.node,
        plugin_path = quoted(&plugin_file.to_string_lossy()),
        label = plugin.label,
    )
}

fn run(program: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let error = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if error.is_empty() {
            format!("{program} failed")
        } else {
            error
        })
    }
}

/// Write the file without touching the running filter.
pub fn write(config: &NoiseFilter) -> Result<(), String> {
    let plugin_file = plugin_path(config.engine).ok_or_else(|| {
        format!(
            "{} is not installed. Install {}.",
            engine_name(config.engine),
            package_hint(config.engine)
        )
    })?;
    let path = conf_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension("conf.tmp");
    std::fs::write(&temporary, render(config, &plugin_file)).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, &path).map_err(|error| error.to_string())
}

/// Write the file and (re)start PipeWire's filter-chain service, which
/// loads it. Blocks for about a second; call it off the UI thread.
pub fn install(config: &NoiseFilter) -> Result<(), String> {
    write(config)?;
    restart_service()
}

fn restart_service() -> Result<(), String> {
    let enabled = run("systemctl", &["--user", "is-enabled", SERVICE])
        .map(|state| state.trim() == "enabled")
        .unwrap_or(false);
    if !enabled {
        run("systemctl", &["--user", "enable", SERVICE])
            .map_err(|error| format!("PipeWire's {SERVICE} is not available: {error}"))?;
    }
    run("systemctl", &["--user", "restart", SERVICE]).map(|_| ())
}

/// Remove the filter. Programs recording from it fall back to the default.
pub fn uninstall() -> Result<(), String> {
    match std::fs::remove_file(conf_path()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.to_string()),
    }
    restart_service()
}

/// Id of the running filter's capture node, from `pw-dump`.
fn input_node_id() -> Result<u64, String> {
    let dump = run("pw-dump", &[])?;
    let objects: serde_json::Value = serde_json::from_str(&dump).map_err(|e| e.to_string())?;
    objects
        .as_array()
        .into_iter()
        .flatten()
        .find(|object| {
            object["type"] == "PipeWire:Interface:Node"
                && object["info"]["props"]["node.name"] == INPUT_NAME
        })
        .and_then(|object| object["id"].as_u64())
        .ok_or_else(|| "the noise filter is not running".to_string())
}

/// SPA-JSON for `pw-cli set-param … Props`.
fn props_param(config: &NoiseFilter) -> String {
    let node = plugin(config.engine).node;
    let params: Vec<String> = controls(config)
        .iter()
        .map(|(name, value)| format!("{} {value:.2}", quoted(&format!("{node}:{name}"))))
        .collect();
    format!("{{ params = [ {} ] }}", params.join(" "))
}

/// Apply the strength settings to the running filter and keep them in the file.
pub fn update_live(config: &NoiseFilter) -> Result<(), String> {
    write(config)?;
    let id = input_node_id()?;
    run(
        "pw-cli",
        &["set-param", &id.to_string(), "Props", &props_param(config)],
    )
    .map(|_| ())
}

/// The microphone a filter file reads from, if it names one. Used to adopt a
/// filter-chain file written by hand before Tacet.
pub fn target_of(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("target.object")?;
        let rest = rest.trim_start().strip_prefix('=')?.trim();
        let rest = rest.strip_prefix('"')?;
        Some(rest.split('"').next()?.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_names_the_microphone_and_plugin() {
        let config = NoiseFilter {
            microphone: "alsa_input.usb-Headset.mono-fallback".into(),
            attenuation_db: 40,
            ..Default::default()
        };
        let text = render(
            &config,
            Path::new("/usr/lib/ladspa/libdeep_filter_ladspa.so"),
        );
        assert!(text.contains("target.object = \"alsa_input.usb-Headset.mono-fallback\""));
        assert!(text.contains("plugin = \"/usr/lib/ladspa/libdeep_filter_ladspa.so\""));
        assert!(text.contains("label = deep_filter_mono"));
        assert!(text.contains("\"Attenuation Limit (dB)\" 40"));
        assert!(text.contains(&format!("node.name = {SOURCE_NAME}")));
        assert!(text.contains("node.passive = true"));
        assert_eq!(
            target_of(&text).as_deref(),
            Some("alsa_input.usb-Headset.mono-fallback")
        );
    }

    #[test]
    fn without_a_microphone_the_default_is_used() {
        let text = render(&NoiseFilter::default(), Path::new("/x.so"));
        assert!(!text.contains("target.object"));
    }

    #[test]
    fn rnnoise_uses_its_own_controls() {
        let config = NoiseFilter {
            engine: FilterEngine::Rnnoise,
            vad_threshold: 85,
            ..Default::default()
        };
        assert!(render(&config, Path::new("/x.so")).contains("\"VAD Threshold (%)\" 85"));
        assert_eq!(
            props_param(&config),
            "{ params = [ \"rnnoise:VAD Threshold (%)\" 85.00 ] }"
        );
    }

    #[test]
    fn live_parameters_carry_the_node_prefix() {
        let param = props_param(&NoiseFilter::default());
        assert!(param.starts_with("{ params = [ \"df:Attenuation Limit (dB)\" 100.00"));
    }

    #[test]
    fn an_existing_hand_written_file_is_understood() {
        let text = "capture.props = {\n  target.object = \"alsa_input.x\"\n}";
        assert_eq!(target_of(text).as_deref(), Some("alsa_input.x"));
    }
}
