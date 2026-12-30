//! CLI entry point. A bare invocation starts the resident agent.

mod config;
mod daemon;
mod edid;
mod engine;
mod install;
mod kscreen;
mod log;
mod strings;
mod tray;
mod wizard;
mod zoom;

use clap::{Parser, Subcommand};
use serde_json::Value;

use strings::t;

#[derive(Parser)]
#[command(
    name = "multideck",
    version,
    about = "Multi-Deck for Linux/KDE — per-display density correction."
)]
struct Cli {
    /// Print what would be done without changing anything.
    #[arg(long, global = true)]
    dry_run: bool,
    #[command(subcommand)]
    verb: Option<Verb>,
}

#[derive(Subcommand)]
enum Verb {
    /// Run the resident agent (default).
    Daemon,
    /// Show detected displays, densities, ratios and target scales.
    Status,
    /// Run the first-run setup wizard again.
    Setup,
    /// Deploy, install the KWin script, register autostart.
    Install,
    /// Apply the computed target scales now.
    Apply,
    /// Reapply the original scales saved in state.json.
    Restore,
    /// Stop the agent, restore scales, remove script and autostart.
    Uninstall,
    /// Uninstall plus delete config, state and logs.
    Purge,
    /// Write a Markdown diagnostics report.
    Diagnose,
}

/// Load config/state, then point logging and strings at the user's choices.
/// Order matters: log lines before this use the defaults.
fn bootstrap() -> (Value, Value) {
    let cfg = config::load_config();
    let state = config::load_state();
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
    (cfg, state)
}

