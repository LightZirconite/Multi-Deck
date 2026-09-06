//! Deployment, teardown and diagnostics, port of install.py — the Linux
//! counterpart of SystemIntegration.cs's install/backup/restore duties.
//!
//! Single source of truth for `install` / `uninstall` / `purge` /
//! `diagnose`. No root, no network. Uninstall honours the restorability
//! rule: recorded original scales are reapplied before anything is removed.
//!
//! Two deliberate deviations from the Python deploy, both consequences of
//! the port being a single self-contained binary:
//! - Python copies the package directory and writes a `multideck-run`
//!   launcher that sets PYTHONPATH. Here the installed copy **is** the
//!   binary: `~/.local/share/Multi-Deck/bin/multideck`, no launcher, and
//!   autostart points straight at it.
//! - The KWin script is embedded into the binary with include_str! (the
//!   sources of truth stay in linux/kwin-script/) and extracted to a temp
//!   dir at install time, because kpackagetool6 needs a real directory
//!   path. This keeps single-binary distribution working from anywhere.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::strings::t;
use crate::wizard::run_capture;
use crate::{config, engine, kscreen, log, wizard};

pub const KWIN_SCRIPT_ID: &str = "multideck";

// Embedded KWin script (see module docs for why). The canonical sources are
// linux/kwin-script/; the relative paths resolve against this file.
const KWIN_METADATA: &str = include_str!("../../linux/kwin-script/metadata.json");
const KWIN_MAIN_JS: &str = include_str!("../../linux/kwin-script/contents/code/main.js");

/// `$XDG_DATA_HOME/Multi-Deck/bin` — where the installed binary lives.
pub fn bin_dir() -> PathBuf {
    config::paths_data_dir().join("bin")
}

pub fn installed_binary() -> PathBuf {
    bin_dir().join(KWIN_SCRIPT_ID)
}

/// `$XDG_DATA_HOME/kwin/scripts` — where kpackagetool6 puts KWin scripts.
/// Honors XDG_DATA_HOME, so a redirected test never sees the real install.
pub fn kwin_scripts_dir() -> PathBuf {
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default();
            home.join(".local").join("share")
        });
    data_home.join("kwin").join("scripts")
}

// --------------------------------------------------------- argv builders
//
// Pure, so tests pin the exact command lines without spawning kpackagetool6
// / kwriteconfig6 / qdbus6 (all of which would touch the live session).

pub fn kpackage_install_args(script_src: &Path, upgrade: bool) -> Vec<String> {
    vec![
        "kpackagetool6".into(),
        "-t".into(),
        "KWin/Script".into(),
        if upgrade { "-u".into() } else { "-i".into() },
        script_src.display().to_string(),
    ]
}

pub fn kpackage_remove_args() -> Vec<String> {
    vec![
        "kpackagetool6".into(),
        "-t".into(),
        "KWin/Script".into(),
        "-r".into(),
        KWIN_SCRIPT_ID.into(),
    ]
}

#[cfg(test)]
pub fn kpackage_show_args() -> Vec<String> {
    vec![
        "kpackagetool6".into(),
        "-t".into(),
        "KWin/Script".into(),
        "-s".into(),
        KWIN_SCRIPT_ID.into(),
    ]
}

pub fn kwriteconfig_args(enabled: bool) -> Vec<String> {
    vec![
        "kwriteconfig6".into(),
        "--file".into(),
        "kwinrc".into(),
        "--group".into(),
        "Plugins".into(),
        "--key".into(),
        format!("{KWIN_SCRIPT_ID}Enabled"),
        if enabled {
            "true".into()
        } else {
            "false".into()
        },
    ]
}

pub fn kwin_reconfigure_args() -> Vec<String> {
    vec![
        "qdbus6".into(),
        "org.kde.KWin".into(),
        "/KWin".into(),
        "reconfigure".into(),
    ]
}

pub fn kwin_script_loaded_args() -> Vec<String> {
    vec![
        "qdbus6".into(),
        "org.kde.KWin".into(),
        "/Scripting".into(),
        "org.kde.kwin.Scripting.isScriptLoaded".into(),
        KWIN_SCRIPT_ID.into(),
    ]
}

fn run(args: &[String], timeout_secs: u64) -> (i32, String) {
    run_capture(&args[0], &args[1..], Duration::from_secs(timeout_secs))
}

// --------------------------------------------------------------- install

