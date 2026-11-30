//! Which program a recording stream belongs to, named the way a task
//! manager would: the name and icon of its desktop entry or Steam game,
//! not the executable.
//!
//! Order of evidence:
//! 1. `SteamAppId` in the process environment: a Steam game (Proton or
//!    native). Named from its app manifest, icon from Steam's library cache.
//! 2. The systemd scope the desktop started the process in
//!    (`app-<desktop id>-….scope`), which is how KDE's task manager groups
//!    windows. Only trusted for Flatpak scopes or when the entry matches the
//!    program, because a program started from a terminal lives in the
//!    terminal's scope.
//! 3. A desktop entry whose id, `Exec`, `StartupWMClass` or name matches the
//!    executable or the application name the stream reports.
//! 4. The application name, tidied up.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Executables that host other programs; their name says nothing.
const HOST_BINARIES: &[&str] = &[
    "electron",
    "java",
    "node",
    "python",
    "python3",
    "mono",
    "wine",
    "wine64",
    "wine-preloader",
    "wine64-preloader",
    "wineserver",
    "bwrap",
    "flatpak-spawn",
];

/// How long the list of desktop entries is reused before it is read again.
const DESKTOP_REFRESH: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Stable key for rules and history.
    pub key: String,
    pub label: String,
    /// Icon theme name or absolute file path.
    pub icon: Option<String>,
    /// Secondary line: executable, "Steam game", …
    pub detail: String,
}

/// What a stream says about itself.
#[derive(Debug, Clone, Default)]
pub struct StreamFacts<'a> {
    pub pid: u32,
    pub binary: Option<&'a str>,
    pub application: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub node: Option<&'a str>,
}

#[derive(Debug, Clone)]
struct DesktopEntry {
    /// File name without `.desktop`, lower case.
    id: String,
    name: String,
    icon: Option<String>,
    exec: String,
    wm_class: String,
}

impl DesktopEntry {
    /// Whether this entry describes the program called `name`.
    fn matches(&self, name: &str) -> bool {
        let name = name.to_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        if name.is_empty() {
            return false;
        }
        self.id == name
            || self.id.rsplit('.').next() == Some(name)
            || self.exec == name
            || self.wm_class == name
            || self.name.to_lowercase() == name
    }
}

pub struct Resolver {
    desktop: Vec<DesktopEntry>,
    desktop_read: Option<Instant>,
    by_pid: HashMap<u32, Identity>,
    steam: HashMap<u32, Option<(String, Option<String>)>>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self::new()
    }
}

impl Resolver {
    pub fn new() -> Self {
        Self {
            desktop: Vec::new(),
            desktop_read: None,
            by_pid: HashMap::new(),
            steam: HashMap::new(),
        }
    }

    fn entries(&mut self) -> &[DesktopEntry] {
        if self
            .desktop_read
            .is_none_or(|at| at.elapsed() > DESKTOP_REFRESH)
        {
            self.desktop = read_desktop_entries(&data_dirs());
            self.desktop_read = Some(Instant::now());
        }
        &self.desktop
    }

    pub fn resolve(&mut self, facts: &StreamFacts) -> Option<Identity> {
        if facts.pid != 0
            && let Some(known) = self.by_pid.get(&facts.pid)
        {
            return Some(known.clone());
        }
        let mut identity = self.resolve_uncached(facts)?;
        // A detail line that only repeats the name adds nothing.
        if identity.detail.to_lowercase() == identity.label.to_lowercase() {
            identity.detail.clear();
        }
        if facts.pid != 0 {
            if self.by_pid.len() > 512 {
                self.by_pid.clear();
            }
            self.by_pid.insert(facts.pid, identity.clone());
        }
        Some(identity)
    }

