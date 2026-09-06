//! Resident agent, port of daemon.py (GLib → tokio + zbus).
//!
//! Watches the display topology and the config, owns the D-Bus service the
//! KWin script talks to, and applies per-output scales when scaling.mode
//! says so.
//!
//! Deliberately simple, like the Python original: a 2 s poll of
//! /sys/class/drm/card*-*/ (connector status + sha1 of the EDID blob). No
//! elevation, no network. Every failure path logs and keeps the loop alive —
//! a resident agent that dies on a transient error is worse than one that
//! limps.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use zbus::object_server::SignalEmitter;
use zbus::{connection, interface};

use crate::strings::t;
use crate::{config, engine, kscreen, log, strings, tray, wizard, zoom};

pub const DBUS_NAME: &str = "org.multideck.Agent";
pub const DBUS_PATH: &str = "/org/multideck/Agent";

const POLL: Duration = Duration::from_millis(2000); // sysfs topology poll
const REFRESH_DEBOUNCE: Duration = Duration::from_millis(1500); // topology settle, latest deadline wins
const OUTPUT_POLL: Duration = Duration::from_secs(5); // logical topology, even without EDID hotplug
const CONFIG_SETTLE: Duration = Duration::from_millis(700); // config.json settle after mtime change

const CONNECTOR_SYSFS: &str = "/sys/class/drm";

// ------------------------------------------------------------ plumbing

fn read_text(path: &Path) -> String {
    // A missing/unreadable sysfs file is normal during hot-plug; treat it as
    // empty exactly like the Python `_read`.
    fs::read_to_string(path).unwrap_or_default()
}

fn read_blob(path: &Path) -> Vec<u8> {
    // stat reports 0 bytes for sysfs EDID files but reading yields the real
    // blob; always read fully, never trust the size.
    fs::read(path).unwrap_or_default()
}

/// {connector: (status, sha1-of-edid)}. The EDID hash catches a dock swap
/// that keeps the same connector names; the status catches plain unplug.
fn snapshot_connectors(root: &Path) -> BTreeMap<String, (String, String)> {
    let mut snap = BTreeMap::new();
    let Ok(entries) = fs::read_dir(root) else {
        return snap; // no DRM subsystem readable: empty topology, not a crash
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Mirrors glob "card*-*/": a card prefix, a dash, then the connector.
        let Some(dash) = name.find('-') else { continue };
        if !name[..dash].starts_with("card") {
            continue;
        }
        let connector = &name[dash + 1..];
        if connector.starts_with("Writeback") {
            continue;
        }
        if !entry.path().is_dir() {
            continue;
        }
        let status = read_text(&entry.path().join("status")).trim().to_string();
        let blob = read_blob(&entry.path().join("edid"));
        let digest = if blob.is_empty() {
            String::new()
        } else {
            format!("{:x}", Sha1::digest(&blob))
        };
        snap.insert(connector.to_string(), (status, digest));
    }
    snap
}

fn mtime(path: &Path) -> Option<SystemTime> {
    path.metadata().ok().and_then(|m| m.modified().ok())
}

/// flock on agent.lock; returns the file to hold, or Ok(None) when another
/// instance owns it. Err when the lock file itself is unusable.
fn acquire_lock(path: &Path) -> io::Result<Option<File>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Ok(None);
    }
    // The pid is informational; the lock itself is what matters, so a failed
    // write is swallowed deliberately.
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    Ok(Some(file))
}

/// Debounce with "latest deadline wins" semantics (GLib's remove + re-add
/// timeout, as a pure value so it is testable without a runtime).
struct Debouncer {
    delay: Duration,
    deadline: Option<Instant>,
}

impl Debouncer {
    fn new(delay: Duration) -> Self {
        Debouncer {
            delay,
            deadline: None,
        }
    }

    /// A fresh event: pushes the deadline out, cancelling any earlier one.
    fn poke(&mut self, now: Instant) {
        self.deadline = Some(now + self.delay);
    }

    fn due(&self, now: Instant) -> bool {
        self.deadline.is_some_and(|d| now >= d)
    }

    fn clear(&mut self) {
        self.deadline = None;
    }
}

// ------------------------------------------------------------- D-Bus