/// Copy the running binary into `bin_dir`. Returns the destination path.
pub fn deploy_binary(bin_dir: &Path) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    fs::create_dir_all(bin_dir)?;
    let dest = bin_dir.join(KWIN_SCRIPT_ID);
    let bytes = fs::read(&exe)?;
    // The Python installer used this exact path for its package directory.
    // Preserve it during migration and roll back if publishing fails.
    let legacy_backup = if fs::symlink_metadata(&dest).is_ok_and(|m| m.is_dir()) {
        let backup_root = bin_dir.join(format!("python-migration-{}", std::process::id()));
        fs::create_dir(&backup_root)?;
        let backup = backup_root.join(KWIN_SCRIPT_ID);
        fs::rename(&dest, &backup)?;
        Some(backup)
    } else {
        None
    };
    // Publish a new inode: overwriting a running executable fails with
    // ETXTBSY, including when reinstalling from the installed binary itself.
    if let Err(error) = config::atomic_write(&dest, &bytes, 0o755) {
        if let Some(backup) = &legacy_backup {
            if !dest.exists() {
                fs::rename(backup, &dest).map_err(|rollback| {
                    io::Error::other(format!(
                        "{error}; migration rollback failed: {rollback}; legacy package: {}",
                        backup.display()
                    ))
                })?;
            }
        }
        return Err(error);
    }
    if let Some(backup) = legacy_backup {
        let launcher = bin_dir.join("multideck-run");
        if launcher.is_file() {
            fs::copy(&launcher, backup.parent().unwrap().join("multideck-run"))?;
            config::atomic_write(
                &launcher,
                b"#!/bin/sh\nhere=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd) || exit 1\nexec \"$here/multideck\" \"$@\"\n",
                0o755,
            )?;
        }
        log::info(&format!(
            "Preserved legacy Python package at {}",
            backup.display()
        ));
    }
    // fs::copy keeps the source permissions, but a target/debug binary could
    // in principle be non-executable; make it explicit.
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
    Ok(dest)
}

/// Write the embedded KWin script tree under `dest_root` and return the
/// script directory (the path kpackagetool6 installs from).
pub fn extract_kwin_script(dest_root: &Path) -> io::Result<PathBuf> {
    let dir = dest_root.join("multideck-kwin-script");
    fs::create_dir_all(dir.join("contents").join("code"))?;
    fs::write(dir.join("metadata.json"), KWIN_METADATA)?;
    fs::write(
        dir.join("contents").join("code").join("main.js"),
        KWIN_MAIN_JS,
    )?;
    Ok(dir)
}

