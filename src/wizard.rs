//! First-run setup wizard.
//!
//! Flow: overview of the detected displays, pick the reference, per-display
//! opt-in, feature toggles, write config + state. Every kdialog call is a
//! subprocess with a generous timeout; cancellation (Esc / closing the
//! dialog) aborts the wizard without writing anything, and the daemon simply
//! continues with defaults.
//!
//! The non-interactive pieces (overview text, result application, autostart
//! management, argv builders) are separate functions so tests never launch
//! kdialog — it blocks waiting for a human.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::strings::t;
use crate::{config, engine, log};

/// A human needs time to read; a hung session must not wedge the daemon.
const KDIALOG_TIMEOUT: Duration = Duration::from_secs(900);

// ------------------------------------------------------------ subprocess

/// Best-effort subprocess with a timeout; never fails hard. Returns
/// (exit_code, stdout+stderr trimmed); -1 means the process could not be
/// started or had to be killed (timeout). Shared by the wizard (kdialog,
/// 900 s) and install.rs (kpackagetool6 & friends, 10–30 s).
///
/// std::process::Command has no built-in timeout, so this polls try_wait.
/// On timeout the child is killed: a stuck kdialog must not park the daemon
/// forever.
pub(crate) fn run_capture(program: &str, args: &[String], timeout: Duration) -> (i32, String) {
    let (code, stdout, stderr) = run_capture_streams(program, args, timeout);
    (code, format!("{stdout}{stderr}").trim().to_string())
}

pub(crate) fn run_capture_streams(
    program: &str,
    args: &[String],
    timeout: Duration,
) -> (i32, String, String) {
    use std::os::unix::process::CommandExt;
    let mut child = match Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
    {
        Ok(child) => child,
        Err(ex) => {
            log::error(&format!("Could not start {program}: {ex}"));
            return (-1, String::new(), ex.to_string());
        }
    };
    // Drain both pipes while the child runs; waiting before reading deadlocks
    // as soon as either pipe fills (notably kscreen JSON and diagnostics).
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let reader = |mut pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = pipe.read_to_end(&mut bytes);
            (bytes, result)
        })
    };
    let out_reader = reader(Box::new(stdout));
    let err_reader = reader(Box::new(stderr));
    let deadline = Instant::now() + timeout;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().unwrap_or(-1),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            other => {
                log::error(&format!(
                    "Command timed out or could not be waited for: {program}: {other:?}"
                ));
                break -1;
            }
        }
    };
    // Also close pipes inherited by descendants. This group belongs only to
    // this captured command; detached UI launches use a different code path.
    unsafe {
        libc::kill(-(child.id() as i32), libc::SIGKILL);
    }
    let _ = child.wait(); // Already reaped, or killed above.
    let mut streams = Vec::new();
    for reader in [out_reader, err_reader] {
        let mut text = String::new();
        match reader.join() {
            Ok((bytes, result)) => {
                text.push_str(&String::from_utf8_lossy(&bytes));
                if let Err(e) = result {
                    log::warn(&format!("Reading {program} output failed: {e}"));
                }
            }
            Err(_) => log::error(&format!("Output reader for {program} panicked")),
        }
        streams.push(text);
    }
    if code == -1 && streams[1].is_empty() {
        streams[1] = "timeout or command interrupted".into();
    }
    (code, streams.remove(0), streams.remove(0))
}

// ------------------------------------------------------------ autostart

/// Keep the existing XDG entry name across upgrades.
pub fn autostart_file() -> PathBuf {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(".config")
        });
    config_home.join("autostart").join("multideck.desktop")
}

pub fn autostart_installed(path: &Path) -> bool {
    path.exists()
}