/// Everything the D-Bus methods, the poll loop and the tray share. pub(crate)
/// because tray.rs reads/mutates the same state (menu snapshot, toggles).
pub(crate) struct Shared {
    pub(crate) config: Value,
    engine: engine::Engine,
    /// Master switch, flipped over D-Bus (mirrors Engine.Active).
    pub(crate) active: bool,
    /// Set once the connection exists so Changed can be emitted from anywhere.
    emitter: Option<SignalEmitter<'static>>,
    /// Keystroke zoom, fed by WindowTransitioned (port of zoom.py).
    pub(crate) zoom: Arc<zoom::ZoomController>,
    /// Live tray handle; None when headless (watcher unreachable). The tray
    /// refresh goes through ksni::Handle::update, like tray.py's LayoutUpdated.
    pub(crate) tray: Option<Arc<ksni::Handle<tray::TrayImpl>>>,
}

fn config_enabled(config: &Value) -> bool {
    config
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Port of Daemon._transition_factor. Every "don't know" answer is 1.0 —
/// doing nothing is the only honest response to unknown density.
fn transition_factor(shared: &Shared, from_output: &str, to_output: &str) -> f64 {
    if !shared.active || !config_enabled(&shared.config) {
        return 1.0;
    }
    if from_output == to_output {
        return 1.0;
    }
    let (Some(a), Some(b)) = (
        shared.engine.find(from_output),
        shared.engine.find(to_output),
    ) else {
        return 1.0;
    };
    if !shared.engine.needs_correction(a, b) {
        return 1.0;
    }
    shared.engine.transition_factor(a, b)
}

/// Port of Daemon._output_info.
fn output_info(shared: &Shared) -> String {
    let eng = &shared.engine;
    let outputs: Vec<Value> = eng
        .monitors
        .iter()
        .map(|m| {
            let ratio = eng.relative_scale(m);
            json!({
                "connector": m.connector,
                "edidBytes": m.identity.as_ref().map(|id| id.raw_length).unwrap_or(0),
                "model": m.model(),
                "stableKey": m.stable_key(),
                "resolution": [m.pixel_width(), m.pixel_height()],
                "physicalMm": [(m.width_mm * 10.0).round() / 10.0, (m.height_mm * 10.0).round() / 10.0],
                "ppi": (m.ppi() * 10.0).round() / 10.0,
                "ratio": (ratio * 10000.0).round() / 10000.0,
                "targetScale": (ratio * 100.0).round() / 100.0,
                "currentScale": m.current_scale(),
                "managed": eng.is_managed(m),
                "enabled": m.enabled(),
            })
        })
        .collect();
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "active": shared.active,
        "reference": eng.reference_monitor().map(|m| m.connector.clone()),
        "outputs": outputs,
    })
    .to_string()
}

/// Opt-in X11 correction list, minus the hard veto list. The veto always
/// wins: a process in excludedProcesses is never touched even if also listed
/// in x11CorrectionProcesses.
fn x11_list(config: &Value) -> Vec<String> {
    let ws = &config["windowScaling"];
    let excluded: Vec<String> = ws
        .get("excludedProcesses")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|p| p.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    ws.get("x11CorrectionProcesses")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter(|p| !excluded.contains(&p.to_lowercase()))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// JSON for the KWin script: which windows it may resize. See daemon.py
/// _correction_config for the mode semantics ("off" / "x11" / "all").
fn correction_config(config: &Value) -> String {
    let ws = &config["windowScaling"];
    let scaling = &config["scaling"];
    let mut excluded: Vec<String> = ws
        .get("excludedProcesses")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|p| p.to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    excluded.sort();
    excluded.dedup();
    let mode =
        if !config_enabled(config) || !ws.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
            "off"
        } else if scaling.get("mode").and_then(Value::as_str).unwrap_or("off") != "off"
            && scaling
                .get("applyPerOutputScale")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        {
            "x11"
        } else {
            "all"
        };
    json!({"mode": mode, "excluded": excluded, "x11List": x11_list(config), "options": ws})
        .to_string()
}

struct AgentIface {
    shared: Arc<Mutex<Shared>>,
}

/// The IPC contract with the KWin script
/// (linux/kwin-script/contents/code/main.js calls these verbatim, snake_case
/// here maps to CamelCase on the bus).
#[interface(name = "org.multideck.Agent1")]
impl AgentIface {
    async fn get_transition_factor(&self, from_output: &str, to_output: &str) -> f64 {
        let shared = self.shared.lock().unwrap();
        transition_factor(&shared, from_output, to_output)
    }

