//! User configuration and recovery state.
//!
//! - config.json is user-editable; state.json is tool-owned so hand-editing
//!   the config can never destroy a restore point.
//! - Writes are atomic (temp file + rename) so a crash mid-write can never
//!   leave a truncated file behind.
//! - Unreadable files are preserved; invalid reloads and unsafe mutations
//!   are rejected.
//! - Paths: `~/.config/Multi-Deck/config.json` and
//!   `~/.local/share/Multi-Deck/`.
//!
//! Deep merging JSON preserves keys written by other versions.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use serde_json::{json, Map, Value};

use crate::log;

/// Paths are resolved lazily so tests can point XDG_CONFIG_HOME /
/// XDG_DATA_HOME at a temp dir before the first access.
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
}

fn paths() -> &'static Paths {
    static PATHS: OnceLock<Paths> = OnceLock::new();
    PATHS.get_or_init(|| {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        Paths {
            config_dir: config_home.join("Multi-Deck"),
            data_dir: data_home.join("Multi-Deck"),
        }
    })
}

pub fn config_file() -> PathBuf {
    paths().config_dir.join("config.json")
}

pub fn state_file() -> PathBuf {
    paths().data_dir.join("state.json")
}

/// `$XDG_DATA_HOME/Multi-Deck/` — lock file, logs, state.json.
pub fn paths_data_dir() -> PathBuf {
    paths().data_dir.clone()
}

