//! Application zoom via synthesized keystrokes, port of zoom.py
//! (itself a port of ZoomController.cs).
//!
//! Triggered by the KWin script calling WindowTransitioned over D-Bus.
//! Matches the window class against config zoom.profiles, picks the ladder
//! entry closest to the destination's correction, and types the
//! application's own zoom chords through ydotool.
//!
//! Kept deliberately conservative like the Python original:
//!
//! - SafeToSend (a): the target window class must still own the active
//!   window, checked with kdotool. Unverifiable means abort — the safe
//!   direction.
//! - SafeToSend (b): "never type while the user physically holds a
//!   modifier". Wayland hides input state from unprivileged clients, but on
//!   this machine /dev/input/event* is group/ACL-readable, so modifier state
//!   is queried directly with EVIOCGKEY. When no input device is readable
//!   zoom aborts: an unobservable modifier can merge with a synthesized chord.
//! - The sequence runs on a tokio task (ydotool subprocesses block on a
//!   socket round-trip). 140 ms settle before the reset chord,
//!   zoom.keyDelayMs between presses, guards re-checked before every press.

use std::collections::HashMap;
use std::fs::{self, File};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::process::Command;

use crate::{engine, log};

// evdev key codes (linux/input-event-codes.h), QWERTY base.
fn keycode(name: &str) -> Option<u16> {
    Some(match name {
        "escape" => 1,
        "enter" => 28,
        "tab" => 15,
        "space" => 57,
        "backspace" => 14,
        "minus" => 12,
        "equal" => 13,
        "comma" => 51,
        "period" => 52,
        "up" => 103,
        "down" => 108,
        "left" => 105,
        "right" => 106,
        "1" => 2,
        "2" => 3,
        "3" => 4,
        "4" => 5,
        "5" => 6,
        "6" => 7,
        "7" => 8,
        "8" => 9,
        "9" => 10,
        "0" => 11,
        "q" => 16,
        "w" => 17,
        "e" => 18,
        "r" => 19,
        "t" => 20,
        "y" => 21,
        "u" => 22,
        "i" => 23,
        "o" => 24,
        "p" => 25,
        "a" => 30,
        "s" => 31,
        "d" => 32,
        "f" => 33,
        "g" => 34,
        "h" => 35,
        "j" => 36,
        "k" => 37,
        "l" => 38,
        "z" => 44,
        "x" => 45,
        "c" => 46,
        "v" => 47,
        "b" => 48,
        "n" => 49,
        "m" => 50,
        "numpad0" => 82,
        "numpad1" => 79,
        "numpad2" => 80,
        "numpad3" => 81,
        "numpad4" => 75,
        "numpad5" => 76,
        "numpad6" => 77,
        "numpad7" => 71,
        "numpad8" => 72,
        "numpad9" => 73,
        _ => return None,
    })
}

fn modifier_code(name: &str) -> Option<u16> {
    Some(match name {
        "ctrl" | "control" => 29,
        "alt" => 56,
        "shift" => 42,
        "super" | "meta" | "win" => 125,
        _ => return None,
    })
}

/// Modifier bits for the EVIOCGKEY guard: both left and right variants.
const MODIFIER_HELD_CODES: [u16; 8] = [29, 97, 56, 100, 42, 54, 125, 126];

const KEY_MAX_BYTES: usize = 96; // KEY_MAX is 0x2ff -> 768 bits

/// _IOR('E', 0x18, 96) — direction read, type 'E', nr 0x18 (EVIOCGKEY).
/// Same layout on every 64-bit Linux (x86_64 included): the generic ioctl
/// encoding puts dir in bits 30-31, size in bits 16-29, type in 8-15.
const EVIOCGKEY: libc::c_ulong =
    (2 << 30) | ((KEY_MAX_BYTES as libc::c_ulong) << 16) | (0x45 << 8) | 0x18;