    async fn get_output_info(&self) -> String {
        let shared = self.shared.lock().unwrap();
        output_info(&shared)
    }

    async fn get_x11_correction_list(&self) -> Vec<String> {
        let shared = self.shared.lock().unwrap();
        x11_list(&shared.config)
    }

    async fn get_correction_config(&self) -> String {
        let shared = self.shared.lock().unwrap();
        let mut cfg = shared.config.clone();
        cfg["enabled"] = json!(shared.active && config_enabled(&cfg));
        correction_config(&cfg)
    }

    async fn get_enabled(&self) -> bool {
        let shared = self.shared.lock().unwrap();
        shared.active && config_enabled(&shared.config)
    }

    async fn window_transitioned(&self, window_class: &str, _from_output: &str, to_output: &str) {
        let shared = self.shared.lock().unwrap();
        // Zoom depends only on the destination's ratio (zoom.py's
        // on_transition ignores from_output; the KWin script sends it for
        // symmetry with GetTransitionFactor).
        shared.zoom.clone().on_transition(
            window_class,
            to_output,
            shared.active,
            &shared.config,
            &shared.engine,
        );
    }

    async fn set_enabled(&self, enabled: bool, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        {
            let mut shared = self.shared.lock().unwrap();
            shared.active = enabled;
            shared.zoom.cancel();
        }
        log::info(&format!(
            "Corrections {} via D-Bus.",
            if enabled { "enabled" } else { "disabled" }
        ));
        if let Err(ex) = Self::changed(&emitter, "enabled").await {
            log::debug(&format!("Could not emit Changed(enabled): {ex}"));
        }
        // daemon.py refreshes the tray on SetEnabled so the checkbox tracks
        // D-Bus flips too, not just tray clicks.
        tray::refresh(&self.shared).await;
    }

