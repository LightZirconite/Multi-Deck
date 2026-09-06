//! System tray, port of tray.py: the hand-rolled StatusNotifierItem +
//! com.canonical.dbusmenu pair becomes a `ksni::Tray` implementation, which
//! handles both D-Bus interfaces (registration, layout revision, signals)
//! for us.
//!
//! What survives from the Python design:
//! - a flat static menu rebuilt on every state change (ksni calls
//!   `Tray::menu()` whenever the host asks for the layout);
//! - a runtime-generated SVG icon in `$XDG_DATA_HOME/icons/`, referenced by
//!   name with IconThemePath pointing at that directory (no icon-cache
//!   refresh needed);
//! - every action is fire-and-forget: a menu click must never kill or stall
//!   the daemon, so clicks travel over an unbounded channel to a dispatcher
//!   task instead of running inside ksni's callback.
//!
//! The tray is optional: if the StatusNotifierWatcher is unreachable the
//! daemon keeps running headless, exactly like tray.py logging the error and
//! continuing.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use chrono::Local;
use ksni::menu::{CheckmarkItem, MenuItem, StandardItem};
use ksni::TrayMethods;
use serde_json::Value;
use tokio::sync::{mpsc, Notify};

use crate::strings::t;
use crate::{config, daemon, log};

/// What a click means. Sent over a channel because ksni's `activate`
/// callbacks are synchronous and must stay cheap — the dispatcher task owns
/// the real work (config writes, subprocess spawns, D-Bus signals).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Enabled,
    Zoom,
    X11,
    Autostart,
    Setup,
    OpenConfig,
    OpenLog,
    About,
    Exit,
}

/// Everything the menu needs from the daemon, as a plain snapshot so the
/// model is a pure function and testable without a daemon (or a session bus).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayState {
    pub active: bool,
    pub zoom_enabled: bool,
    pub x11_enabled: bool,
    pub autostart_installed: bool,
}

/// One row of the menu, before ksni types get involved. Separators carry no
/// action, like tray.py's `{"separator": True}` entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayMenuEntry {
    Check {
        action: TrayAction,
        label: String,
        checked: bool,
    },
    Item {
        action: TrayAction,
        label: String,
    },
    Separator,
}

/// Port of Tray._build_items: the full menu as a pure function of the
/// daemon state. ksni has checkmarks and separators but no "disabled" items
/// in tray.py (every entry is always enabled), so nothing is lost.
pub fn menu_model(state: &TrayState) -> Vec<TrayMenuEntry> {
    use TrayAction::*;
    use TrayMenuEntry::*;
    vec![
        Check {
            action: Enabled,
            label: t("tray.enabled", &[]),
            checked: state.active,
        },
        Check {
            action: Zoom,
            label: t("tray.zoom", &[]),
            checked: state.zoom_enabled,
        },
        Check {
            action: X11,
            label: t("tray.x11", &[]),
            checked: state.x11_enabled,
        },
        Separator,
        Check {
            action: Autostart,
            label: t("tray.autostart", &[]),
            checked: state.autostart_installed,
        },
        Item {
            action: Setup,
            label: t("tray.setup", &[]),
        },
        Separator,
        Item {
            action: OpenConfig,
            label: t("tray.open_config", &[]),
        },
        Item {
            action: OpenLog,
            label: t("tray.open_log", &[]),
        },
        Item {
            action: About,
            label: t("tray.about", &[]),
        },
        Separator,
        Item {
            action: Exit,
            label: t("tray.exit", &[]),
        },
    ]
}

// ------------------------------------------------------------------ icon

// Two overlapping rectangles, the larger (lower-density) one outlined — the
// same glyph the Windows tray draws with GDI, byte-identical to tray.py.
pub const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="16" y="18" width="28" height="20" rx="2" fill="none" stroke="#3daee9" stroke-width="3"/>
  <rect x="4" y="8" width="20" height="14" rx="2" fill="#3daee9"/>
</svg>
"##;