/// "ctrl+numpad0" -> ([29], 82). None when any part is unknown.
pub fn parse_chord(chord: &str) -> Option<(Vec<u16>, u16)> {
    let parts: Vec<String> = chord
        .split('+')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();
    let (key_name, mod_names) = parts.split_last()?;
    let mut mods = Vec::with_capacity(mod_names.len());
    for name in mod_names {
        mods.push(modifier_code(name)?);
    }
    let key = keycode(key_name)?;
    Some((mods, key))
}

/// ydotool takes raw press/release events: "29:1 11:1 11:0 29:0".
pub fn chord_to_ydotool_args(chord: &str) -> Option<Vec<String>> {
    let (mods, key) = parse_chord(chord)?;
    let mut events: Vec<String> = mods.iter().map(|m| format!("{m}:1")).collect();
    events.push(format!("{key}:1"));
    events.push(format!("{key}:0"));
    events.extend(mods.iter().rev().map(|m| format!("{m}:0")));
    Some(events)
}

// --------------------------------------------------------- socket lookup

/// Candidate socket paths in priority order. Takes the env override and uid
/// as parameters so tests never touch the process environment.
fn socket_candidates(env_socket: Option<&str>, uid: u32) -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Some(path) = env_socket.filter(|p| !p.is_empty()) {
        candidates.push(PathBuf::from(path));
    }
    candidates.push(PathBuf::from(format!("/run/user/{uid}/.ydotool_socket")));
    candidates.push(PathBuf::from("/run/ydotoold/socket"));
    candidates.push(PathBuf::from("/tmp/.ydotool_socket"));
    candidates
}

fn first_existing(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.exists()).cloned()
}

fn ydotool_socket() -> Option<PathBuf> {
    let env_socket = std::env::var("YDOTOOL_SOCKET").ok();
    // geteuid, not getuid: the socket lives in the effective user's runtime
    // dir. (No elevation anywhere in this project; this stays informational.)
    first_existing(&socket_candidates(env_socket.as_deref(), unsafe {
        libc::geteuid()
    }))
}

/// shutil.which("ydotool") equivalent: executable file on PATH.
fn which(binary: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let full = dir.join(binary);
        full.is_file() && is_executable(&full)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

// ------------------------------------------------------------- selection

/// Port of ZoomController.ClosestLadderIndex: the number of step-downs
/// whose factor is closest to the target. This is what lets one profile
/// serve any monitor combination.
pub fn closest_ladder_index(ladder: &[f64], target: f64) -> usize {
    let mut best = 0;
    let mut best_delta = f64::INFINITY;
    for (i, value) in ladder.iter().enumerate() {
        let delta = (value - target).abs();
        if delta < best_delta {
            best = i;
            best_delta = delta;
        }
    }
    best
}

/// Destination ratio -> ladder steps. Port of the Windows semantics: the
/// target is the display's RelativeScale itself — a lower-density
/// destination (ratio < 1) shows content physically larger, so it gets
/// zoomed *out* to the closest ladder stop. Ratios above 1.0 land on the
/// reset stop: a step-down ladder cannot zoom in, by design.
pub fn steps_for_ratio(ladder: &[f64], ratio: f64) -> usize {
    if ladder.is_empty() || ratio <= 0.0 || ratio.is_nan() {
        return 0;
    }
    closest_ladder_index(ladder, ratio)
}

fn find_profile<'a>(opts: &'a Value, window_class: &str) -> Option<&'a Value> {
    let wanted = window_class.to_lowercase();
    for profile in opts
        .get("profiles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if !profile
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            continue;
        }
        for name in profile
            .get("processes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if name.as_str().is_some_and(|n| n.to_lowercase() == wanted) {
                return Some(profile);
            }
        }
    }
    None
}

// ------------------------------------------------------------- decision