/// Deploy the binary, install/upgrade + enable the KWin script, register
/// autostart. Never touches display scales.
pub fn install(out: &mut dyn FnMut(&str)) -> bool {
    // The Python and Rust agents share the same lock and IPC name. Stop the
    // old resident process so the next launch actually uses the new binary.
    if !stop_daemon(false, out) {
        return false;
    }
    let mut ok = true;

    // 1. Deploy the binary.
    let bin_dir = bin_dir();
    let dest = match deploy_binary(&bin_dir) {
        Ok(dest) => {
            out(&t(
                "install.deployed",
                &[("path", &bin_dir.display().to_string())],
            ));
            dest
        }
        Err(ex) => {
            log::error(&format!("Package deployment failed. {ex}"));
            out(&t("install.failed", &[("error", &ex.to_string())]));
            return false;
        }
    };

    // 2. KWin script: extract the embedded copy, upgrade when already
    // installed, install otherwise. The temp dir must live until
    // kpackagetool6 returns; it is removed afterwards (best effort).
    let extract_root =
        std::env::temp_dir().join(format!("multideck-install-{}", std::process::id()));
    let script_src = match extract_kwin_script(&extract_root) {
        Ok(dir) => dir,
        Err(ex) => {
            log::error(&format!("Could not extract the KWin script. {ex}"));
            out(&t("install.failed", &[("error", &ex.to_string())]));
            return false;
        }
    };
    let already = kwin_scripts_dir().join(KWIN_SCRIPT_ID).is_dir();
    let (rc, output) = run(&kpackage_install_args(&script_src, already), 30);
    let _ = fs::remove_dir_all(&extract_root);
    if rc != 0 {
        ok = false;
        log::error(&format!("kpackagetool6 failed: {output}"));
    }
    let detail = output.lines().last().unwrap_or("?");
    out(&t("install.kwin_script", &[("detail", detail)]));
    // Reconfigure does not replace an already loaded script's JavaScript.
    // Explicitly unload our plugin after a successful package update, so
    // reconfigure executes the new embedded source in this same session.
    if ok {
        let (rc, loaded) = run(&kwin_script_loaded_args(), 10);
        if rc == 0 && loaded.trim() == "true" {
            let args = vec![
                "qdbus6".into(),
                "org.kde.KWin".into(),
                "/Scripting".into(),
                "org.kde.kwin.Scripting.unloadScript".into(),
                KWIN_SCRIPT_ID.into(),
            ];
            let (rc, reply) = run(&args, 10);
            if rc != 0 || reply.trim() != "true" {
                log::error(&format!(
                    "Could not unload the previous KWin script: {reply}"
                ));
                ok = false;
            }
        }
    }
    // Enable + reload (no-op outside a KWin session; still correct then).
    let (rc, output) = run(&kwriteconfig_args(true), 30);
    if rc != 0 {
        log::error(&format!("Could not enable KWin script: {output}"));
        ok = false;
    }
    let (rc, _) = run(&kwin_reconfigure_args(), 10);
    if rc != 0 {
        // KWin not reachable (e.g. running from a TTY): the script is
        // enabled in kwinrc and will load at the next login.
        log::info("KWin reconfigure skipped (not reachable).");
    }

    // 3. Autostart, pointing at the installed binary.
    let autostart = wizard::autostart_file();
    if wizard::install_autostart(&autostart, &dest.display().to_string()).is_err() {
        ok = false;
    }
    out(&t(
        "install.autostart",
        &[("path", &autostart.display().to_string())],
    ));

    out(&t(
        if ok {
            "install.done"
        } else {
            "install.done_with_errors"
        },
        &[],
    ));
    ok
}

// ------------------------------------------------------------- uninstall

/// Pid of the running agent, or None. The flock is the source of truth: a
/// stale pid in an unlocked file means nothing. Parameterized on the lock
/// path so tests never probe the real one.
pub fn daemon_pid_at(lock_path: &Path) -> Option<u32> {
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(lock_path)
        .ok()?;
    let fd = file.as_raw_fd();
    // A free lock means no daemon holds it, regardless of the pid written.
    if unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        unsafe { libc::flock(fd, libc::LOCK_UN) };
        return None;
    }
    let mut text = String::new();
    use std::io::Read;
    let mut file = file;
    if file.read_to_string(&mut text).is_err() {
        return None;
    }
    text.trim().parse::<u32>().ok().filter(|pid| *pid > 0)
}

pub fn daemon_pid() -> Option<u32> {
    daemon_pid_at(&config::paths_data_dir().join("agent.lock"))
}