/// Default settings for new installations. Saved profile lists take precedence.
pub fn default_config() -> Value {
    json!({
        "version": 1,
        "language": "auto", // "auto", "en" or "fr"
        "enabled": true,
        // Stable key ("HwId#Serial") of the display whose apparent size is the
        // target. Empty means "pick the lowest-density enabled display".
        "referenceMonitor": "",
        // Emergency stop. Disables every correction.
        "panicHotkey": "ctrl+alt+shift+d",
        "logLevel": "Info",
        "logRetentionDays": 7,
        // Keyed by Monitor.stable_key.
        "monitors": {},
        "scaling": {
            // "off": never touch output scales; "once": apply at startup;
            // "watch": re-apply on hotplug/topology change.
            "mode": "off",
            // Master switch for the kscreen-doctor per-output scale path.
            "applyPerOutputScale": true,
        },
        "windowScaling": {
            // Geometry correction for app windows when compositor scaling
            // is off; only the X11 allow-list when scaling is enabled.
            "enabled": true,
            // Keep the user's size unless the destination work area is smaller.
            // Independent of application zoom and compositor scaling.
            "fitOnly": false,
            // Opt-in list of X11 app ids (resourceClass / desktopFileName,
            // lowercase) whose windows the KWin script resizes on output
            // changes. Distinct from excludedProcesses below: that one is a
            // hard veto ("never touch these"), this one is the allow-list
            // ("only touch these"). excludedProcesses always wins — so steam
            // ships in both lists, and correcting it requires removing it
            // from the veto.
            "x11CorrectionProcesses": ["steam", "steamwebhelper"],
            "excludedProcesses": [
                "steam", "steamwebhelper", "gameoverlayui",
                "cs2", "hl2", "gmod",
            ],
            "skipMaximized": true,
            "skipFullscreen": true,
            "settleDelayMs": 150,
            "showDragPreview": true,
            "minWindowSize": 120,
        },
        "zoom": {
            "enabled": true,
            "cooldownMs": 1500,
            "keyDelayMs": 35,
            // When per-output compositor scaling is in effect (scaling.mode
            // set), window geometry AND content density are already
            // equalized, so the keystroke zoom would double-correct and is
            // suppressed. Set this to true only if you run with scaling.mode
            // "off" and want the keystroke compensation regardless.
            "evenWhenScaled": false,
            "profiles": [
                {
                    "name": "Chromium and Electron",
                    // One ladder covers the whole family. 75% is a native stop,
                    // so on a 1440p/1080p pair of the same size the match is
                    // exact.
                    "enabled": true,
                    "processes": [
                        // browsers
                        "chrome", "msedge", "brave", "vivaldi", "opera", "operagx",
                        "thorium", "chromium",
                        // chat and media
                        "spotify", "vesktop", "discord", "discordptb",
                        "discordcanary", "slack", "teams", "whatsapp", "signal",
                        "telegram", "element", "stremio", "plex", "youtubemusic",
                        // AI and productivity
                        "chatgpt", "claude", "perplexity", "notion", "obsidian",
                        "logseq", "todoist", "linear", "figma", "miro",
                        // developer tools
                        "postman", "insomnia", "bruno", "antigravity", "cursor",
                        "windsurf", "termius", "mongodbcompass", "azuredatastudio",
                        "beekeeper-studio",
                        // password managers
                        "1password", "bitwarden", "proton pass",
                    ],
                    "resetKey": "ctrl+0",
                    "stepDownKey": "ctrl+minus",
                    "ladder": [1.0, 0.90, 0.80, 0.75, 0.67, 0.50, 0.33, 0.25],
                },
                {
                    "name": "Visual Studio Code",
                    // VS Code zooms by powers of 1.2 and resets on
                    // Ctrl+NumPad0. window.zoomPerWindow (on by default) keeps
                    // this per-window, which is exactly what makes per-display
                    // zoom possible here.
                    "enabled": true,
                    "processes": ["code", "code - insiders", "vscodium"],
                    "resetKey": "ctrl+numpad0",
                    "stepDownKey": "ctrl+minus",
                    "ladder": [1.0, 0.8333, 0.6944, 0.5787, 0.4823],
                },
                {
                    // Off by default, and deliberately so. Firefox has no 75%
                    // stop, and its zoom is per *site* and persistent: driving
                    // it from here would quietly rewrite the zoom level of
                    // every site you visit on the secondary display. It also
                    // only scales page content — tabs and the address bar stay
                    // at 100%.
                    //
                    // For a whole-UI match, set layout.css.devPixelsPerPx in
                    // about:config instead. That is global to Firefox, so it
                    // only makes sense if Firefox lives on the lower-density
                    // display.
                    "name": "Firefox (content only — opt in, see comment)",
                    "enabled": false,
                    "processes": ["firefox", "librewolf", "waterfox", "zen"],
                    "resetKey": "ctrl+0",
                    "stepDownKey": "ctrl+minus",
                    "ladder": [1.0, 0.90, 0.80, 0.67, 0.50],
                },
            ],
        },
    })
}

pub fn default_state() -> Value {
    json!({
        "setupCompleted": false,
        "setupVersion": "",
        "setupDate": "",
        // Connector name -> scale in effect before Multi-Deck first touched
        // it. This is the restore point; it lives in state.json precisely so
        // that editing config.json cannot destroy it.
        "originalScales": {},
        "originalPositions": {},
    })
}

/// Defaults deep-merged with the loaded file: unknown keys survive, missing
/// keys fall back to defaults, lists are replaced wholesale.
fn merge(defaults: &Value, loaded: &Value) -> Value {
    match (defaults, loaded) {
        (Value::Object(d), Value::Object(l)) => {
            let mut result: Map<String, Value> = d.clone();
            for (key, value) in l {
                let merged = match result.get(key) {
                    Some(existing) => merge(existing, value),
                    None => value.clone(),
                };
                result.insert(key.clone(), merged);
            }
            Value::Object(result)
        }
        _ => loaded.clone(),
    }
}