/// Why a transition was refused. Every variant corresponds to a return in
/// zoom.py's on_transition; none of them is an error — the guards aborting
/// is the guards doing their job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abort {
    /// No ydotool binary or no ydotoold socket; zoom is inert by design.
    YdotoolUnavailable,
    /// Agent disabled (SetEnabled) or config "enabled" false.
    AgentInactive,
    /// zoom.enabled false.
    ZoomDisabled,
    /// Per-output compositor scaling equalizes content density already;
    /// keystroke zoom on top would double-correct (zoom.evenWhenScaled
    /// overrides).
    SuppressedByScaling,
    EmptyWindowClass,
    NoProfile,
    /// Same class re-transitioned inside zoom.cooldownMs (drag bounce).
    Cooldown,
    /// Destination output not in the engine model.
    UnknownOutput,
    /// resetKey/stepDownKey did not parse; logged as a warning.
    UnparsableChord,
}

/// A zoom sequence ready to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub reset: Vec<String>,
    pub step: Vec<String>,
    pub steps: usize,
    pub key_delay: Duration,
    pub ratio: f64,
    pub reached: f64,
}

pub enum Decision {
    Plan(Plan),
    Abort(Abort),
}

/// Pure port of on_transition's selection logic up to (but excluding) the
/// thread spawn. `ratio` is None when the destination output is unknown to
/// the engine. `on_cooldown` is precomputed by the caller, which owns the
/// cooldown map. Everything session-touching stays outside so every abort
/// path is testable without sending input.
pub fn decide(
    available: bool,
    active: bool,
    config: &Value,
    window_class: &str,
    ratio: Option<f64>,
    on_cooldown: bool,
) -> Decision {
    if !available {
        return Decision::Abort(Abort::YdotoolUnavailable);
    }
    if !active
        || !config
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true)
    {
        return Decision::Abort(Abort::AgentInactive);
    }
    let empty = Value::Object(serde_json::Map::new());
    let opts = config.get("zoom").unwrap_or(&empty);
    if !opts.get("enabled").and_then(Value::as_bool).unwrap_or(true) {
        return Decision::Abort(Abort::ZoomDisabled);
    }
    // Double-correction guard: with per-output scales actually applied, the
    // compositor already equalizes geometry AND content density for every
    // window (native and XWayland alike). Sending the app's own zoom-out
    // keys on top would shrink the content a second time.
    // zoom.evenWhenScaled is the escape hatch for users who keep scales off
    // but still want the keystroke compensation.
    let scaling = config.get("scaling").unwrap_or(&empty);
    if scaling
        .get("applyPerOutputScale")
        .and_then(Value::as_bool)
        .unwrap_or(true)
        && scaling.get("mode").and_then(Value::as_str).unwrap_or("off") != "off"
        && !opts
            .get("evenWhenScaled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        log::debug(&format!(
            "Zoom '{window_class}' suppressed: compositor scaling is in effect \
             (set zoom.evenWhenScaled to override)."
        ));
        return Decision::Abort(Abort::SuppressedByScaling);
    }
    if window_class.is_empty() {
        return Decision::Abort(Abort::EmptyWindowClass);
    }
    let Some(profile) = find_profile(opts, window_class) else {
        return Decision::Abort(Abort::NoProfile);
    };
    if on_cooldown {
        return Decision::Abort(Abort::Cooldown);
    }
    let Some(ratio) = ratio else {
        return Decision::Abort(Abort::UnknownOutput);
    };
    let ladder: Vec<f64> = profile
        .get("ladder")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_f64).collect())
        .unwrap_or_else(|| vec![1.0]);
    let steps = steps_for_ratio(&ladder, ratio);

    let reset_key = profile
        .get("resetKey")
        .and_then(Value::as_str)
        .unwrap_or("ctrl+0");
    let step_key = profile
        .get("stepDownKey")
        .and_then(Value::as_str)
        .unwrap_or("ctrl+minus");
    let reset = chord_to_ydotool_args(reset_key);
    let step = chord_to_ydotool_args(step_key);
    if reset.is_none() || (steps > 0 && step.is_none()) {
        log::warn(&format!(
            "Zoom profile for '{window_class}': unparsable key chord \
             (resetKey={reset_key:?}, stepDownKey={step_key:?})."
        ));
        return Decision::Abort(Abort::UnparsableChord);
    }
    let reset = reset.unwrap();
    // steps == 0 never uses the step chord; the Python passes `step or
    // reset`, mirrored here so the plan is always complete.
    let step = step.unwrap_or_else(|| reset.clone());

    let reached = ladder.get(steps).copied().unwrap_or(ratio);
    let key_delay_ms = opts
        .get("keyDelayMs")
        .and_then(Value::as_i64)
        .unwrap_or(35)
        .max(10);
    Decision::Plan(Plan {
        reset,
        step,
        steps,
        key_delay: Duration::from_millis(key_delay_ms as u64),
        ratio,
        reached,
    })
}