/// `$XDG_DATA_HOME/icons/` — *not* the Multi-Deck data dir, so the host's
/// icon lookup finds `multideck.svg` by name like any themed icon.
fn icon_dir() -> PathBuf {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(".local").join("share")
        });
    data_home.join("icons")
}

/// Write the icon next to the themed ones. Without it the host shows a
/// placeholder; not fatal, hence debug-level.
fn write_icon(dir: &Path) {
    let result =
        fs::create_dir_all(dir).and_then(|()| fs::write(dir.join("multideck.svg"), ICON_SVG));
    if let Err(ex) = result {
        log::debug(&format!("Could not write the tray icon: {ex}"));
    }
}

// ------------------------------------------------------------- autostart
//
// Owned by wizard.rs since the wizard phase landed (wizard.py owns the same
// file). tray.rs only consumes them for the "Start with Linux" toggle.

use crate::wizard::{autostart_file, autostart_installed, install_autostart, remove_autostart};

// -------------------------------------------------------- action commands
//
// Pure builders, kept separate from the spawns so tests can check the exact
// argv without launching anything (no kdialog / xdg-open in tests, ever).

/// Detached re-run of ourselves for the setup wizard (Rust equivalent of
/// `python3 -m multideck --setup`; the wizard phase implements the verb).
pub fn setup_command(exe: &Path) -> (PathBuf, Vec<String>) {
    (exe.to_path_buf(), vec!["setup".to_string()])
}

pub fn open_command(path: &Path) -> (PathBuf, Vec<String>) {
    ("xdg-open".into(), vec![path.display().to_string()])
}

/// kdialog About box, same arguments as tray.py.
pub fn about_command(
    version: &str,
    config_path: &Path,
    state_path: &Path,
    log_dir: &Path,
) -> (PathBuf, Vec<String>) {
    let text = t(
        "tray.about_text",
        &[
            ("version", version),
            ("config", &config_path.display().to_string()),
            ("state", &state_path.display().to_string()),
            ("logs", &log_dir.display().to_string()),
        ],
    );
    (
        "kdialog".into(),
        vec![
            "--title".into(),
            "Multi-Deck".into(),
            "--msgbox".into(),
            text,
        ],
    )
}

/// Today's log file; xdg-open needs it to exist, hence the create-touch.
pub fn today_log_path(log_dir: &Path) -> PathBuf {
    log_dir.join(format!("multideck-{}.log", Local::now().date_naive()))
}

/// Fire-and-forget spawn with stdio detached. A spawn failure (missing
/// xdg-open/kdialog) is logged but never propagated: a menu click must not
/// kill the daemon.
fn spawn_detached(program: &Path, args: &[String]) {
    let result = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Err(ex) = result {
        log::error(&format!("Could not start {}: {ex}", program.display()));
    }
}

/// Flip section.enabled in place (default true, mirroring
/// `config.setdefault(section, {})` + `not opts.get("enabled", True)`).
/// Pure so tests can pin the semantics without touching the config file.
fn toggle_flag(cfg: &mut Value, section: &str) {
    match cfg.get_mut(section) {
        Some(Value::Object(map)) => {
            let current = map.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            map.insert("enabled".to_string(), Value::Bool(!current));
        }
        // Section missing or malformed: create it disabled; the default was
        // true, so the first toggle turns it off.
        _ => cfg[section] = serde_json::json!({"enabled": false}),
    }
}

/// Toggle one config flag and persist; the daemon's mtime poll hot-reloads
/// it, exactly like tray.py relying on daemon.py's watcher.
fn toggle_config_flag(shared: &Arc<Mutex<daemon::Shared>>, section: &str) {
    let cfg = {
        let mut guard = shared.lock().unwrap();
        guard.zoom.cancel();
        toggle_flag(&mut guard.config, section);
        guard.config.clone()
    };
    config::save_config(&cfg);
}