fn stop_daemon(dry_run: bool, out: &mut dyn FnMut(&str)) -> bool {
    let Some(pid) = daemon_pid() else {
        out(&t("uninstall.not_running", &[]));
        return true;
    };
    if dry_run {
        out(&t("uninstall.would_stop", &[("pid", &pid.to_string())]));
        return true;
    }
    // SIGTERM releases the resident lock; restoration is an explicit step below.
    if unsafe { libc::kill(pid as i32, libc::SIGTERM) } != 0 {
        log::warn(&format!(
            "Could not signal pid {pid}: {}",
            io::Error::last_os_error()
        ));
    }
    // Up to 3 s for a clean exit, like install.py.
    for _ in 0..30 {
        if daemon_pid().is_none() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if daemon_pid().is_some() {
        out("Agent did not stop; nothing will be removed. Retry after exiting the agent.");
        return false;
    }
    out(&t("uninstall.stopped", &[("pid", &pid.to_string())]));
    true
}

pub fn uninstall(purge: bool, dry_run: bool, out: &mut dyn FnMut(&str)) -> bool {
    if !stop_daemon(dry_run, out) {
        return false;
    }
    // Restore before removing any recovery mechanism, and retain all files
    // if the compositor rejects restoration.
    let result = kscreen::restore_scales(dry_run);
    if let Some(error) = &result.error {
        out(&t("install.failed", &[("error", error)]));
        return false;
    }
    let mut ok = true;

    let autostart = wizard::autostart_file();
    if dry_run {
        out(&t(
            "uninstall.would_remove",
            &[("path", &autostart.display().to_string())],
        ));
    } else {
        wizard::remove_autostart(&autostart);
        out(&t("uninstall.autostart_removed", &[]));
    }

    // Disable first, so a running KWin drops the script before its files go.
    let remove = kpackage_remove_args();
    if dry_run {
        out(&format!("dry-run: {}", remove.join(" ")));
    } else {
        if run(&kwriteconfig_args(false), 30).0 != 0 {
            ok = false;
        }
        run(&kwin_reconfigure_args(), 10);
        let (rc, output) = run(&remove, 30);
        if rc == 0 {
            out(&t("uninstall.kwin_removed", &[]));
        } else {
            ok = false;
            out(&t("install.failed", &[("error", &output)]));
        }
    }

    // Restorability: put the recorded original scales back before leaving.
    // kscreen::restore_scales honors dry_run, so a dry uninstall never
    // reconfigures the live session.
    if !result.saved.is_empty() {
        if !result.command.is_empty() {
            let verb = t(
                if dry_run {
                    "uninstall.would_restore"
                } else {
                    "uninstall.restored"
                },
                &[],
            );
            let changes: Vec<String> = result
                .saved
                .iter()
                .map(|(n, s)| format!("{n} -> {s:.2}"))
                .collect();
            out(&format!("{verb}: {}", changes.join(", ")));
        } else {
            out(&t("restore.up_to_date", &[]));
        }
    } else {
        out(&t("restore.empty", &[]));
    }

    if purge && ok {
        // Config dir = parent of config.json; data dir holds state and logs.
        let config_dir = config::config_file()
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        for path in [config_dir, config::paths_data_dir()] {
            if dry_run {
                out(&t(
                    "uninstall.would_remove",
                    &[("path", &path.display().to_string())],
                ));
            } else {
                match fs::remove_dir_all(&path) {
                    Ok(()) => out(&t(
                        "uninstall.removed",
                        &[("path", &path.display().to_string())],
                    )),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {} // Already absent.
                    Err(e) => {
                        out(&t("install.failed", &[("error", &e.to_string())]));
                        ok = false;
                    }
                }
            }
        }
    }
    if ok {
        out(&t("uninstall.done", &[]));
    }
    ok
}

// -------------------------------------------------------------- diagnose

fn read_text_lossy(path: &Path, limit: usize) -> String {
    match fs::read(path) {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            text.chars().take(limit).collect()
        }
        Err(ex) => format!("(unreadable: {ex})"),
    }
}

/// Everything diagnose has to probe from the live system; gathered once and
/// handed to build_report so the report itself is a pure, testable function.
pub struct SysInfo {
    pub os: String,
    pub kernel: String,
    pub plasma: String,
    pub session: String,
    pub daemon_pid: Option<u32>,
    pub kwin_script_loaded: String,
}

pub fn gather_sysinfo() -> SysInfo {
    let (_, os) = run(
        &[
            "sh".into(),
            "-c".into(),
            ". /etc/os-release && echo $PRETTY_NAME".into(),
        ],
        30,
    );
    let (_, kernel) = run(&["uname".into(), "-r".into()], 30);
    let (_, plasma) = run(&["plasmashell".into(), "--version".into()], 10);
    let (_, loaded) = run(&kwin_script_loaded_args(), 10);
    SysInfo {
        os,
        kernel,
        plasma,
        session: std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".to_string()),
        daemon_pid: daemon_pid(),
        kwin_script_loaded: loaded,
    }
}