// ---------------------------------------------------------------- guards

/// Port of SafeToSend, Wayland edition: (a) the class must still own the
/// active window (kdotool), (b) no modifier physically held (EVIOCGKEY).
/// Either check failing closed = abort.
async fn safe_to_send(window_class: &str) -> bool {
    if !active_window_matches(window_class).await {
        return false;
    }
    if any_modifier_held(Path::new("/dev/input")) {
        log::debug("Zoom aborted: a modifier is physically held.");
        return false;
    }
    true
}

async fn kdotool(args: &[&str]) -> Option<String> {
    let run = Command::new("kdotool")
        .args(args)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(5), run).await {
        Ok(Ok(out)) if out.status.success() => {
            Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
        }
        Ok(Ok(_)) => {
            log::debug("Zoom guard: kdotool returned an error; aborting.");
            None
        }
        Ok(Err(ex)) => {
            log::debug(&format!("Zoom guard: kdotool failed ({ex}); aborting."));
            None
        }
        Err(_) => {
            log::debug("Zoom guard: kdotool timed out; aborting.");
            None
        }
    }
}

async fn active_window_matches(window_class: &str) -> bool {
    let Some(wid) = kdotool(&["getactivewindow"]).await else {
        return false;
    };
    if wid.is_empty() {
        return false;
    }
    let Some(cls) = kdotool(&["getwindowclassname", &wid]).await else {
        return false;
    };
    cls.eq_ignore_ascii_case(window_class)
}

/// Is `code` set in an EVIOCGKEY bitmap?
fn key_bit_set(state: &[u8], code: u16) -> bool {
    state
        .get(code as usize / 8)
        .is_some_and(|byte| byte & (1 << (code % 8)) != 0)
}

/// Pure part of the modifier guard: any watched modifier set in this bitmap?
fn any_modifier_in_state(state: &[u8]) -> bool {
    MODIFIER_HELD_CODES
        .iter()
        .any(|&code| key_bit_set(state, code))
}

/// EVIOCGKEY on one device. Errors (not a keyboard, revoked, short read)
/// propagate to the caller, which skips the device — other devices remain.
fn device_modifier_state(path: &Path) -> std::io::Result<bool> {
    let dev = File::open(path)?;
    let mut state = [0u8; KEY_MAX_BYTES];
    // ioctl with a mutable buffer: EVIOCGKEY fills it in place. The request
    // encodes a 96-byte read so the kernel never writes past it.
    let rc = unsafe { libc::ioctl(dev.as_raw_fd(), EVIOCGKEY, state.as_mut_ptr()) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(any_modifier_in_state(&state))
}

/// EVIOCGKEY on every readable input device under `dir`; a modifier
/// reported by any of them counts. Unreadable or non-keyboard devices (the
/// common case on locked-down systems) are simply skipped — see the module
/// docstring for why that hole is accepted.
pub fn any_modifier_held(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return true; // Unobservable modifiers: fail closed.
    };
    let mut observed = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("event") {
            continue;
        }
        match device_modifier_state(&entry.path()) {
            Ok(true) => return true,
            Ok(false) => {
                observed = true;
            }
            Err(_) => continue, // not a keyboard, or revoked: others remain
        }
    }
    !observed // No readable device: fail closed.
}