/// The installed executable needs no working directory.
pub fn autostart_content(exec_cmd: &str) -> String {
    let mut quoted = String::from("\"");
    for c in exec_cmd.chars() {
        match c {
            '%' => quoted.push_str("%%"),
            '\\' => quoted.push_str("\\\\\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(c);
            }
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    let exec_cmd = quoted;
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Multi-Deck\n\
         Comment=Per-display density correction agent\n\
         Exec={exec_cmd}\n\
         Icon=multideck\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// XDG autostart entry pointing at the given command (the current exe in
/// practice — see autostart_content).
pub fn install_autostart(path: &Path, exec_cmd: &str) -> std::io::Result<()> {
    let result = path
        .parent()
        .map(fs::create_dir_all)
        .unwrap_or(Ok(()))
        .and_then(|()| fs::write(path, autostart_content(exec_cmd)));
    match &result {
        Ok(()) => log::info(&format!("Autostart entry written to {}", path.display())),
        Err(ex) => log::error(&format!("Could not write the autostart entry. {ex}")),
    }
    result
}

pub fn remove_autostart(path: &Path) {
    if !path.exists() {
        return;
    }
    match fs::remove_file(path) {
        Ok(()) => log::info("Autostart entry removed."),
        Err(ex) => log::error(&format!("Could not remove the autostart entry. {ex}")),
    }
}

/// Where Exec= points when we register autostart for ourselves.
pub fn current_exe_command() -> String {
    let installed = crate::install::installed_binary();
    if installed.is_file() {
        return installed.display().to_string();
    }
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "multideck".to_string())
}

// ------------------------------------------------------- non-interactive

/// Text shown in the wizard's first dialog. Separated from kdialog so it is
/// testable without a GUI.
pub fn displays_overview(eng: &engine::Engine) -> String {
    let ref_key = eng.reference_monitor().map(|m| m.stable_key());
    let mut lines = Vec::new();
    for m in &eng.monitors {
        let ratio = eng.relative_scale(m);
        let ppi = if m.ppi() > 1.0 {
            format!("{:.0} PPI", m.ppi())
        } else {
            t("wizard.ppi_unknown", &[])
        };
        let tag = if ref_key.as_deref() == Some(m.stable_key().as_str()) {
            format!(" [{}]", t("status.reference_tag", &[]))
        } else {
            String::new()
        };
        lines.push(format!(
            "• {} — {}: {}x{}, {}, {} {ratio:.2}{tag}",
            m.connector,
            m.model(),
            m.pixel_width(),
            m.pixel_height(),
            ppi,
            t("wizard.ratio", &[]),
        ));
    }
    lines.join("\n")
}

/// User choices in display order.
#[derive(Debug, Default)]
pub struct WizardResult {
    pub reference: String,
    /// (stable_key, model name, manage) per opt-in question asked.
    pub manage: Vec<(String, String, bool)>,
    pub apply_scales: bool,
    pub x11_resize: bool,
    pub zoom: bool,
    pub autostart: bool,
}

/// Writes the wizard's choices into config and state. Kept free of any
/// kdialog call so it can be tested headlessly.
pub fn apply_result(
    cfg: &mut Value,
    state: &mut Value,
    result: &WizardResult,
    save: bool,
) -> std::io::Result<()> {
    cfg["referenceMonitor"] = json!(result.reference);
    if !cfg.get("monitors").is_some_and(Value::is_object) {
        cfg["monitors"] = json!({});
    }
    for (stable_key, name, manage) in &result.manage {
        // Setup changes participation, not per-display sizing preferences.
        let rule = &mut cfg["monitors"][stable_key];
        if !rule.is_object() {
            *rule = json!({});
        }
        rule["name"] = json!(name);
        rule["manage"] = json!(manage);
        if rule.get("scaleOverride").is_none() {
            rule["scaleOverride"] = Value::Null;
        }
    }
    cfg["scaling"]["applyPerOutputScale"] = json!(result.apply_scales);
    // Opting into output scaling also enables hotplug handling.
    cfg["scaling"]["mode"] = json!(if result.apply_scales { "watch" } else { "off" });
    cfg["windowScaling"]["enabled"] = json!(result.x11_resize);
    cfg["zoom"]["enabled"] = json!(result.zoom);

    state["setupCompleted"] = json!(true);
    state["setupVersion"] = json!(env!("CARGO_PKG_VERSION"));
    state["setupDate"] = json!(chrono::Local::now().date_naive().to_string());

    if save {
        let _lock = config::state_lock()?;
        config::save_config_checked(cfg)?;
        let mut latest = config::load_state_checked()?;
        for key in ["setupCompleted", "setupVersion", "setupDate"] {
            latest[key] = state[key].clone();
        }
        config::save_state(&latest)?;
        *state = latest;
    }

    if save {
        let path = autostart_file();
        if result.autostart {
            install_autostart(&path, &current_exe_command())?;
        } else {
            remove_autostart(&path);
        }
    }
    Ok(())
}

// --------------------------------------------------------- kdialog argv

/// Pure argv builders, kept separate from the spawns so tests can check the
/// exact command line without ever launching kdialog.
pub fn msgbox_args(title: &str, text: &str) -> Vec<String> {
    vec![
        "--title".into(),
        title.into(),
        "--msgbox".into(),
        text.into(),
    ]
}

pub fn yesno_args(title: &str, text: &str) -> Vec<String> {
    vec![
        "--title".into(),
        title.into(),
        "--yesno".into(),
        text.into(),
    ]
}

/// (value, label, selected) triples, in kdialog's --radiolist order.
pub fn radiolist_args(title: &str, text: &str, entries: &[(String, String, bool)]) -> Vec<String> {
    let mut args = vec![
        "--title".into(),
        title.into(),
        "--radiolist".into(),
        text.into(),
    ];
    for (value, label, selected) in entries {
        args.push(value.clone());
        args.push(label.clone());
        args.push(if *selected { "on".into() } else { "off".into() });
    }
    args
}

/// Returns (exit_code, stdout). 0 means the user confirmed.
fn kdialog(args: &[String]) -> (i32, String) {
    run_capture("kdialog", args, KDIALOG_TIMEOUT)
}

// --------------------------------------------------------------- wizard

/// Interactive first-run flow. Blocks on kdialog; returns true when setup
/// completed. Every failure path just returns false: the daemon continues
/// with defaults.
pub fn run_wizard(eng: &engine::Engine, cfg: &mut Value, state: &mut Value) -> bool {
    log::info("First-run wizard starting.");
    let title = t("wizard.title", &[]);

    // 1. Overview of what was detected.
    let text = t("wizard.overview", &[("displays", &displays_overview(eng))]);
    let (rc, _) = kdialog(&msgbox_args(&title, &text));
    if rc != 0 {
        log::info("Wizard cancelled at the overview step.");
        return false;
    }

    // 2. Reference display: radiolist, engine's pick preselected.
    let ref_key = eng.reference_monitor().map(|m| m.stable_key());
    let entries: Vec<(String, String, bool)> = eng
        .monitors
        .iter()
        .filter(|m| m.enabled())
        .map(|m| {
            (
                m.stable_key(),
                format!("{} — {}", m.connector, m.describe()),
                ref_key.as_deref() == Some(m.stable_key().as_str()),
            )
        })
        .collect();
    let (rc, choice) = kdialog(&radiolist_args(
        &title,
        &t("wizard.pick_reference", &[]),
        &entries,
    ));
    if rc != 0 || choice.is_empty() {
        log::info("Wizard cancelled at the reference step.");
        return false;
    }
    let reference_key = choice;

    // 3. Per-display opt-in, for displays worth correcting: usable EDID and
    // a ratio that actually differs from the reference. Unknown-density
    // panels get ratio 1.0 anyway, so asking would be noise.
    let reference_ppi = eng
        .monitors
        .iter()
        .find(|m| m.stable_key() == reference_key)
        .map(|m| m.ppi())
        .unwrap_or(0.0);
    let mut manage: Vec<(String, String, bool)> = Vec::new();
    for m in &eng.monitors {
        if m.stable_key() == reference_key {
            continue;
        }
        if !m.enabled()
            || m.ppi() <= 1.0
            || reference_ppi <= 1.0
            || (m.ppi() / reference_ppi - 1.0).abs() <= 0.01
        {
            continue;
        }
        let text = t(
            "wizard.manage_display",
            &[(
                "description",
                &format!("{} — {}", m.connector, m.describe()),
            )],
        );
        let (rc, _) = kdialog(&yesno_args(&title, &text));
        if rc == -1 {
            return false; // kdialog itself broke; yes/no answers are 0/1
        }
        manage.push((m.stable_key(), m.model(), rc == 0));
    }

    // 4. Feature toggles.
    let mut features = [false; 4];
    for (i, key) in [
        "wizard.feat_scales",
        "wizard.feat_x11",
        "wizard.feat_zoom",
        "wizard.feat_autostart",
    ]
    .iter()
    .enumerate()
    {
        let (rc, _) = kdialog(&yesno_args(&title, &t(key, &[])));
        if rc == -1 {
            return false;
        }
        features[i] = rc == 0;
    }
    let [apply_scales, x11_resize, zoom, autostart] = features;

    // 5. Persist.
    let saved = apply_result(
        cfg,
        state,
        &WizardResult {
            reference: reference_key,
            manage,
            apply_scales,
            x11_resize,
            zoom,
            autostart,
        },
        true,
    );
    if let Err(error) = saved {
        log::error(&format!("Could not save setup: {error}"));
        return false;
    }
    log::info("First-run wizard completed.");
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use crate::{edid, kscreen};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("multideck-wizard-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn output(name: &str, enabled: bool, scale: f64, w: i32, h: i32) -> kscreen::KscreenOutput {
        kscreen::KscreenOutput {
            name: name.to_string(),
            enabled,
            connected: true,
            scale,
            mode_width: w,
            mode_height: h,
            ..Default::default()
        }
    }

    fn identity(connector: &str, hw: &str, serial: &str, w_mm: f64, h_mm: f64) -> edid::EdidInfo {
        edid::EdidInfo {
            connector: connector.to_string(),
            manufacturer: hw[..3].to_string(),
            product_code: hw[3..].to_string(),
            serial: serial.to_string(),
            width_mm: w_mm,
            height_mm: h_mm,
            model: "TestMon".to_string(),
            ..Default::default()
        }
    }

    fn two_display_engine() -> engine::Engine {
        let outputs = HashMap::from([
            ("DP-1".to_string(), output("DP-1", true, 1.0, 1920, 1080)),
            ("DP-2".to_string(), output("DP-2", true, 1.0, 2560, 1440)),
        ]);
        let ids = HashMap::from([
            (
                "DP-1".to_string(),
                identity("DP-1", "ACR0001", "S1", 597.0, 336.0),
            ),
            (
                "DP-2".to_string(),
                identity("DP-2", "ACR0002", "S2", 597.0, 336.0),
            ),
        ]);
        engine::Engine::build(json!({}), outputs, ids)
    }

    #[test]
    fn overview_lists_both_displays_and_tags_reference() {
        let eng = two_display_engine();
        let text = displays_overview(&eng);
        assert!(text.contains("DP-1 — TestMon: 1920x1080"));
        assert!(text.contains("DP-2 — TestMon: 2560x1440"));
        // DP-1 is the coarser panel, hence the reference (engine fallback).
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains(&format!("[{}]", t("status.reference_tag", &[]))));
        assert!(!lines[1].contains(&format!("[{}]", t("status.reference_tag", &[]))));
        // DP-2's ratio against the 1080p reference is 4/3.
        assert!(lines[1].contains("1.33"));
    }

    #[test]
    fn overview_marks_unknown_density() {
        let outputs = HashMap::from([(
            "HDMI-1".to_string(),
            output("HDMI-1", true, 1.0, 1920, 1080),
        )]);
        let eng = engine::Engine::build(json!({}), outputs, HashMap::new());
        let text = displays_overview(&eng);
        assert!(text.contains(&t("wizard.ppi_unknown", &[])));
        assert!(text.contains("1.00"));
    }

    #[test]
    fn setup_preserves_per_monitor_adjustments() {
        let mut cfg = config::default_config();
        cfg["monitors"]["panel"] = json!({
            "windowSizePercent": 110, "scaleOverride": 1.25, "custom": "keep"
        });
        let result = WizardResult {
            manage: vec![("panel".into(), "Display".into(), true)],
            ..Default::default()
        };
        apply_result(&mut cfg, &mut config::default_state(), &result, false).unwrap();
        let rule = &cfg["monitors"]["panel"];
        assert_eq!(rule["windowSizePercent"], 110);
        assert_eq!(rule["scaleOverride"], 1.25);
        assert_eq!(rule["custom"], "keep");
        assert_eq!(rule["manage"], true);
    }

    #[test]
    fn apply_result_writes_config_and_state() {
        let mut cfg = config::default_config();
        let mut state = config::default_state();
        let result = WizardResult {
            reference: "ACR0001#S1".to_string(),
            manage: vec![("ACR0002#S2".to_string(), "TestMon".to_string(), true)],
            apply_scales: true,
            x11_resize: false,
            zoom: true,
            autostart: false,
        };
        // save=false: no file I/O, no autostart touch — pure mutation check.
        apply_result(&mut cfg, &mut state, &result, false).unwrap();
        assert_eq!(cfg["referenceMonitor"], "ACR0001#S1");
        assert_eq!(
            cfg["monitors"]["ACR0002#S2"],
            json!({"name": "TestMon", "manage": true, "scaleOverride": null})
        );
        assert_eq!(cfg["scaling"]["applyPerOutputScale"], true);
        assert_eq!(cfg["scaling"]["mode"], "watch");
        assert_eq!(cfg["windowScaling"]["enabled"], false);
        assert_eq!(cfg["zoom"]["enabled"], true);
        assert_eq!(state["setupCompleted"], true);
        assert_eq!(state["setupVersion"], env!("CARGO_PKG_VERSION"));
        assert!(!state["setupDate"].as_str().unwrap().is_empty());
    }

    #[test]
    fn apply_result_scales_off_means_mode_off() {
        let mut cfg = config::default_config();
        let mut state = config::default_state();
        let result = WizardResult {
            apply_scales: false,
            ..Default::default()
        };
        apply_result(&mut cfg, &mut state, &result, false).unwrap();
        assert_eq!(cfg["scaling"]["mode"], "off");
    }

    #[test]
    fn autostart_content_targets_executable() {
        let content = autostart_content("/usr/local/bin/multideck");
        assert!(content.starts_with("[Desktop Entry]\n"));
        assert!(content.contains("Type=Application\n"));
        assert!(content.contains("Name=Multi-Deck\n"));
        assert!(content.contains("Comment=Per-display density correction agent\n"));
        assert!(content.contains("Exec=\"/usr/local/bin/multideck\"\n"));
        assert!(content.contains("Icon=multideck\n"));
        assert!(content.contains("Terminal=false\n"));
        assert!(content.contains("X-GNOME-Autostart-enabled=true\n"));
        // No Path= line: the binary is self-contained.
        assert!(!content.contains("Path="));
    }

    #[test]
    fn autostart_roundtrip() {
        let dir = temp_dir("autostart");
        let file = dir.join("autostart").join("multideck.desktop");
        assert!(!autostart_installed(&file));
        install_autostart(&file, "/usr/local/bin/multideck").unwrap();
        assert!(autostart_installed(&file));
        let content = fs::read_to_string(&file).unwrap();
        assert!(content.contains("Exec=\"/usr/local/bin/multideck\""));
        remove_autostart(&file);
        assert!(!autostart_installed(&file));
        // A missing entry already satisfies the requested state.
        remove_autostart(&file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dialog_arguments_include_title_and_message() {
        assert_eq!(
            msgbox_args("T", "hello"),
            vec!["--title", "T", "--msgbox", "hello"]
        );
        assert_eq!(
            yesno_args("T", "sure?"),
            vec!["--title", "T", "--yesno", "sure?"]
        );
    }

    #[test]
    fn radiolist_argv_preselects_engine_pick() {
        let entries = vec![
            ("K1".to_string(), "DP-1 — desc".to_string(), false),
            ("K2".to_string(), "DP-2 — desc".to_string(), true),
        ];
        let args = radiolist_args("T", "pick", &entries);
        assert_eq!(
            args,
            vec![
                "--title",
                "T",
                "--radiolist",
                "pick",
                "K1",
                "DP-1 — desc",
                "off",
                "K2",
                "DP-2 — desc",
                "on"
            ]
        );
    }

    #[test]
    fn run_capture_reports_missing_program() {
        // A nonexistent binary must yield -1, not a panic.
        let (rc, _) = run_capture("multideck-no-such-binary", &[], Duration::from_secs(1));
        assert_eq!(rc, -1);
    }

    #[test]
    fn run_capture_captures_stdout_and_exit_code() {
        let (rc, out) = run_capture(
            "sh",
            &["-c".into(), "echo hi; exit 3".into()],
            Duration::from_secs(5),
        );
        assert_eq!(rc, 3);
        assert_eq!(out, "hi");
    }

    #[test]
    fn run_capture_drains_large_stdout_and_stderr_without_deadlock() {
        let (code, stdout, stderr) = run_capture_streams(
            "sh",
            &[
                "-c".into(),
                "head -c 200000 /dev/zero; head -c 200000 /dev/zero >&2".into(),
            ],
            Duration::from_secs(5),
        );
        assert_eq!(code, 0);
        assert_eq!(stdout.len(), 200000);
        assert_eq!(stderr.len(), 200000);
    }

    #[test]
    fn run_capture_kills_on_timeout() {
        let start = Instant::now();
        let (rc, _) = run_capture("sleep", &["30".into()], Duration::from_millis(200));
        assert_eq!(rc, -1);
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}