    fn resolve_uncached(&mut self, facts: &StreamFacts) -> Option<Identity> {
        let binary = facts
            .binary
            .map(|b| b.strip_suffix(" (deleted)").unwrap_or(b).to_string())
            .filter(|b| !b.is_empty());
        let application = facts.application.map(clean_application_name);
        // A host binary (`wine64-preloader`, `electron`) says less than the
        // name the program gives itself.
        let detail = binary
            .clone()
            .filter(|b| !is_host(b))
            .or_else(|| application.clone())
            .or_else(|| binary.clone())
            .unwrap_or_default();

        if facts.pid != 0 {
            let is_steam_client = binary
                .as_deref()
                .is_some_and(|b| b.to_lowercase().starts_with("steam"));
            if !is_steam_client && let Some(app_id) = steam_app_id(facts.pid) {
                let (name, icon) = self
                    .steam
                    .entry(app_id)
                    .or_insert_with(|| steam_game(app_id))
                    .clone()
                    .unwrap_or_else(|| (format!("Steam game {app_id}"), None));
                let detail = if detail.is_empty() || detail.eq_ignore_ascii_case(&name) {
                    "Steam game".to_string()
                } else {
                    format!("Steam game · {detail}")
                };
                return Some(Identity {
                    key: format!("steam:{app_id}"),
                    label: name,
                    icon: icon.or_else(|| Some("steam".into())),
                    detail,
                });
            }

            if let Some((scope_id, flatpak)) = scope_app_id(facts.pid) {
                let candidates = [binary.as_deref(), application.as_deref()];
                let found = self.entries().iter().find(|entry| {
                    scope_id_matches(&entry.id, &scope_id)
                        && (flatpak || candidates.iter().flatten().any(|c| entry.matches(c)))
                });
                if let Some(entry) = found {
                    return Some(from_entry(entry, detail));
                }
            }
        }

        let candidates: Vec<&str> = [
            binary.as_deref().filter(|b| !is_host(b)),
            application.as_deref(),
            facts.icon,
        ]
        .into_iter()
        .flatten()
        .collect();
        for candidate in &candidates {
            if let Some(entry) = self.entries().iter().find(|e| e.matches(candidate)) {
                return Some(from_entry(entry, detail));
            }
        }

        let key = stream_key(binary.as_deref(), application.as_deref(), facts.node)?;
        Some(Identity {
            label: tidy_label(application.as_deref(), &key),
            icon: facts.icon.map(str::to_string).or_else(|| Some(key.clone())),
            key,
            detail,
        })
    }
}

fn from_entry(entry: &DesktopEntry, detail: String) -> Identity {
    Identity {
        key: entry.id.clone(),
        label: entry.name.clone(),
        icon: entry.icon.clone(),
        detail,
    }
}

fn is_host(binary: &str) -> bool {
    HOST_BINARIES.contains(&binary.to_lowercase().as_str())
}

/// `ALSA plug-in [sober]` → `sober`; other names unchanged.
fn clean_application_name(name: &str) -> String {
    let name = name.trim();
    if let Some(inner) = name
        .strip_prefix("ALSA plug-in [")
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inner.to_string();
    }
    name.to_string()
}

/// Key for a program no desktop entry describes: the executable where it
/// identifies the program, else the application or node name. Numbers that
/// change with every start (`…-capture-186-114`) are dropped.
pub fn stream_key(
    binary: Option<&str>,
    application: Option<&str>,
    node: Option<&str>,
) -> Option<String> {
    let binary = binary
        .map(|b| b.strip_suffix(" (deleted)").unwrap_or(b))
        .map(str::to_lowercase)
        .filter(|b| !b.is_empty() && !is_host(b));
    let key = binary
        .or_else(|| application.map(str::to_lowercase))
        .or_else(|| node.map(str::to_lowercase))?;
    let mut key = key
        .strip_suffix("-bin")
        .or_else(|| key.strip_suffix(".bin"))
        .unwrap_or(&key)
        .to_string();
    while let Some((head, tail)) = key.rsplit_once('-') {
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            key = head.to_string();
        } else {
            break;
        }
    }
    (!key.is_empty()).then_some(key)
}