/// Port of Tray._dispatch. Returns after refreshing the tray, except for
/// Exit (no refresh: we are going away).
pub async fn dispatch(
    action: TrayAction,
    shared: &Arc<Mutex<daemon::Shared>>,
    shutdown: &Arc<Notify>,
) {
    match action {
        TrayAction::Enabled => {
            let active = {
                let mut guard = shared.lock().unwrap();
                guard.zoom.cancel();
                guard.active = !guard.active;
                guard.active
            };
            log::info(&format!(
                "Corrections {} via tray.",
                if active { "enabled" } else { "disabled" }
            ));
            daemon::emit_changed(shared, "enabled").await;
        }
        TrayAction::Zoom => toggle_config_flag(shared, "zoom"),
        TrayAction::X11 => toggle_config_flag(shared, "windowScaling"),
        TrayAction::Autostart => {
            let path = autostart_file();
            if autostart_installed(&path) {
                remove_autostart(&path);
            } else {
                let exe = std::env::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|_| "multideck".to_string());
                let _ = install_autostart(&path, &exe); // Helper logs failures.
            }
        }
        TrayAction::Setup => match std::env::current_exe() {
            Ok(exe) => {
                let (program, args) = setup_command(&exe);
                spawn_detached(&program, &args);
            }
            Err(ex) => log::error(&format!(
                "Could not locate our own executable for setup. {ex}"
            )),
        },
        TrayAction::OpenConfig => {
            let dir = config::config_file()
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default();
            let (program, args) = open_command(&dir);
            spawn_detached(&program, &args);
        }
        TrayAction::OpenLog => {
            let path = today_log_path(&log::log_dir_path());
            // xdg-open needs the file to exist; if we cannot create it,
            // xdg-open will just fail visibly — nothing else to do.
            if fs::create_dir_all(path.parent().unwrap_or(Path::new("/"))).is_ok() {
                let _ = fs::OpenOptions::new().create(true).append(true).open(&path);
            }
            let (program, args) = open_command(&path);
            spawn_detached(&program, &args);
        }
        TrayAction::About => {
            let (program, args) = about_command(
                env!("CARGO_PKG_VERSION"),
                &config::config_file(),
                &config::state_file(),
                &log::log_dir_path(),
            );
            spawn_detached(&program, &args);
        }
        TrayAction::Exit => {
            shutdown.notify_one();
            return; // no refresh: we are going away
        }
    }
    refresh(shared).await;
}

/// Rebuild the menu and tell the host (tray.py's refresh → LayoutUpdated).
/// ksni does the signal plumbing; an empty update is enough because
/// `Tray::menu()` re-reads the state on the next GetLayout.
pub async fn refresh(shared: &Arc<Mutex<daemon::Shared>>) {
    let handle = shared.lock().unwrap().tray.clone();
    if let Some(handle) = handle {
        // None means the tray service is already gone; that must not take
        // the daemon with it.
        if handle.update(|_| {}).await.is_none() {
            log::debug("Tray refresh failed: the tray service is gone.");
        }
    }
}

// ------------------------------------------------------------- ksni glue

pub struct TrayImpl {
    shared: Arc<Mutex<daemon::Shared>>,
    actions: mpsc::UnboundedSender<TrayAction>,
    icon_theme_path: String,
}

impl TrayImpl {
    fn snapshot(&self) -> TrayState {
        let guard = self.shared.lock().unwrap();
        TrayState {
            active: guard.active,
            zoom_enabled: guard.config["zoom"]
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            x11_enabled: guard.config["windowScaling"]
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            autostart_installed: autostart_installed(&autostart_file()),
        }
    }
}

impl ksni::Tray for TrayImpl {
    // Left click opens the menu: tray.py's Activate was a deliberate no-op
    // because "Plasma shows the dbusmenu itself on click".
    const MENU_ON_ACTIVATE: bool = true;

    fn id(&self) -> String {
        "multideck".to_string()
    }

    fn title(&self) -> String {
        "Multi-Deck".to_string()
    }

