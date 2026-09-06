//! Daily log files, same format as the Windows agent and the Python port.
//!
//! Files live in `$XDG_DATA_HOME/Multi-Deck/logs/multideck-YYYY-MM-DD.log` and
//! each line is `HH:mm:ss.fff  LEVEL   message`. Every write is best-effort:
//! a logging failure must never crash the caller.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::OnceLock;

use chrono::{Datelike, Duration, Local, NaiveDate, Timelike};

/// Resolved lazily so tests can set XDG_DATA_HOME before first use.
fn log_dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_default();
                home.join(".local").join("share")
            });
        data_home.join("Multi-Deck").join("logs")
    })
}

const LEVEL_DEBUG: u32 = 10;
const LEVEL_INFO: u32 = 20;
const LEVEL_WARN: u32 = 30;
const LEVEL_ERROR: u32 = 40;

static LEVEL: AtomicU32 = AtomicU32::new(LEVEL_INFO);
static RETENTION_DAYS: AtomicU32 = AtomicU32::new(7);
/// Purge runs at most once per process.
static RETENTION_DONE: AtomicBool = AtomicBool::new(false);

/// Called once the config is loaded; safe defaults apply before that.
pub fn configure(level: &str, retention_days: i64) {
    let lvl = match level.to_ascii_lowercase().as_str() {
        "debug" => LEVEL_DEBUG,
        "info" => LEVEL_INFO,
        "warn" => LEVEL_WARN,
        "error" => LEVEL_ERROR,
        _ => LEVEL_INFO,
    };
    LEVEL.store(lvl, Ordering::Relaxed);
    // A malformed retention value is not worth a crash; keep the default.
    RETENTION_DAYS.store(
        if retention_days >= 1 {
            retention_days as u32
        } else {
            7
        },
        Ordering::Relaxed,
    );
}

fn purge_old_logs() {
    if RETENTION_DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let dir = log_dir();
    let Ok(entries) = fs::read_dir(dir) else {
        return; // retention is housekeeping; failing to purge is harmless
    };
    let cutoff =
        Local::now().date_naive() - Duration::days(RETENTION_DAYS.load(Ordering::Relaxed) as i64);
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !(name.starts_with("multideck-") && name.ends_with(".log")) {
            continue;
        }
        let day: Result<NaiveDate, _> = name["multideck-".len()..name.len() - ".log".len()].parse();
        let Ok(day) = day else {
            continue; // not one of ours; leave it alone
        };
        if day < cutoff {
            let _ = fs::remove_file(entry.path()); // best effort, see above
        }
    }
}

fn write(level: u32, label: &str, message: &str) {
    if level < LEVEL.load(Ordering::Relaxed) {
        return;
    }
    // Logging must never take the agent down, so every failure below is dropped.
    let _ = fs::create_dir_all(log_dir());
    purge_old_logs();
    let now = Local::now();
    let stamp = format!(
        "{:02}:{:02}:{:02}.{:03}",
        now.hour(),
        now.minute(),
        now.second(),
        now.timestamp_subsec_millis()
    );
    let path = log_dir().join(format!(
        "multideck-{:04}-{:02}-{:02}.log",
        now.year(),
        now.month(),
        now.day()
    ));
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(fh, "{stamp}  {label:<7} {message}");
    }
}

/// Where the daily logs live; the tray's "open today's log" needs it.
pub fn log_dir_path() -> PathBuf {
    log_dir().clone()
}

pub fn debug(message: &str) {
    write(LEVEL_DEBUG, "DEBUG", message);
}

pub fn info(message: &str) {
    write(LEVEL_INFO, "INFO", message);
}

pub fn warn(message: &str) {
    write(LEVEL_WARN, "WARN", message);
}

/// The Python original appends the exception repr and traceback; in Rust the
/// caller formats whatever error context it has into the message instead.
pub fn error(message: &str) {
    write(LEVEL_ERROR, "ERROR", message);
}