/// `vesktop` → `Vesktop`, `gmod_win64.exe` → `Gmod Win64`.
fn tidy_label(application: Option<&str>, key: &str) -> String {
    match application.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) if name.chars().any(char::is_uppercase) && !name.ends_with(".exe") => {
            name.to_string()
        }
        Some(name) => capitalise(name),
        None => capitalise(key),
    }
}

fn capitalise(name: &str) -> String {
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    let stem = stem.replace(['_', '-'], " ");
    let mut label = String::with_capacity(stem.len());
    let mut upper = true;
    for ch in stem.chars() {
        if ch == ' ' {
            upper = true;
            label.push(ch);
        } else if upper {
            label.extend(ch.to_uppercase());
            upper = false;
        } else {
            label.push(ch);
        }
    }
    label
}

// --- Process information -----------------------------------------------------

fn steam_app_id(pid: u32) -> Option<u32> {
    let environ = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    parse_steam_app_id(&environ)
}

fn parse_steam_app_id(environ: &[u8]) -> Option<u32> {
    let mut game = None;
    for entry in environ.split(|&b| b == 0) {
        let Ok(text) = std::str::from_utf8(entry) else {
            continue;
        };
        if let Some(value) = text.strip_prefix("SteamAppId=") {
            return value.parse().ok().filter(|id| *id != 0);
        }
        if let Some(value) = text.strip_prefix("SteamGameId=") {
            game = value.parse().ok().filter(|id: &u32| *id != 0);
        }
    }
    game
}

/// Application id from the process's systemd scope, and whether Flatpak
/// started it.
fn scope_app_id(pid: u32) -> Option<(String, bool)> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    parse_scope(&text)
}

fn parse_scope(cgroup: &str) -> Option<(String, bool)> {
    let path = cgroup.lines().find_map(|line| line.strip_prefix("0::"))?;
    let unit = path.rsplit('/').find(|part| part.starts_with("app-"))?;
    let unit = unit.strip_prefix("app-")?;
    let unit = unit
        .strip_suffix(".scope")
        .or_else(|| unit.strip_suffix(".service"))
        .unwrap_or(unit);
    // `<id>@<random>` (services) or `<id>-<random>` (scopes).
    let unit = match unit.split_once('@') {
        Some((id, _)) => id,
        None => match unit.rsplit_once('-') {
            Some((id, random)) if random.chars().all(|c| c.is_ascii_hexdigit()) => id,
            _ => unit,
        },
    };
    let (unit, flatpak) = match unit.strip_prefix("flatpak-") {
        Some(id) => (id, true),
        None => (unit, false),
    };
    (!unit.is_empty()).then(|| (unit.to_lowercase(), flatpak))
}

/// Scope ids may carry a launcher prefix (`app-gnome-firefox-…`).
fn scope_id_matches(entry_id: &str, scope_id: &str) -> bool {
    entry_id == scope_id
        || scope_id
            .split_once('-')
            .is_some_and(|(_, rest)| rest == entry_id)
}

// --- Desktop entries -----------------------------------------------------------

pub fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) => dirs.push(PathBuf::from(dir)),
        None => dirs.extend(home.as_ref().map(|h| h.join(".local/share"))),
    }
    let system = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').map(PathBuf::from));
    dirs.extend(home.map(|h| h.join(".local/share/flatpak/exports/share")));
    dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

fn read_desktop_entries(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let mut entries: Vec<DesktopEntry> = Vec::new();
    for dir in dirs {
        let Ok(files) = std::fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "desktop") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let id = path
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            // The first directory wins, as for the desktop itself.
            if entries.iter().any(|entry| entry.id == id) {
                continue;
            }
            if let Some(entry) = parse_desktop(&id, &text) {
                entries.push(entry);
            }
        }
    }
    entries
}