    fn status(&self) -> ksni::Status {
        // tray.py: Active while correcting, Passive otherwise.
        if self.shared.lock().unwrap().active {
            ksni::Status::Active
        } else {
            ksni::Status::Passive
        }
    }

    fn icon_name(&self) -> String {
        "multideck".to_string()
    }

    fn icon_theme_path(&self) -> String {
        self.icon_theme_path.clone()
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let state = self.snapshot();
        menu_model(&state)
            .into_iter()
            .map(|entry| match entry {
                TrayMenuEntry::Separator => MenuItem::Separator,
                TrayMenuEntry::Item { action, label } => StandardItem {
                    label,
                    activate: Box::new(move |tray: &mut Self| {
                        // Best-effort: a full channel would mean the daemon
                        // is gone, in which case the click is moot anyway.
                        let _ = tray.actions.send(action);
                    }),
                    ..Default::default()
                }
                .into(),
                TrayMenuEntry::Check {
                    action,
                    label,
                    checked,
                } => CheckmarkItem {
                    label,
                    checked,
                    activate: Box::new(move |tray: &mut Self| {
                        let _ = tray.actions.send(action);
                    }),
                    ..Default::default()
                }
                .into(),
            })
            .collect()
    }
}

/// Write the icon, spawn the ksni service and the action dispatcher.
/// Returns None (logged) when the StatusNotifierWatcher is unreachable:
/// the daemon must keep running headless, matching tray.py.
pub async fn start(shared: Arc<Mutex<daemon::Shared>>, shutdown: Arc<Notify>) {
    let icon_dir = icon_dir();
    write_icon(&icon_dir);

    let (tx, mut rx) = mpsc::unbounded_channel::<TrayAction>();
    let tray = TrayImpl {
        shared: shared.clone(),
        actions: tx,
        icon_theme_path: icon_dir.display().to_string(),
    };
    let handle = match tray.spawn().await {
        Ok(handle) => handle,
        Err(ex) => {
            log::error(&format!(
                "Could not start the tray ({ex}); continuing headless."
            ));
            return;
        }
    };
    log::info("Tray registered with the StatusNotifierWatcher.");
    shared.lock().unwrap().tray = Some(Arc::new(handle));

    let dispatcher_shared = shared.clone();
    tokio::spawn(async move {
        while let Some(action) = rx.recv().await {
            dispatch(action, &dispatcher_shared, &shutdown).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("multideck-tray-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn menu_model_matches_python_layout() {
        let state = TrayState {
            active: true,
            zoom_enabled: false,
            x11_enabled: true,
            autostart_installed: false,
        };
        let entries = menu_model(&state);
        // Same 12 rows in the same order as tray.py's _build_items.
        let actions: Vec<Option<TrayAction>> = entries
            .iter()
            .map(|e| match e {
                TrayMenuEntry::Check { action, .. } | TrayMenuEntry::Item { action, .. } => {
                    Some(*action)
                }
                TrayMenuEntry::Separator => None,
            })
            .collect();
        assert_eq!(
            actions,
            vec![
                Some(TrayAction::Enabled),
                Some(TrayAction::Zoom),
                Some(TrayAction::X11),
                None,
                Some(TrayAction::Autostart),
                Some(TrayAction::Setup),
                None,
                Some(TrayAction::OpenConfig),
                Some(TrayAction::OpenLog),
                Some(TrayAction::About),
                None,
                Some(TrayAction::Exit),
            ]
        );
        // Check states come from the snapshot, not the other way round.
        match &entries[0] {
            TrayMenuEntry::Check { checked, .. } => assert!(checked),
            other => panic!("row 0 must be a checkmark: {other:?}"),
        }
        match &entries[1] {
            TrayMenuEntry::Check { checked, .. } => assert!(!checked),
            other => panic!("row 1 must be a checkmark: {other:?}"),
        }
        match &entries[4] {
            TrayMenuEntry::Check { checked, .. } => assert!(!checked),
            other => panic!("row 4 must be a checkmark: {other:?}"),
        }
    }

    #[test]
    fn icon_svg_is_the_python_artwork() {
        // The two rectangles from tray.py / TrayIcon.cs.
        assert!(ICON_SVG.contains(r##"<rect x="16" y="18" width="28" height="20" rx="2" fill="none" stroke="#3daee9" stroke-width="3"/>"##));
        assert!(ICON_SVG
            .contains(r##"<rect x="4" y="8" width="20" height="14" rx="2" fill="#3daee9"/>"##));
    }

    #[test]
    fn write_icon_creates_multideck_svg() {
        let dir = temp_dir("icon");
        write_icon(&dir);
        assert_eq!(
            fs::read_to_string(dir.join("multideck.svg")).unwrap(),
            ICON_SVG
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_command_spawns_current_exe_with_setup_verb() {
        let (program, args) = setup_command(Path::new("/usr/local/bin/multideck"));
        assert_eq!(program, PathBuf::from("/usr/local/bin/multideck"));
        assert_eq!(args, vec!["setup".to_string()]);
    }

    #[test]
    fn open_command_is_xdg_open() {
        let (program, args) = open_command(Path::new("/tmp/some dir"));
        assert_eq!(program, PathBuf::from("xdg-open"));
        assert_eq!(args, vec!["/tmp/some dir".to_string()]);
    }

    #[test]
    fn about_command_matches_python_argv() {
        let (program, args) = about_command(
            "1.2.3",
            Path::new("/cfg/config.json"),
            Path::new("/data/state.json"),
            Path::new("/data/logs"),
        );
        assert_eq!(program, PathBuf::from("kdialog"));
        assert_eq!(args[0..3], ["--title", "Multi-Deck", "--msgbox"]);
        // tray.about_text: "Multi-Deck {version}\n\nConfig: ... State: ... Logs: ..."
        assert!(args[3].contains("1.2.3"));
        assert!(args[3].contains("/cfg/config.json"));
        assert!(args[3].contains("/data/state.json"));
        assert!(args[3].contains("/data/logs"));
    }

    #[test]
    fn today_log_path_uses_iso_date() {
        let path = today_log_path(Path::new("/logs"));
        let name = path.file_name().unwrap().to_string_lossy();
        let expected = format!("multideck-{}.log", Local::now().date_naive());
        assert_eq!(name, expected);
    }

    #[test]
    fn autostart_roundtrip() {
        let dir = temp_dir("autostart");
        let file = dir.join("autostart").join("multideck.desktop");
        assert!(!autostart_installed(&file));
        install_autostart(&file, "/usr/local/bin/multideck").unwrap();
        assert!(autostart_installed(&file));
        let content = fs::read_to_string(&file).unwrap();
        assert!(content.contains("[Desktop Entry]"));
        assert!(content.contains("Exec=\"/usr/local/bin/multideck\""));
        assert!(content.contains("Icon=multideck"));
        assert!(content.contains("X-GNOME-Autostart-enabled=true"));
        remove_autostart(&file);
        assert!(!autostart_installed(&file));
        // Removing a missing entry is a no-op, not an error (wizard.py).
        remove_autostart(&file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn toggle_flag_matches_python_semantics() {
        // Present and true → false; present and false → true.
        let mut cfg = serde_json::json!({"zoom": {"enabled": true}});
        toggle_flag(&mut cfg, "zoom");
        assert_eq!(cfg["zoom"]["enabled"], false);
        toggle_flag(&mut cfg, "zoom");
        assert_eq!(cfg["zoom"]["enabled"], true);
        // Missing "enabled" key defaults to true → first toggle disables.
        let mut cfg = serde_json::json!({"windowScaling": {}});
        toggle_flag(&mut cfg, "windowScaling");
        assert_eq!(cfg["windowScaling"]["enabled"], false);
        // Missing section entirely: created, disabled.
        let mut cfg = serde_json::json!({});
        toggle_flag(&mut cfg, "zoom");
        assert_eq!(cfg["zoom"], serde_json::json!({"enabled": false}));
    }
}