/// Markdown report, mirror of install.py's diagnose. Pure: the caller
/// supplies the probed facts and the file contents.
pub fn build_report(
    now: &str,
    sys: &SysInfo,
    eng: &engine::Engine,
    config_text: &str,
    state_text: &str,
    log_lines: &[String],
) -> String {
    let daemon = match sys.daemon_pid {
        Some(pid) => format!("running (pid {pid})"),
        None => "not running".to_string(),
    };
    let reference = eng
        .reference_monitor()
        .map(|m| m.describe())
        .unwrap_or_else(|| "none".to_string());
    let mut lines = vec![
        format!("# Multi-Deck diagnostics — {now}"),
        String::new(),
        "## System".to_string(),
        String::new(),
        format!("- Multi-Deck: {}", env!("CARGO_PKG_VERSION")),
        format!("- OS: {}", sys.os),
        format!("- Kernel: {}", sys.kernel),
        format!("- Plasma: {}", if sys.plasma.is_empty() { "unknown" } else { &sys.plasma }),
        format!("- Session: {}", sys.session),
        String::new(),
        "## Status".to_string(),
        String::new(),
        format!("- Daemon: {daemon}"),
        format!("- KWin script loaded: {}", if sys.kwin_script_loaded.is_empty() { "unknown" } else { &sys.kwin_script_loaded }),
        format!("- Reference: {reference}"),
        String::new(),
        "## Displays".to_string(),
        String::new(),
        "| Connector | Model | Stable key | Resolution | Physical (mm) | PPI | Ratio | Target | Current | Managed | Enabled |".to_string(),
        "|---|---|---|---|---|---|---|---|---|---|---|".to_string(),
    ];
    // Python prints bools as True/False; the report table mirrors that.
    let py_bool = |b: bool| if b { "True" } else { "False" };
    for m in &eng.monitors {
        let ratio = eng.relative_scale(m);
        lines.push(format!(
            "| {} | {} | `{}` | {}x{} | {:.0}x{:.0} | {:.1} | {ratio:.3} | {ratio:.2} | {:.2} | {} | {} |",
            m.connector,
            m.model(),
            m.stable_key(),
            m.pixel_width(),
            m.pixel_height(),
            m.width_mm,
            m.height_mm,
            m.ppi(),
            m.current_scale(),
            py_bool(eng.is_managed(m)),
            py_bool(m.enabled()),
        ));
    }
    lines.extend([
        String::new(),
        "## config.json".to_string(),
        String::new(),
        "```json".to_string(),
        config_text.to_string(),
        "```".to_string(),
        String::new(),
        "## state.json".to_string(),
        String::new(),
        "```json".to_string(),
        state_text.to_string(),
        "```".to_string(),
        String::new(),
        "## Log (last 200 lines)".to_string(),
        String::new(),
        "```".to_string(),
    ]);
    lines.extend(log_lines.iter().cloned());
    lines.extend(["```".to_string(), String::new()]);
    lines.join("\n")
}