/// Persist completely before publishing the file. Unique, exclusively created
/// temporary files prevent concurrent writers from sharing a staging file.
pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing parent directory"))?;
    fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(
        ".multideck-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        fs::File::open(parent)?.sync_all()
    })();
    if result.is_err() {
        // Best effort cleanup of our own staging file; preserve the actual error.
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn write(path: &Path, data: &Value) -> io::Result<()> {
    let mut text = serde_json::to_string_pretty(data)?;
    text.push('\n');
    let result = atomic_write(path, text.as_bytes(), 0o600);
    if let Err(ex) = &result {
        log::error(&format!("Could not write {}: {ex}", path.display()));
    }
    result
}

/// A missing restore point is normal on first use. An unreadable existing
/// restore point is never replaced with defaults before a display mutation.
/// Serialize display mutations and wizard restore-point updates across
/// processes. Keep the returned file alive until the transaction finishes.
pub fn state_lock() -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    fs::create_dir_all(paths_data_dir())?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(paths_data_dir().join("state.lock"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::other(
            "Another display/state operation is in progress; retry when it finishes",
        ));
    }
    Ok(file)
}

pub fn load_state_checked() -> io::Result<Value> {
    match fs::read(state_file()) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            if !value.is_object() {
                return Err(io::Error::other("state.json must contain an object"));
            }
            let state = merge(&default_state(), &value);
            for key in ["originalScales", "originalPositions"] {
                if !state[key].is_object() {
                    return Err(io::Error::other(format!(
                        "state.json: {key} must contain an object"
                    )));
                }
            }
            if state["originalScales"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| !v.as_f64().is_some_and(|s| s.is_finite() && s > 0.0))
            {
                return Err(io::Error::other("Invalid scale in restore point"));
            }
            if state["originalPositions"]
                .as_object()
                .unwrap()
                .values()
                .any(|v| {
                    !v.as_array()
                        .is_some_and(|a| a.len() == 2 && a.iter().all(|n| n.as_i64().is_some()))
                })
            {
                return Err(io::Error::other("Invalid position in restore point"));
            }
            Ok(state)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(default_state()),
        Err(e) => Err(e),
    }
}

pub fn load_config_checked() -> io::Result<Value> {
    let defaults = default_config();
    match fs::read(config_file()) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            validate_types(&defaults, &value, "config")?;
            validate_window_sizes(&value["monitors"])?;
            let cfg = merge(&defaults, &value);
            if !matches!(
                cfg["scaling"]["mode"].as_str(),
                Some("off" | "once" | "watch")
            ) {
                return Err(io::Error::other("scaling.mode must be off, once or watch"));
            }
            Ok(cfg)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(defaults),
        Err(e) => Err(e),
    }
}