fn parse_desktop(id: &str, text: &str) -> Option<DesktopEntry> {
    if desktop_value(text, "Type").as_deref() != Some("Application") {
        return None;
    }
    let name = desktop_value(text, "Name")?;
    let exec = desktop_value(text, "Exec").unwrap_or_default();
    // `env FOO=1 flatpak run …` and the like: the first word that is not
    // `env` or an assignment.
    let exec = exec
        .split_whitespace()
        .find(|word| *word != "env" && !word.contains('='))
        .and_then(|cmd| cmd.rsplit('/').next())
        .unwrap_or_default()
        .to_lowercase();
    Some(DesktopEntry {
        id: id.to_string(),
        name,
        icon: desktop_value(text, "Icon"),
        exec,
        wm_class: desktop_value(text, "StartupWMClass")
            .unwrap_or_default()
            .to_lowercase(),
    })
}

/// A key from the `[Desktop Entry]` group.
pub fn desktop_value(text: &str, key: &str) -> Option<String> {
    let mut in_main = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_main = line == "[Desktop Entry]";
            continue;
        }
        if in_main
            && let Some(value) = line
                .strip_prefix(key)
                .and_then(|rest| rest.trim_start().strip_prefix('='))
        {
            let value = value.trim();
            return (!value.is_empty()).then(|| value.to_string());
        }
    }
    None
}

// --- Steam ---------------------------------------------------------------------

fn steam_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    [
        ".local/share/Steam",
        ".steam/steam",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    ]
    .iter()
    .map(|relative| home.join(relative))
    .filter(|path| path.join("steamapps").is_dir())
    .collect()
}

/// Library folders listed in `libraryfolders.vdf`, plus the root itself.
fn steam_libraries(root: &Path) -> Vec<PathBuf> {
    let mut libraries = vec![root.to_path_buf()];
    if let Ok(text) = std::fs::read_to_string(root.join("steamapps/libraryfolders.vdf")) {
        for line in text.lines() {
            if let Some(path) = vdf_value(line, "path") {
                libraries.push(PathBuf::from(path));
            }
        }
    }
    libraries
}

/// `"key"   "value"` on one line of a VDF file.
fn vdf_value(line: &str, key: &str) -> Option<String> {
    let mut parts = line.split('"').map(str::trim).filter(|p| !p.is_empty());
    (parts.next()? == key).then(|| parts.next().map(str::to_string))?
}

/// Name and icon of a Steam game.
fn steam_game(app_id: u32) -> Option<(String, Option<String>)> {
    for root in steam_roots() {
        let name = steam_libraries(&root).iter().find_map(|library| {
            let manifest = library.join(format!("steamapps/appmanifest_{app_id}.acf"));
            let text = std::fs::read_to_string(manifest).ok()?;
            text.lines().find_map(|line| vdf_value(line, "name"))
        });
        if let Some(name) = name {
            return Some((name, steam_icon(&root, app_id)));
        }
    }
    None
}