fn cmd_status() -> i32 {
    let (cfg, state) = bootstrap();
    let eng = engine::Engine::new(cfg.clone());

    println!(
        "{}",
        t("status.header", &[("version", env!("CARGO_PKG_VERSION"))])
    );
    if state
        .get("setupCompleted")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        let date = state
            .get("setupDate")
            .and_then(Value::as_str)
            .unwrap_or("?");
        println!("{}", t("status.setup_done", &[("date", date)]));
    } else {
        println!("{}", t("status.setup_missing", &[]));
    }
    println!();

    if eng.monitors.is_empty() {
        println!("{}", t("status.no_outputs", &[]));
        return 1;
    }

    match eng.reference_monitor() {
        Some(r) => println!(
            "{}",
            t(
                "status.reference",
                &[(
                    "description",
                    &format!("{} — {}", r.connector, r.describe())
                )]
            )
        ),
        None => println!("{}", t("status.no_reference", &[])),
    }
    println!();

    let headers = [
        t("status.col_connector", &[]),
        t("status.col_model", &[]),
        t("status.col_resolution", &[]),
        t("status.col_physical", &[]),
        t("status.col_ppi", &[]),
        t("status.col_ratio", &[]),
        t("status.col_target", &[]),
        t("status.col_current", &[]),
        t("status.col_window", &[]),
        t("status.col_managed", &[]),
        t("status.col_state", &[]),
    ];
    let unknown = t("status.unknown", &[]);
    let ref_key = eng.reference_monitor().map(|r| r.stable_key());
    let mut rows: Vec<Vec<String>> = Vec::new();
    for m in &eng.monitors {
        let ratio = eng.relative_scale(m);
        let target = (ratio * 100.0).round() / 100.0;
        let mut state_label = if m.enabled() {
            t("status.enabled", &[])
        } else {
            t("status.disabled", &[])
        };
        if ref_key.as_deref() == Some(m.stable_key().as_str()) {
            state_label += &format!(" [{}]", t("status.reference_tag", &[]));
        }
        rows.push(vec![
            m.connector.clone(),
            m.model(),
            if m.pixel_width() > 0 {
                format!("{}x{}", m.pixel_width(), m.pixel_height())
            } else {
                unknown.clone()
            },
            if m.width_mm > 0.0 {
                format!("{:.0}x{:.0} mm", m.width_mm, m.height_mm)
            } else {
                unknown.clone()
            },
            if m.ppi() > 1.0 {
                format!("{:.1}", m.ppi())
            } else {
                unknown.clone()
            },
            format!("{ratio:.3}"),
            format!("{target:.2}"),
            format!("{:.2}", m.current_scale()),
            if m.enabled() && eng.is_managed(m) && cfg["windowScaling"]["fitOnly"] != true {
                format!("{}%", eng.window_size_percent(m))
            } else {
                "—".to_string()
            },
            if eng.is_managed(m) {
                t("status.yes", &[])
            } else {
                t("status.no", &[])
            },
            state_label,
        ]);
    }

    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.chars().count());
        }
    }
    let print_row = |cells: &[String]| {
        let line: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<width$}", width = w))
            .collect();
        println!("{}", line.join("  ").trim_end());
    };
    print_row(&headers.iter().map(|h| h.to_string()).collect::<Vec<_>>());
    print_row(&widths.iter().map(|w| "-".repeat(*w)).collect::<Vec<_>>());
    for row in &rows {
        print_row(row);
    }
    println!();

    let mode = cfg["scaling"]["mode"].as_str().unwrap_or("off");
    let state = if cfg["enabled"].as_bool().unwrap_or(true) {
        "status.yes"
    } else {
        "status.no"
    };
    let process = install::daemon_pid()
        .map(|pid| format!("PID {pid}"))
        .unwrap_or_else(|| t("status.not_running", &[]));
    println!(
        "{}",
        t(
            "status.runtime",
            &[
                ("process", &process),
                ("enabled", &t(state, &[])),
                ("mode", mode)
            ]
        )
    );
    let apply_scales = cfg
        .get("scaling")
        .and_then(|s| s.get("applyPerOutputScale"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let pending = if apply_scales {
        eng.target_scales()
    } else {
        Vec::new()
    };
    if !apply_scales || mode == "off" {
        println!("{}", t("status.output_scaling_off", &[]));
    } else if pending.is_empty() {
        println!("{}", t("status.work_no", &[]));
    } else {
        let changes: Vec<String> = pending
            .iter()
            .map(|(name, target)| {
                let current = eng.find(name).map(|m| m.current_scale()).unwrap_or(1.0);
                t(
                    "status.scale_change",
                    &[
                        ("name", name.as_str()),
                        ("current", &format!("{current:.2}")),
                        ("target", &format!("{target:.2}")),
                    ],
                )
            })
            .collect();
        println!(
            "{}",
            t("status.work_yes", &[("changes", &changes.join(", "))])
        );
    }
    0
}

/// First-run wizard on demand. Blocks on
/// kdialog; 1 when cancelled or failed.
fn cmd_setup() -> i32 {
    let (mut cfg, _) = bootstrap();
    let mut state = match config::load_state_checked() {
        Ok(state) => state,
        Err(error) => {
            eprintln!("Cannot read state.json: {error}");
            return 1;
        }
    };
    let eng = engine::Engine::new(cfg.clone());
    let ok = wizard::run_wizard(&eng, &mut cfg, &mut state);
    println!(
        "{}",
        t(
            if ok {
                "wizard.done"
            } else {
                "wizard.cancelled"
            },
            &[]
        )
    );
    if ok {
        0
    } else {
        1
    }
}

fn cmd_install() -> i32 {
    bootstrap();
    if install::install(&mut |line| println!("{line}")) {
        0
    } else {
        1
    }
}

fn cmd_uninstall(purge: bool, dry_run: bool) -> i32 {
    bootstrap();
    if install::uninstall(purge, dry_run, &mut |line| println!("{line}")) {
        0
    } else {
        1
    }
}

fn cmd_diagnose() -> i32 {
    bootstrap();
    if install::diagnose(&mut |line| println!("{line}")).is_empty() {
        1
    } else {
        0
    }
}

/// Manual apply path: computes the target scales and applies them for real
/// (unless --dry-run). Originals are saved to state.json first, inside
/// kscreen::apply_scales.
fn cmd_apply(dry_run: bool) -> i32 {
    bootstrap();
    let cfg = match config::load_config_checked() {
        Ok(cfg) => cfg,
        Err(error) => {
            eprintln!("Invalid configuration: {error}");
            return 1;
        }
    };
    let apply_scales = cfg
        .get("scaling")
        .and_then(|s| s.get("applyPerOutputScale"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !apply_scales {
        println!("{}", t("apply.nothing", &[]));
        return 0;
    }
    let eng = engine::Engine::new(cfg.clone());
    let result = kscreen::apply_scales(&eng.target_scales(), dry_run);
    if let Some(error) = &result.error {
        eprintln!("{}", t("apply.failed", &[("error", error)]));
        return 1;
    }
    if result.command.is_empty() {
        println!("{}", t("apply.nothing", &[]));
        return 0;
    }
    if dry_run {
        println!(
            "{}",
            t("apply.dry_run", &[("command", &result.command.join(" "))])
        );
    } else {
        let changes: Vec<String> = result
            .changed
            .iter()
            .map(|(name, old, new)| {
                t(
                    "apply.change",
                    &[
                        ("name", name),
                        ("current", &format!("{old:.2}")),
                        ("target", &format!("{new:.2}")),
                    ],
                )
            })
            .collect();
        println!("{}", t("apply.done", &[("changes", &changes.join(", "))]));
    }
    0
}

fn cmd_restore(dry_run: bool) -> i32 {
    bootstrap();
    if !dry_run && install::daemon_pid().is_some() {
        eprintln!("Stop the agent before restoring scales (or use uninstall).");
        return 1;
    }
    let result = kscreen::restore_scales(dry_run);
    if let Some(error) = &result.error {
        eprintln!("{}", t("apply.failed", &[("error", error)]));
        return 1;
    }
    if result.saved.is_empty() && result.command.is_empty() {
        println!("{}", t("restore.empty", &[]));
        return 0;
    }
    if result.command.is_empty() {
        println!("{}", t("restore.up_to_date", &[]));
        return 0;
    }
    let changes: Vec<String> = result
        .changed
        .iter()
        .map(|(name, _old, new)| {
            t(
                "restore.change",
                &[("name", name), ("scale", &format!("{new:.2}"))],
            )
        })
        .collect();
    if dry_run {
        let changes = if changes.is_empty() {
            "?".to_string()
        } else {
            changes.join(", ")
        };
        println!("{}", t("restore.dry_run", &[("changes", &changes)]));
    } else {
        println!("{}", t("restore.done", &[("changes", &changes.join(", "))]));
    }
    0
}

fn main() {
    // Accept both `multideck status` and `multideck --status`.
    let verbs = [
        "daemon",
        "status",
        "setup",
        "install",
        "apply",
        "restore",
        "uninstall",
        "purge",
        "diagnose",
        "help",
    ];
    let mut args: Vec<String> = std::env::args().collect();
    for arg in args.iter_mut().skip(1) {
        if arg == "--dry-run" {
            continue;
        }
        let stripped = arg.trim_start_matches('-');
        if verbs.contains(&stripped) {
            *arg = stripped.to_string();
            if *arg == "help" {
                *arg = "--help".to_string();
            }
        }
        break; // only the first non-flag argument is the verb
    }

    let cli = Cli::parse_from(args);
    if cli.dry_run
        && !matches!(
            cli.verb,
            Some(Verb::Apply | Verb::Restore | Verb::Uninstall | Verb::Purge | Verb::Status)
        )
    {
        eprintln!("--dry-run is supported only for apply, restore, uninstall, purge and status.");
        std::process::exit(2);
    }
    let code = match cli.verb.unwrap_or(Verb::Daemon) {
        Verb::Status => cmd_status(),
        Verb::Daemon => daemon::run_daemon(),
        Verb::Setup => cmd_setup(),
        Verb::Install => cmd_install(),
        Verb::Apply => cmd_apply(cli.dry_run),
        Verb::Restore => cmd_restore(cli.dry_run),
        Verb::Uninstall => cmd_uninstall(false, cli.dry_run),
        Verb::Purge => cmd_uninstall(true, cli.dry_run),
        Verb::Diagnose => cmd_diagnose(),
    };
    std::process::exit(code);
}