// The monitor keys are dynamic, so validating against the default empty
// object alone cannot catch typos such as "110%" or invalid divisors.
fn validate_window_sizes(monitors: &Value) -> io::Result<()> {
    if let Some(rules) = monitors.as_object() {
        for rule in rules.values() {
            if let Some(percent) = rule.get("windowSizePercent") {
                if !percent
                    .as_f64()
                    .is_some_and(|p| (25.0..=400.0).contains(&p))
                {
                    return Err(io::Error::other(
                        "windowSizePercent must be a number between 25 and 400",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn validate_types(defaults: &Value, loaded: &Value, path: &str) -> io::Result<()> {
    let valid = match defaults {
        Value::Object(map) => {
            let Some(values) = loaded.as_object() else {
                return Err(io::Error::other(format!("{path} must be an object")));
            };
            for (key, default) in map {
                if let Some(value) = values.get(key) {
                    validate_types(default, value, &format!("{path}.{key}"))?;
                }
            }
            true
        }
        Value::Array(_) => loaded.is_array(),
        Value::Bool(_) => loaded.is_boolean(),
        Value::Number(_) => loaded.is_number(),
        Value::String(_) => loaded.is_string(),
        Value::Null => true,
    };
    if valid {
        Ok(())
    } else {
        Err(io::Error::other(format!("Invalid value type at {path}")))
    }
}

pub fn load_config() -> Value {
    load_config_checked().unwrap_or_else(|e| {
        log::error(&format!(
            "Invalid config.json preserved; corrections disabled: {e}"
        ));
        let mut cfg = default_config();
        cfg["enabled"] = Value::Bool(false);
        cfg
    })
}

pub fn save_config(cfg: &Value) {
    let _ = write(&config_file(), cfg); // write logs failures; callers needing confirmation use checked saves.
}

pub fn load_state() -> Value {
    load_state_checked().unwrap_or_else(|e| {
        log::error(&format!(
            "Could not read state.json; preserved for recovery: {e}"
        ));
        default_state()
    })
}

pub fn save_state(state: &Value) -> io::Result<()> {
    write(&state_file(), state)
}

pub fn save_config_checked(cfg: &Value) -> io::Result<()> {
    write(&config_file(), cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_keeps_unknown_keys_and_replaces_lists() {
        let defaults = json!({"a": 1, "nested": {"x": 1, "y": 2}, "list": [1, 2, 3]});
        let loaded = json!({"nested": {"y": 20, "z": 30}, "list": [9], "extra": "kept"});
        let merged = merge(&defaults, &loaded);
        assert_eq!(merged["a"], 1);
        assert_eq!(merged["nested"]["x"], 1);
        assert_eq!(merged["nested"]["y"], 20);
        assert_eq!(merged["nested"]["z"], 30);
        assert_eq!(merged["list"], json!([9]));
        assert_eq!(merged["extra"], "kept");
    }

    #[test]
    fn window_size_percent_is_optional_and_validated_before_reload() {
        for invalid in [json!(0), json!(-10), json!(401), json!("110%"), Value::Null] {
            assert!(
                validate_window_sizes(&json!({"display": {"windowSizePercent":invalid}})).is_err()
            );
        }
        assert!(validate_window_sizes(&json!({
            "old": {"manage":true}, "new": {"windowSizePercent": 110.5}
        }))
        .is_ok());
    }

    #[test]
    fn invalid_config_types_are_rejected() {
        for loaded in [
            json!([]),
            json!({"enabled":"false"}),
            json!({"scaling":true}),
            json!({"zoom":{"profiles":null}}),
        ] {
            assert!(validate_types(&default_config(), &loaded, "config").is_err());
        }
        assert!(validate_types(&default_config(), &json!({"futureOption":42}), "config").is_ok());
    }

    #[test]
    fn failed_atomic_write_preserves_existing_destination() {
        let dir =
            std::env::temp_dir().join(format!("multideck-write-failure-{}", std::process::id()));
        let destination = dir.join("state.json");
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("keep"), "recovery data").unwrap();
        assert!(write(&destination, &default_state()).is_err());
        assert_eq!(
            fs::read_to_string(destination.join("keep")).unwrap(),
            "recovery data"
        );
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_is_atomic_and_round_trips() {
        let dir = std::env::temp_dir().join(format!("multideck-test3-{}", std::process::id()));
        let path = dir.join("sub").join("config.json");
        let cfg = default_config();
        write(&path, &cfg).unwrap();
        // Temp file must not linger after the rename.
        assert!(!dir.join("sub").join("config.json.tmp").exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n'));
        assert!(text.contains("Chromium and Electron"));
        let got: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(got, cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_zoom_profiles_match_linux_apps() {
        let cfg = default_config();
        let profiles = cfg["zoom"]["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 3);
        assert_eq!(profiles[0]["ladder"].as_array().unwrap().len(), 8);
        assert_eq!(profiles[0]["ladder"][3], 0.75);
        assert_eq!(profiles[1]["resetKey"], "ctrl+numpad0");
        assert_eq!(profiles[2]["processes"][0], "firefox");
        assert_eq!(profiles[2]["enabled"], false);
    }

    #[test]
    fn existing_zoom_profiles_replace_defaults_without_rewriting_ladders() {
        let custom = json!({"zoom": {"profiles": [{
            "name": "Custom", "processes": ["example"], "ladder": [1.0, 0.75]
        }]}});
        let merged = merge(&default_config(), &custom);
        assert_eq!(merged["zoom"]["profiles"], custom["zoom"]["profiles"]);
    }
}