/// Steam's own small icon for a game: the 40-character hash file in the
/// library cache, or the older `<id>_icon.jpg`.
fn steam_icon(root: &Path, app_id: u32) -> Option<String> {
    let cache = root.join("appcache/librarycache");
    let in_folder = std::fs::read_dir(cache.join(app_id.to_string()))
        .ok()
        .and_then(|files| {
            files.flatten().map(|f| f.path()).find(|path| {
                path.extension().is_some_and(|ext| ext == "jpg")
                    && path.file_stem().is_some_and(|stem| {
                        stem.len() == 40
                            && stem
                                .to_string_lossy()
                                .chars()
                                .all(|c| c.is_ascii_hexdigit())
                    })
            })
        });
    in_folder
        .or_else(|| {
            let old = cache.join(format!("{app_id}_icon.jpg"));
            old.is_file().then_some(old)
        })
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_ids_come_from_the_environment() {
        let env = b"HOME=/x\0SteamGameId=12\0SteamAppId=4000\0";
        assert_eq!(parse_steam_app_id(env), Some(4000));
        assert_eq!(parse_steam_app_id(b"SteamAppId=0\0"), None);
        assert_eq!(parse_steam_app_id(b"SteamGameId=730\0"), Some(730));
        assert_eq!(parse_steam_app_id(b"PATH=/bin\0"), None);
    }

    #[test]
    fn scopes_name_the_application() {
        let line = |unit: &str| {
            format!("0::/user.slice/user-1000.slice/user@1000.service/app.slice/{unit}")
        };
        assert_eq!(
            parse_scope(&line("app-vesktop-1708.scope")),
            Some(("vesktop".into(), false))
        );
        assert_eq!(
            parse_scope(&line("app-steam@a6aeaefe8ba1481bba187d95c9d17e0c.service")),
            Some(("steam".into(), false))
        );
        assert_eq!(
            parse_scope(&line("app-flatpak-org.vinegarhq.Sober-91234.scope")),
            Some(("org.vinegarhq.sober".into(), true))
        );
        assert_eq!(
            parse_scope(&line("app-org.kde.konsole@4f2.service")),
            Some(("org.kde.konsole".into(), false))
        );
        assert_eq!(parse_scope("0::/system.slice/foo.service"), None);
    }

    #[test]
    fn launcher_prefixes_are_ignored() {
        assert!(scope_id_matches("firefox", "gnome-firefox"));
        assert!(scope_id_matches("vesktop", "vesktop"));
        assert!(!scope_id_matches("vesktop", "konsole"));
    }

    #[test]
    fn changing_numbers_do_not_make_new_programs() {
        assert_eq!(
            stream_key(None, None, Some("venmic-loopback-capture-186-114")).as_deref(),
            Some("venmic-loopback-capture")
        );
        assert_eq!(
            stream_key(Some("electron"), Some("vesktop"), None).as_deref(),
            Some("vesktop")
        );
        assert_eq!(
            stream_key(Some("zen-bin (deleted)"), Some("Zen"), None).as_deref(),
            Some("zen")
        );
    }

    #[test]
    fn labels_are_readable() {
        assert_eq!(tidy_label(Some("vesktop"), "vesktop"), "Vesktop");
        assert_eq!(tidy_label(Some("OBS"), "obs"), "OBS");
        assert_eq!(tidy_label(Some("gmod_win64.exe"), "x"), "Gmod Win64");
        assert_eq!(clean_application_name("ALSA plug-in [sober]"), "sober");
    }

    #[test]
    fn desktop_entries_match_their_program() {
        let text = "[Desktop Entry]\nType=Application\nName=Sober\nIcon=org.vinegarhq.Sober\n\
                    Exec=/usr/bin/flatpak run --branch=master org.vinegarhq.Sober\n";
        let entry = parse_desktop("org.vinegarhq.sober", text).unwrap();
        assert!(entry.matches("sober"));
        assert!(!entry.matches("steam"));
        let text = "[Desktop Entry]\nType=Application\nName=Vesktop\nExec=env A=1 vesktop %U\n";
        let entry = parse_desktop("dev.vencord.vesktop", text).unwrap();
        assert_eq!(entry.exec, "vesktop");
        assert!(entry.matches("Vesktop"));
        assert!(parse_desktop("x", "[Desktop Entry]\nType=Link\nName=X\n").is_none());
    }

    #[test]
    fn vdf_lines_are_read() {
        assert_eq!(
            vdf_value("\t\t\"name\"\t\t\"Garry's Mod\"", "name").as_deref(),
            Some("Garry's Mod")
        );
        assert_eq!(
            vdf_value("\"path\" \"/a b\"", "path").as_deref(),
            Some("/a b")
        );
        assert_eq!(vdf_value("\"other\" \"x\"", "name"), None);
    }
}