// -------------------------------------------------------------- sequence

/// ydotool key <events...>. False on spawn failure, timeout or non-zero
/// exit — the sequence then stops, matching the Python.
async fn send(events: &[String]) -> bool {
    let run = Command::new("ydotool")
        .arg("key")
        .args(events)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(5), run).await {
        Err(_) => {
            log::error("ydotool key timed out after 5 s.");
            false
        }
        Ok(Err(ex)) => {
            log::error(&format!("ydotool invocation failed. {ex}"));
            false
        }
        Ok(Ok(out)) if !out.status.success() => {
            log::error(&format!(
                "ydotool key exited {}: {}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
            false
        }
        Ok(Ok(_)) => true,
    }
}

/// The keystroke sequence itself. Runs on a tokio task so the D-Bus
/// handler and poll loop never block. A panic here would be isolated to
/// the task, but every expected failure is already a logged early return.
async fn run_sequence(window_class: String, plan: Plan) {
    // Let the drag finish and focus settle before touching the keyboard.
    tokio::time::sleep(Duration::from_millis(140)).await;
    if !safe_to_send(&window_class).await {
        log::debug("Zoom aborted: window is no longer the active window.");
        return;
    }
    if !send(&plan.reset).await {
        return;
    }
    for _ in 0..plan.steps {
        tokio::time::sleep(plan.key_delay).await;
        if !safe_to_send(&window_class).await {
            log::debug("Zoom aborted mid-sequence: focus changed.");
            return;
        }
        if !send(&plan.step).await {
            return;
        }
    }
}

// ------------------------------------------------------------ controller

pub struct ZoomController {
    available: bool,
    pending: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// window class -> cooldown deadline (Instant is CLOCK_MONOTONIC, like
    /// the Python time.monotonic). This is the per-window state zoom.py
    /// tracks: it does not remember a zoom level — every transition
    /// re-derives the level from a reset plus N steps.
    cooldown: Mutex<HashMap<String, Instant>>,
}

impl ZoomController {
    pub fn new() -> Arc<Self> {
        let available = which("ydotool") && ydotool_socket().is_some();
        if !available {
            // One clear warning, then zoom goes inert. The daemon must run
            // fine on machines without ydotoold.
            log::warn(
                "ydotool/ydotoold not available (no binary or no socket); \
                 application zoom is disabled.",
            );
        }
        Arc::new(ZoomController {
            available,
            pending: Mutex::new(None),
            cooldown: Mutex::new(HashMap::new()),
        })
    }

    pub fn cancel(&self) {
        if let Some(task) = self.pending.lock().unwrap().take() {
            task.abort();
        }
    }

    /// Port of on_transition. Decision logic lives in `decide`; this only
    /// owns the cooldown bookkeeping and spawns the sequence task.
    pub fn on_transition(
        self: &Arc<Self>,
        window_class: &str,
        to_output: &str,
        active: bool,
        config: &Value,
        eng: &engine::Engine,
    ) {
        self.cancel();
        let cooldown_key = format!("{window_class}\0{to_output}");
        let cooldown_ms = config
            .get("zoom")
            .and_then(|z| z.get("cooldownMs"))
            .and_then(Value::as_i64)
            .unwrap_or(1500);
        let on_cooldown = {
            let mut map = self.cooldown.lock().unwrap();
            let now = Instant::now();
            let cooling = map.get(&cooldown_key).is_some_and(|&until| now < until);
            if !cooling {
                map.insert(
                    cooldown_key,
                    now + Duration::from_millis(cooldown_ms.max(0) as u64),
                );
            }
            // Bound the map: stale entries of one-off class names would
            // otherwise accumulate forever (Python prunes past 128 too).
            if map.len() > 128 {
                map.retain(|_, &mut until| until >= now);
            }
            cooling
        };
        let ratio = eng
            .find(to_output)
            .filter(|m| m.enabled() && eng.is_managed(m))
            .map(|m| eng.relative_scale(m));
        match decide(
            self.available,
            active,
            config,
            window_class,
            ratio,
            on_cooldown,
        ) {
            Decision::Abort(reason) => log::debug(&format!("Zoom skipped: {reason:?}")),
            Decision::Plan(plan) => {
                log::info(&format!(
                    "Zoom '{window_class}' on {to_output}: ratio={:.3}, ladder match={:.3} \
                     ({} step(s) after reset).",
                    plan.ratio, plan.reached, plan.steps
                ));
                *self.pending.lock().unwrap() =
                    Some(tokio::spawn(run_sequence(window_class.to_string(), plan)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // ---------------------------------------------------------- chords

    #[test]
    fn parse_chord_plain_key() {
        assert_eq!(parse_chord("ctrl+0"), Some((vec![29], 11)));
        assert_eq!(parse_chord("ctrl+minus"), Some((vec![29], 12)));
        assert_eq!(parse_chord("ctrl+numpad0"), Some((vec![29], 82)));
        assert_eq!(parse_chord("Ctrl + Shift + M"), Some((vec![29, 42], 50)));
    }

    #[test]
    fn parse_chord_rejects_unknown_parts() {
        assert_eq!(parse_chord(""), None);
        assert_eq!(parse_chord("ctrl+"), None);
        assert_eq!(parse_chord("ctrl+bogus"), None);
        // A non-modifier in modifier position must fail.
        assert_eq!(parse_chord("0+minus"), None);
    }

    #[test]
    fn chord_args_press_release_order() {
        assert_eq!(
            chord_to_ydotool_args("ctrl+0"),
            Some(vec![
                "29:1".to_string(),
                "11:1".to_string(),
                "11:0".to_string(),
                "29:0".to_string()
            ])
        );
        assert_eq!(
            chord_to_ydotool_args("ctrl+shift+minus"),
            Some(vec![
                "29:1".to_string(),
                "42:1".to_string(),
                "12:1".to_string(),
                "12:0".to_string(),
                "42:0".to_string(),
                "29:0".to_string(),
            ])
        );
        assert_eq!(chord_to_ydotool_args("nope+nope"), None);
    }

    // ---------------------------------------------------------- ladder

    #[test]
    fn ladder_selection_matches_python() {
        let ladder = [1.0, 0.90, 0.80, 0.75, 0.67, 0.50, 0.33, 0.25];
        // Exact stop.
        assert_eq!(steps_for_ratio(&ladder, 0.75), 3);
        // Closer to 0.80 than to 0.75.
        assert_eq!(steps_for_ratio(&ladder, 0.78), 2);
        // Ratio > 1 lands on the reset stop: a step-down ladder cannot
        // zoom in, by design.
        assert_eq!(steps_for_ratio(&ladder, 1.5), 0);
        assert_eq!(steps_for_ratio(&ladder, 1.0), 0);
        // Invalid ratios do nothing.
        assert_eq!(steps_for_ratio(&ladder, 0.0), 0);
        assert_eq!(steps_for_ratio(&ladder, f64::NAN), 0);
        assert_eq!(steps_for_ratio(&[], 0.75), 0);
    }

    // ---------------------------------------------------------- socket

    #[test]
    fn socket_candidates_order_and_env_override() {
        let c = socket_candidates(Some("/custom/sock"), 1000);
        assert_eq!(
            c,
            vec![
                PathBuf::from("/custom/sock"),
                PathBuf::from("/run/user/1000/.ydotool_socket"),
                PathBuf::from("/run/ydotoold/socket"),
                PathBuf::from("/tmp/.ydotool_socket"),
            ]
        );
        // Empty env var is ignored, like the Python `if path` check.
        let c = socket_candidates(Some(""), 1000);
        assert_eq!(c.len(), 3);
        assert_eq!(c[0], PathBuf::from("/run/user/1000/.ydotool_socket"));
    }

    #[test]
    fn first_existing_picks_priority_order() {
        let dir = std::env::temp_dir().join(format!("multideck-sock-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let later = dir.join("later");
        let earlier = dir.join("earlier");
        fs::write(&later, "").unwrap();
        // Only the second exists -> it wins.
        assert_eq!(
            first_existing(&[dir.join("missing"), later.clone()]),
            Some(later.clone())
        );
        // Both exist -> the earlier one wins.
        fs::write(&earlier, "").unwrap();
        assert_eq!(first_existing(&[earlier.clone(), later]), Some(earlier));
        assert_eq!(first_existing(&[dir.join("nope")]), None);
        let _ = fs::remove_dir_all(&dir);
    }

    // -------------------------------------------------------- decisions

    fn test_config() -> Value {
        json!({
            "enabled": true,
            "scaling": {"mode": "off", "applyPerOutputScale": true},
            "zoom": {
                "enabled": true,
                "cooldownMs": 1500,
                "keyDelayMs": 35,
                "evenWhenScaled": false,
                "profiles": [{
                    "name": "Chromium",
                    "enabled": true,
                    "processes": ["spotify", "chrome"],
                    "resetKey": "ctrl+0",
                    "stepDownKey": "ctrl+minus",
                    "ladder": [1.0, 0.90, 0.80, 0.75, 0.67, 0.50, 0.33, 0.25],
                }],
            },
        })
    }

    fn plan_of(d: Decision) -> Plan {
        match d {
            Decision::Plan(p) => p,
            Decision::Abort(a) => panic!("expected Plan, got Abort({a:?})"),
        }
    }

    fn abort_of(d: Decision) -> Abort {
        match d {
            Decision::Abort(a) => a,
            Decision::Plan(p) => panic!("expected Abort, got Plan({p:?})"),
        }
    }

    #[test]
    fn happy_path_builds_plan() {
        let cfg = test_config();
        let plan = plan_of(decide(true, true, &cfg, "Spotify", Some(0.75), false));
        assert_eq!(plan.steps, 3);
        assert_eq!(plan.reset, chord_to_ydotool_args("ctrl+0").unwrap());
        assert_eq!(plan.step, chord_to_ydotool_args("ctrl+minus").unwrap());
        assert_eq!(plan.key_delay, Duration::from_millis(35));
        assert!((plan.reached - 0.75).abs() < 1e-12);
    }

    #[test]
    fn zero_steps_still_plans_reset_only() {
        let cfg = test_config();
        // Ratio above 1: reset only, and an unparsable stepDownKey must not
        // abort when steps == 0 (mirrors `steps > 0 and step is None`).
        let mut cfg2 = cfg.clone();
        cfg2["zoom"]["profiles"][0]["stepDownKey"] = json!("bogus+bogus");
        let plan = plan_of(decide(true, true, &cfg2, "spotify", Some(1.3), false));
        assert_eq!(plan.steps, 0);
        // step or reset: the plan carries the reset chord as the step.
        assert_eq!(plan.step, plan.reset);
    }

    #[test]
    fn abort_order_matches_python() {
        let cfg = test_config();
        assert_eq!(
            abort_of(decide(false, true, &cfg, "spotify", Some(0.75), false)),
            Abort::YdotoolUnavailable
        );
        assert_eq!(
            abort_of(decide(true, false, &cfg, "spotify", Some(0.75), false)),
            Abort::AgentInactive
        );
        let mut off = cfg.clone();
        off["enabled"] = json!(false);
        assert_eq!(
            abort_of(decide(true, true, &off, "spotify", Some(0.75), false)),
            Abort::AgentInactive
        );
        let mut zoff = cfg.clone();
        zoff["zoom"]["enabled"] = json!(false);
        assert_eq!(
            abort_of(decide(true, true, &zoff, "spotify", Some(0.75), false)),
            Abort::ZoomDisabled
        );
        assert_eq!(
            abort_of(decide(true, true, &cfg, "", Some(0.75), false)),
            Abort::EmptyWindowClass
        );
        assert_eq!(
            abort_of(decide(true, true, &cfg, "krunner", Some(0.75), false)),
            Abort::NoProfile
        );
        assert_eq!(
            abort_of(decide(true, true, &cfg, "spotify", Some(0.75), true)),
            Abort::Cooldown
        );
        assert_eq!(
            abort_of(decide(true, true, &cfg, "spotify", None, false)),
            Abort::UnknownOutput
        );
        let mut bad = cfg.clone();
        bad["zoom"]["profiles"][0]["resetKey"] = json!("ctrl+bogus");
        assert_eq!(
            abort_of(decide(true, true, &bad, "spotify", Some(0.75), false)),
            Abort::UnparsableChord
        );
    }

    #[test]
    fn suppression_rule_matches_python() {
        let mut cfg = test_config();
        cfg["scaling"]["mode"] = json!("watch");
        // applyPerOutputScale on + mode != off + no override -> suppressed.
        assert_eq!(
            abort_of(decide(true, true, &cfg, "spotify", Some(0.75), false)),
            Abort::SuppressedByScaling
        );
        // evenWhenScaled is the escape hatch.
        cfg["zoom"]["evenWhenScaled"] = json!(true);
        assert!(matches!(
            decide(true, true, &cfg, "spotify", Some(0.75), false),
            Decision::Plan(_)
        ));
        // applyPerOutputScale off -> no suppression even in watch mode.
        let mut cfg = test_config();
        cfg["scaling"]["mode"] = json!("watch");
        cfg["scaling"]["applyPerOutputScale"] = json!(false);
        assert!(matches!(
            decide(true, true, &cfg, "spotify", Some(0.75), false),
            Decision::Plan(_)
        ));
    }

    #[test]
    fn disabled_profile_never_matches() {
        let mut cfg = test_config();
        cfg["zoom"]["profiles"][0]["enabled"] = json!(false);
        assert_eq!(
            abort_of(decide(true, true, &cfg, "spotify", Some(0.75), false)),
            Abort::NoProfile
        );
    }

    // ------------------------------------------------------ modifier bits

    #[test]
    fn modifier_bitmap_bits() {
        let mut state = [0u8; KEY_MAX_BYTES];
        assert!(!any_modifier_in_state(&state));
        // Left ctrl is code 29 -> byte 3, bit 5.
        state[29 / 8] |= 1 << (29 % 8);
        assert!(any_modifier_in_state(&state));
        // A non-modifier key alone must not trip the guard.
        let mut state = [0u8; KEY_MAX_BYTES];
        state[11 / 8] |= 1 << (11 % 8); // "0"
        assert!(!any_modifier_in_state(&state));
        // Right variants count too (right shift = 54).
        let mut state = [0u8; KEY_MAX_BYTES];
        state[54 / 8] |= 1 << (54 % 8);
        assert!(any_modifier_in_state(&state));
    }

    #[test]
    fn eviocgkey_constant_matches_python_computation() {
        assert_eq!(EVIOCGKEY, (2 << 30) | (96 << 16) | (0x45 << 8) | 0x18);
        assert_eq!(EVIOCGKEY, 0x8060_4518);
    }

    #[test]
    fn missing_input_dir_aborts_zoom() {
        // The documented hole: nothing readable -> guard passes (false).
        assert!(any_modifier_held(Path::new("/nonexistent/multideck-test")));
    }
}