    #[zbus(signal)]
    async fn changed(emitter: &SignalEmitter<'_>, what: &str) -> zbus::Result<()>;
}

/// Emit Changed outside a method context (poll loop, tray). A missing emitter
/// means the connection failed at startup; the scaling job continues anyway.
pub(crate) async fn emit_changed(shared: &Arc<Mutex<Shared>>, what: &str) {
    let emitter = shared.lock().unwrap().emitter.clone();
    if let Some(emitter) = emitter {
        if let Err(ex) = AgentIface::changed(&emitter, what).await {
            log::debug(&format!("Could not emit Changed({what}): {ex}"));
        }
    }
}

// ------------------------------------------------------- polling loop

/// Port of Daemon._do_refresh: rebuild the model, apply scales in "watch"
/// mode, tell the KWin script.
async fn do_refresh(shared: &Arc<Mutex<Shared>>) {
    // Desktop commands can take seconds during hotplug; never block the
    // D-Bus executor or hold its shared mutex while waiting for them.
    let cfg = shared.lock().unwrap().config.clone();
    let engine = match tokio::task::spawn_blocking(move || engine::Engine::new(cfg)).await {
        Ok(engine) => engine,
        Err(error) => {
            log::error(&format!("Display refresh failed: {error}"));
            return;
        }
    };
    let (apply, targets) = {
        let mut guard = shared.lock().unwrap();
        guard.engine = engine;
        let scaling = &guard.config["scaling"];
        let mode = scaling.get("mode").and_then(Value::as_str).unwrap_or("off");
        let apply = guard.active
            && config_enabled(&guard.config)
            && mode == "watch"
            && scaling
                .get("applyPerOutputScale")
                .and_then(Value::as_bool)
                .unwrap_or(true);
        let targets = guard.engine.target_scales();
        if !apply {
            log::info(&format!(
                "Topology settled (scaling.mode={mode}, no apply). Targets: {}",
                if targets.is_empty() {
                    "all at target".to_string()
                } else {
                    json!(targets).to_string()
                }
            ));
        }
        (apply, targets)
    };
    if apply && !targets.is_empty() {
        match tokio::task::spawn_blocking(move || kscreen::apply_scales(&targets, false)).await {
            Ok(result) => {
                if let Some(error) = result.error {
                    log::error(&format!("Display refresh scale apply failed: {error}"));
                }
            }
            Err(error) => log::error(&format!("Display refresh task failed: {error}")),
        }
    }
    emit_changed(shared, "topology").await;
}

/// Port of Daemon._do_config_reload: swap the config, then re-evaluate the
/// watch targets — a config change can move them without any topology
/// change, otherwise the new settings only take effect on the next hotplug.
async fn do_config_reload(shared: &Arc<Mutex<Shared>>) {
    let cfg = match config::load_config_checked() {
        Ok(cfg) => cfg,
        Err(error) => {
            log::error(&format!(
                "Config reload rejected; keeping previous settings: {error}"
            ));
            return;
        }
    };
    log::configure(
        cfg.get("logLevel")
            .and_then(Value::as_str)
            .unwrap_or("Info"),
        cfg.get("logRetentionDays")
            .and_then(Value::as_i64)
            .unwrap_or(7),
    );
    strings::configure(
        cfg.get("language")
            .and_then(Value::as_str)
            .unwrap_or("auto"),
    );
    {
        let mut guard = shared.lock().unwrap();
        guard.zoom.cancel();
        guard.engine.replace_config(cfg.clone());
        guard.config = cfg;
    }
    log::info("config.json reloaded.");
    emit_changed(shared, "config").await;
    tray::refresh(shared).await;
}

async fn poll_loop(
    shared: Arc<Mutex<Shared>>,
    conn: zbus::Connection,
    name_lost: Arc<tokio::sync::Notify>,
) {
    let config_path = config::config_file();
    let mut snapshot = snapshot_connectors(Path::new(CONNECTOR_SYSFS));
    let mut output_snapshot: Vec<_> = shared
        .lock()
        .unwrap()
        .engine
        .monitors
        .iter()
        .filter_map(|m| m.output.clone())
        .collect();
    output_snapshot.sort_by(|a, b| a.name.cmp(&b.name));
    let mut next_output_poll = Instant::now() + OUTPUT_POLL;
    let mut config_mtime = mtime(&config_path);
    let mut refresh = Debouncer::new(REFRESH_DEBOUNCE);
    let mut reload = Debouncer::new(CONFIG_SETTLE);
    let our_name = conn.unique_name().map(|n| n.as_str().to_string());
    let dbus = match zbus::fdo::DBusProxy::new(&conn).await {
        Ok(proxy) => Some(proxy),
        Err(ex) => {
            // The name-lost guard is a nicety on top of the flock; without
            // the proxy we simply cannot run it.
            log::error(&format!(
                "Could not create the D-Bus proxy; name-lost guard disabled. {ex}"
            ));
            None
        }
    };

    loop {
        // Sleep until the next debounce deadline, but at most one poll
        // period. Latest deadline wins: every poke pushes it out.
        let next = [refresh.deadline, reload.deadline]
            .into_iter()
            .flatten()
            .min();
        match next {
            Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
            None => tokio::time::sleep(POLL).await,
        }
        let now = Instant::now();

        if refresh.due(now) {
            refresh.clear();
            do_refresh(&shared).await;
        }
        if reload.due(now) {
            reload.clear();
            do_config_reload(&shared).await;
            // A config change can move the targets without any topology
            // change: schedule a refresh, like daemon.py does.
            refresh.poke(Instant::now());
            continue;
        }
        if next.is_some() {
            // One debounce fired; re-evaluate before polling early.
            continue;
        }

        // The 2 s tick: topology snapshot + config mtime + name-lost guard.
        // A polling error must never kill the loop.
        let snap = snapshot_connectors(Path::new(CONNECTOR_SYSFS));
        if snap != snapshot {
            snapshot = snap;
            refresh.poke(now);
        }
        if now >= next_output_poll {
            next_output_poll = now + OUTPUT_POLL;
            match tokio::task::spawn_blocking(kscreen::query_outputs).await {
                Ok(mut outputs) if !outputs.is_empty() => {
                    outputs.sort_by(|a, b| a.name.cmp(&b.name));
                    if outputs != output_snapshot {
                        output_snapshot = outputs;
                        refresh.poke(Instant::now());
                        log::debug("Logical display topology changed; scheduling refresh.");
                    }
                }
                Ok(_) => {} // Transient KScreen failure: preserve the last observed model.
                Err(error) => log::warn(&format!("Logical topology probe failed: {error}")),
            }
        }
        let mt = mtime(&config_path);
        if mt != config_mtime {
            config_mtime = mt;
            reload.poke(now);
        }

        // The flock should make a second instance impossible; if the name is
        // lost anyway there is another agent out there and two agents must
        // never run. Polled here (cheap) instead of a NameOwnerChanged
        // stream to avoid an extra task and dependency.
        if let (Some(proxy), Some(ours)) = (&dbus, &our_name) {
            match proxy
                .get_name_owner(zbus::names::BusName::from_static_str(DBUS_NAME).unwrap())
                .await
            {
                Ok(owner) if owner.as_str() == ours => {}
                _ => {
                    log::error(&format!(
                        "Lost D-Bus name {DBUS_NAME}; another instance must own it. Stopping."
                    ));
                    name_lost.notify_one();
                    return;
                }
            }
        }
    }
}

// -------------------------------------------------------------- entry

pub fn run_daemon() -> i32 {
    let mut cfg = match config::load_config_checked() {
        Ok(cfg) => cfg,
        Err(error) => {
            log::error(&format!("Cannot start with invalid configuration: {error}"));
            return 1;
        }
    };
    let state = match config::load_state_checked() {
        Ok(state) => state,
        Err(error) => {
            log::error(&format!(
                "Cannot start with an unreadable restore point: {error}"
            ));
            return 1;
        }
    };
    log::configure(
        cfg.get("logLevel")
            .and_then(Value::as_str)
            .unwrap_or("Info"),
        cfg.get("logRetentionDays")
            .and_then(Value::as_i64)
            .unwrap_or(7),
    );
    strings::configure(
        cfg.get("language")
            .and_then(Value::as_str)
            .unwrap_or("auto"),
    );

    let lock_path: PathBuf = config::paths_data_dir().join("agent.lock");
    let lock_file = match acquire_lock(&lock_path) {
        Err(ex) => {
            log::error(&format!("Could not open the lock file. {ex}"));
            println!(
                "{}",
                t(
                    "daemon.lock_error",
                    &[
                        ("path", &lock_path.display().to_string()),
                        ("error", &ex.to_string())
                    ]
                )
            );
            return 1;
        }
        Ok(None) => {
            println!(
                "{}",
                t(
                    "daemon.already_running",
                    &[("path", &lock_path.display().to_string())]
                )
            );
            return 0;
        }
        Ok(Some(file)) => file,
    };

    // First-run setup: blocks until the wizard finishes, fails, or is
    // cancelled. A failure here must never prevent the agent from running
    // with defaults (daemon.py). run_wizard never panics on kdialog trouble;
    // it logs and returns false.
    if !state
        .get("setupCompleted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let eng = engine::Engine::new(cfg.clone());
        let mut cfg_mut = cfg.clone();
        let mut state_mut = state.clone();
        if wizard::run_wizard(&eng, &mut cfg_mut, &mut state_mut) {
            cfg = config::load_config();
            log::configure(
                cfg.get("logLevel")
                    .and_then(Value::as_str)
                    .unwrap_or("Info"),
                cfg.get("logRetentionDays")
                    .and_then(Value::as_i64)
                    .unwrap_or(7),
            );
            strings::configure(
                cfg.get("language")
                    .and_then(Value::as_str)
                    .unwrap_or("auto"),
            );
        }
    }

    let eng = engine::Engine::new(cfg.clone());
    let shared = Arc::new(Mutex::new(Shared {
        config: cfg.clone(),
        engine: eng,
        active: true,
        emitter: None,
        zoom: zoom::ZoomController::new(),
        tray: None,
    }));

    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(ex) => {
            log::error(&format!("Could not start the tokio runtime. {ex}"));
            return 1;
        }
    };
    let code = runtime.block_on(serve(shared));
    // Dropping lock_file releases the flock, like os.close(lock_fd) in the
    // Python `finally`.
    drop(lock_file);
    code
}