/// Write the Markdown report under the data dir; returns the path ("" on
/// failure). Read-only apart from writing the report itself.
pub fn diagnose(out: &mut dyn FnMut(&str)) -> String {
    let cfg = config::load_config();
    let eng = engine::Engine::new(cfg);
    let sys = gather_sysinfo();

    let config_text = read_text_lossy(&config::config_file(), 100_000);
    let state_text = read_text_lossy(&config::state_file(), 100_000);
    let today = chrono::Local::now().date_naive();
    let log_text = read_text_lossy(
        &log::log_dir_path().join(format!("multideck-{today}.log")),
        100_000,
    );
    let all: Vec<String> = log_text.lines().map(str::to_string).collect();
    let tail = if all.len() > 200 {
        &all[all.len() - 200..]
    } else {
        &all[..]
    };

    let now = chrono::Local::now();
    let report = build_report(
        &now.format("%Y-%m-%dT%H:%M:%S").to_string(),
        &sys,
        &eng,
        &config_text,
        &state_text,
        tail,
    );

    let stamp = now.format("%Y%m%d-%H%M%S");
    let data_dir = config::paths_data_dir();
    let path = data_dir.join(format!("multideck-diagnose-{stamp}.md"));
    let result = fs::create_dir_all(&data_dir).and_then(|()| fs::write(&path, &report));
    match result {
        Ok(()) => {
            out(&t(
                "diagnose.written",
                &[("path", &path.display().to_string())],
            ));
            path.display().to_string()
        }
        Err(ex) => {
            log::error(&format!("Could not write the diagnostics report. {ex}"));
            out(&t("install.failed", &[("error", &ex.to_string())]));
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::Write;

    use crate::edid;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("multideck-install-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn kpackage_args_match_python() {
        assert_eq!(
            kpackage_install_args(Path::new("/tmp/script"), false),
            vec!["kpackagetool6", "-t", "KWin/Script", "-i", "/tmp/script"]
        );
        assert_eq!(
            kpackage_install_args(Path::new("/tmp/script"), true),
            vec!["kpackagetool6", "-t", "KWin/Script", "-u", "/tmp/script"]
        );
        assert_eq!(
            kpackage_remove_args(),
            vec!["kpackagetool6", "-t", "KWin/Script", "-r", "multideck"]
        );
        assert_eq!(
            kpackage_show_args(),
            vec!["kpackagetool6", "-t", "KWin/Script", "-s", "multideck"]
        );
    }

    #[test]
    fn kwriteconfig_and_qdbus_args_match_python() {
        assert_eq!(
            kwriteconfig_args(true),
            vec![
                "kwriteconfig6",
                "--file",
                "kwinrc",
                "--group",
                "Plugins",
                "--key",
                "multideckEnabled",
                "true"
            ]
        );
        assert_eq!(
            kwriteconfig_args(false),
            vec![
                "kwriteconfig6",
                "--file",
                "kwinrc",
                "--group",
                "Plugins",
                "--key",
                "multideckEnabled",
                "false"
            ]
        );
        assert_eq!(
            kwin_reconfigure_args(),
            vec!["qdbus6", "org.kde.KWin", "/KWin", "reconfigure"]
        );
        assert_eq!(
            kwin_script_loaded_args(),
            vec![
                "qdbus6",
                "org.kde.KWin",
                "/Scripting",
                "org.kde.kwin.Scripting.isScriptLoaded",
                "multideck"
            ]
        );
    }

    #[test]
    fn embedded_script_matches_source_tree() {
        // The embedded copies must be byte-identical to linux/kwin-script/,
        // otherwise the installed script silently diverges.
        let meta = fs::read_to_string("../linux/kwin-script/metadata.json").unwrap();
        let js = fs::read_to_string("../linux/kwin-script/contents/code/main.js").unwrap();
        assert_eq!(KWIN_METADATA, meta);
        assert_eq!(KWIN_MAIN_JS, js);
    }

    #[test]
    fn extract_kwin_script_writes_tree() {
        let dir = temp_dir("extract");
        let script = extract_kwin_script(&dir).unwrap();
        assert_eq!(
            fs::read_to_string(script.join("metadata.json")).unwrap(),
            KWIN_METADATA
        );
        assert_eq!(
            fs::read_to_string(script.join("contents").join("code").join("main.js")).unwrap(),
            KWIN_MAIN_JS
        );
        // metadata must carry the top-level X-Plasma-API key (AGENTS.md:
        // inside KPlugin the script silently never loads).
        let meta: serde_json::Value = serde_json::from_str(KWIN_METADATA).unwrap();
        assert_eq!(meta["X-Plasma-API"], "javascript");
        assert_eq!(meta["KPlugin"]["Id"], "multideck");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_binary_copies_current_exe() {
        let dir = temp_dir("deploy");
        let dest = deploy_binary(&dir).unwrap();
        assert_eq!(dest, dir.join("multideck"));
        assert!(dest.exists());
        let mode = fs::metadata(&dest).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "installed binary must be executable");
        // Same size as the running test binary: a real copy, not a stub.
        assert_eq!(
            fs::metadata(&dest).unwrap().len(),
            fs::metadata(std::env::current_exe().unwrap())
                .unwrap()
                .len()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deploy_binary_migrates_python_package_without_losing_files() {
        let dir = temp_dir("deploy-python");
        fs::create_dir_all(dir.join("multideck")).unwrap();
        fs::write(dir.join("multideck/__main__.py"), "legacy source").unwrap();
        fs::write(dir.join("multideck-run"), "legacy launcher").unwrap();
        let dest = deploy_binary(&dir).unwrap();
        assert!(dest.is_file());
        let backup = dir.join(format!("python-migration-{}", std::process::id()));
        assert_eq!(
            fs::read_to_string(backup.join("multideck/__main__.py")).unwrap(),
            "legacy source"
        );
        deploy_binary(&dir).unwrap();
        assert!(backup.join("multideck/__main__.py").is_file());
        assert_eq!(
            fs::read_to_string(backup.join("multideck-run")).unwrap(),
            "legacy launcher"
        );
        assert!(fs::read_to_string(dir.join("multideck-run"))
            .unwrap()
            .contains("exec \"$here/multideck\""));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn daemon_pid_at_honours_the_flock() {
        let dir = temp_dir("lock");
        let lock = dir.join("agent.lock");
        // No lock file at all: no daemon.
        assert_eq!(daemon_pid_at(&lock), None);
        // A pid in an *unlocked* file means nothing (install.py's rule).
        fs::write(&lock, "12345\n").unwrap();
        assert_eq!(daemon_pid_at(&lock), None);
        // Held flock: the pid becomes authoritative.
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock)
            .unwrap();
        assert_eq!(
            unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        writeln!(&held, "4242").unwrap();
        assert_eq!(daemon_pid_at(&lock), Some(4242));
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    fn fixture_engine() -> engine::Engine {
        let outputs = HashMap::from([
            (
                "DP-1".to_string(),
                kscreen::KscreenOutput {
                    name: "DP-1".into(),
                    enabled: true,
                    connected: true,
                    scale: 1.0,
                    mode_width: 1920,
                    mode_height: 1080,
                    ..Default::default()
                },
            ),
            (
                "DP-2".to_string(),
                kscreen::KscreenOutput {
                    name: "DP-2".into(),
                    enabled: true,
                    connected: true,
                    scale: 1.0,
                    mode_width: 2560,
                    mode_height: 1440,
                    ..Default::default()
                },
            ),
        ]);
        let ids = HashMap::from([
            (
                "DP-1".to_string(),
                edid::EdidInfo {
                    connector: "DP-1".into(),
                    manufacturer: "ACR".into(),
                    product_code: "0001".into(),
                    serial: "S1".into(),
                    model: "CoarseMon".into(),
                    width_mm: 597.0,
                    height_mm: 336.0,
                    ..Default::default()
                },
            ),
            (
                "DP-2".to_string(),
                edid::EdidInfo {
                    connector: "DP-2".into(),
                    manufacturer: "ACR".into(),
                    product_code: "0002".into(),
                    serial: "S2".into(),
                    model: "DenseMon".into(),
                    width_mm: 597.0,
                    height_mm: 336.0,
                    ..Default::default()
                },
            ),
        ]);
        engine::Engine::build(serde_json::json!({}), outputs, ids)
    }

    #[test]
    fn build_report_renders_all_sections() {
        let sys = SysInfo {
            os: "Fedora Linux 41".into(),
            kernel: "6.11.0".into(),
            plasma: "plasmashell 6.2.0".into(),
            session: "wayland".into(),
            daemon_pid: Some(4242),
            kwin_script_loaded: "true".into(),
        };
        let eng = fixture_engine();
        let log_lines = vec!["10:00:00.000  INFO    started".to_string()];
        let report = build_report(
            "2026-08-21T10:00:00",
            &sys,
            &eng,
            "{\"a\": 1}",
            "{\"b\": 2}",
            &log_lines,
        );

        assert!(report.starts_with("# Multi-Deck diagnostics — 2026-08-21T10:00:00\n"));
        assert!(report.contains("- Multi-Deck: "));
        assert!(report.contains("- OS: Fedora Linux 41"));
        assert!(report.contains("- Kernel: 6.11.0"));
        assert!(report.contains("- Plasma: plasmashell 6.2.0"));
        assert!(report.contains("- Session: wayland"));
        assert!(report.contains("- Daemon: running (pid 4242)"));
        assert!(report.contains("- KWin script loaded: true"));
        // DP-1 is the coarser display, hence the reference.
        assert!(report.contains("- Reference: CoarseMon"));
        // One table row per monitor, with stable keys and ratios.
        assert!(report.contains("| DP-1 | CoarseMon | `ACR0001#S1` | 1920x1080 | 597x336 |"));
        assert!(report.contains("| DP-2 | DenseMon | `ACR0002#S2` | 2560x1440 | 597x336 |"));
        assert!(report.contains("1.333 | 1.33 |"));
        // Python bool rendering in the table.
        assert!(report.contains("| True | True |"));
        assert!(report.contains("```json\n{\"a\": 1}\n```"));
        assert!(report.contains("```json\n{\"b\": 2}\n```"));
        assert!(report.contains("10:00:00.000  INFO    started"));
    }

    #[test]
    fn build_report_handles_no_daemon_and_no_reference() {
        let sys = SysInfo {
            os: String::new(),
            kernel: String::new(),
            plasma: String::new(),
            session: "unknown".into(),
            daemon_pid: None,
            kwin_script_loaded: String::new(),
        };
        let eng = engine::Engine::build(serde_json::json!({}), HashMap::new(), HashMap::new());
        let report = build_report("now", &sys, &eng, "", "", &[]);
        assert!(report.contains("- Daemon: not running"));
        assert!(report.contains("- KWin script loaded: unknown"));
        assert!(report.contains("- Plasma: unknown"));
        assert!(report.contains("- Reference: none"));
    }
}