fn apply_scales_once(shared: &Arc<Mutex<Shared>>) {
    let targets = {
        let guard = shared.lock().unwrap();
        if !guard.active
            || !config_enabled(&guard.config)
            || !guard.config["scaling"]
                .get("applyPerOutputScale")
                .and_then(Value::as_bool)
                .unwrap_or(true)
        {
            return;
        }
        guard.engine.target_scales()
    };
    if targets.is_empty() {
        return;
    }
    let result = kscreen::apply_scales(&targets, false);
    if let Some(error) = result.error {
        log::error(&format!("Startup scale apply failed. {error}"));
    }
}

async fn serve(shared: Arc<Mutex<Shared>>) -> i32 {
    let name_lost = Arc::new(tokio::sync::Notify::new());
    let iface = AgentIface {
        shared: shared.clone(),
    };
    let conn = match connection::Builder::session()
        .map_err(|e| e.to_string())
        .and_then(|b| b.name(DBUS_NAME).map_err(|e| e.to_string()))
        .and_then(|b| b.serve_at(DBUS_PATH, iface).map_err(|e| e.to_string()))
    {
        Ok(builder) => match builder.build().await {
            Ok(conn) => conn,
            Err(ex) => {
                // Two agents must never run; if the name is taken we stop,
                // matching the Python name-lost semantics.
                log::error(&format!(
                    "Could not own D-Bus name {DBUS_NAME}; another instance must own it. {ex}"
                ));
                return 1;
            }
        },
        Err(ex) => {
            log::error(&format!("Could not set up the D-Bus connection. {ex}"));
            return 1;
        }
    };
    match SignalEmitter::new(&conn, DBUS_PATH) {
        Ok(emitter) => shared.lock().unwrap().emitter = Some(emitter),
        Err(ex) => {
            // Without the emitter the KWin script idles on Changed, but the
            // agent still does its scaling job, so keep running.
            log::error(&format!("Could not create the signal emitter. {ex}"));
        }
    }
    log::info(&format!("D-Bus service {DBUS_NAME} registered."));
    log::info(&format!(
        "Multi-Deck agent {} started (pid {}).",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ));

    let mode = shared.lock().unwrap().config["scaling"]["mode"]
        .as_str()
        .unwrap_or("off")
        .to_string();
    if mode == "once" || mode == "watch" {
        apply_scales_once(&shared);
    }

    // Tray, after the agent service is up. Optional: tray::start logs and
    // returns without a handle when the StatusNotifierWatcher is missing,
    // and the daemon keeps running headless (tray.py does the same).
    let tray_quit = Arc::new(tokio::sync::Notify::new());
    tray::start(shared.clone(), tray_quit.clone()).await;

    let poll = tokio::spawn(poll_loop(shared, conn, name_lost.clone()));

    let mut sigterm = match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        Ok(s) => Some(s),
        Err(ex) => {
            // SIGINT alone still shuts us down; a failed SIGTERM handler is
            // not worth dying for.
            log::error(&format!("Could not install the SIGTERM handler. {ex}"));
            None
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async { if let Some(s) = &mut sigterm { s.recv().await } else { std::future::pending().await } } => {}
        _ = name_lost.notified() => {}
        // Tray "Exit" — daemon.py's _quit via GLib.idle_add.
        _ = tray_quit.notified() => {}
    }
    poll.abort();
    log::info("Daemon stopping.");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_connector(root: &Path, name: &str, status: &str, edid: &[u8]) {
        let dir = root.join(format!("card0-{name}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("status"), status).unwrap();
        fs::write(dir.join("edid"), edid).unwrap();
    }

    #[test]
    fn snapshot_hashes_status_and_edid() {
        let dir = std::env::temp_dir().join(format!("multideck-snap-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fixture_connector(&dir, "DP-1", "connected\n", &[0x00, 0xFF, 0x01]);
        fixture_connector(&dir, "HDMI-A-1", "disconnected\n", &[]);
        fixture_connector(&dir, "Writeback-1", "connected\n", &[0x01]); // must be skipped

        let snap = snapshot_connectors(&dir);
        assert_eq!(snap.len(), 2);
        assert_eq!(snap["DP-1"].0, "connected");
        assert_eq!(
            snap["DP-1"].1,
            format!("{:x}", Sha1::digest([0x00, 0xFF, 0x01]))
        );
        // No EDID blob: empty digest, exactly like the Python.
        assert_eq!(
            snap["HDMI-A-1"],
            ("disconnected".to_string(), String::new())
        );

        // Same connector, swapped panel (EDID change) must be detected.
        fs::write(dir.join("card0-DP-1").join("edid"), [0x00, 0xFF, 0x02]).unwrap();
        let snap2 = snapshot_connectors(&dir);
        assert_ne!(snap, snap2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn debounce_latest_deadline_wins() {
        let t0 = Instant::now();
        let mut d = Debouncer::new(Duration::from_millis(1500));
        assert!(!d.due(t0));
        d.poke(t0);
        assert!(!d.due(t0 + Duration::from_millis(1000)));
        // A fresh event pushes the deadline out; the earlier one is gone.
        d.poke(t0 + Duration::from_millis(1000));
        assert!(!d.due(t0 + Duration::from_millis(2400)));
        assert!(d.due(t0 + Duration::from_millis(2500)));
        d.clear();
        assert!(!d.due(t0 + Duration::from_secs(60)));
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = std::env::temp_dir().join(format!("multideck-lock-{}", std::process::id()));
        let path = dir.join("agent.lock");
        let first = acquire_lock(&path)
            .unwrap()
            .expect("first instance must lock");
        // A second instance gets Ok(None), not an error.
        assert!(acquire_lock(&path).unwrap().is_none());
        // The pid is written for diagnostics.
        assert_eq!(
            fs::read_to_string(&path).unwrap().trim(),
            std::process::id().to_string()
        );
        drop(first);
        assert!(acquire_lock(&path).unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn x11_list_veto_wins() {
        let cfg = json!({"windowScaling": {
            "x11CorrectionProcesses": ["Steam", "spotify"],
            "excludedProcesses": ["steam"],
        }});
        assert_eq!(x11_list(&cfg), vec!["spotify".to_string()]);
    }

    #[test]
    fn correction_config_modes() {
        // scaling off → Windows approach: correct everything.
        let cfg = json!({"windowScaling": {"enabled": true}, "scaling": {"mode": "off"}});
        assert_eq!(
            serde_json::from_str::<Value>(&correction_config(&cfg)).unwrap()["mode"],
            "all"
        );
        // compositor scaling in effect → X11 opt-in list only.
        let cfg = json!({"windowScaling": {"enabled": true}, "scaling": {"mode": "watch"}});
        assert_eq!(
            serde_json::from_str::<Value>(&correction_config(&cfg)).unwrap()["mode"],
            "x11"
        );
        // windowScaling disabled → nothing.
        let cfg = json!({"windowScaling": {"enabled": false}, "scaling": {"mode": "watch"}});
        assert_eq!(
            serde_json::from_str::<Value>(&correction_config(&cfg)).unwrap()["mode"],
            "off"
        );
    }
}

#[cfg(test)]
mod introspection_tests {
    use super::*;
    use zbus::object_server::Interface;

    /// The KWin script calls these members verbatim; pin the served
    /// interface to the Python DBUS_XML contract.
    #[test]
    fn interface_matches_python_contract() {
        let shared = Arc::new(Mutex::new(Shared {
            config: serde_json::json!({}),
            engine: crate::engine::Engine::build(
                serde_json::json!({}),
                Default::default(),
                Default::default(),
            ),
            active: true,
            emitter: None,
            zoom: crate::zoom::ZoomController::new(),
            tray: None,
        }));
        let mut xml = String::new();
        AgentIface { shared }.introspect_to_writer(&mut xml, 0);
        for needle in [
            r#"<interface name="org.multideck.Agent1">"#,
            r#"<method name="GetTransitionFactor">"#,
            r#"<method name="GetOutputInfo">"#,
            r#"<method name="GetX11CorrectionList">"#,
            r#"<method name="GetCorrectionConfig">"#,
            r#"<method name="GetEnabled">"#,
            r#"<method name="WindowTransitioned">"#,
            r#"<method name="SetEnabled">"#,
            r#"<signal name="Changed">"#,
            // zbus does not name out-args; the names in the Python XML are
            // metadata only, what the wire carries is the type.
            r#"<arg type="d" direction="out"/>"#,
            r#"<arg type="as" direction="out"/>"#,
            r#"<arg type="b" direction="out"/>"#,
            r#"<arg name="what" type="s"/>"#,
        ] {
            assert!(
                xml.contains(needle),
                "missing in introspection XML: {needle}\n{xml}"
            );
        }
    }
}
