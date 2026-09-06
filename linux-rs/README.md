# Multi-Deck for Linux — Rust

The native Linux implementation for **KDE Plasma 6 on Wayland**. One executable,
with the companion KWin script embedded at build time. No Python runtime, root,
service installation, HTTP client, telemetry or network activity in the agent.
The Windows implementation remains in `src/MultiDeck/`.

## Build and run

From the repository root:

```bash
./build-linux.sh                 # produces dist/multideck
./dist/multideck status          # inspect displays; no scale changes
./dist/multideck apply --dry-run # inspect the proposed atomic command
./dist/multideck install         # stops old agent, installs binary/script/autostart
./dist/multideck setup           # interactive first-run configuration
./dist/multideck                 # start the resident agent
```

Build requires Rust/Cargo and a Linux C toolchain. `Cargo.lock` is retained;
`./build-linux.sh --offline` works when the locked dependencies are cached.
Only the build may download dependencies. The resulting executable does not
need Rust or Python installed, but does depend on the target system's standard
Linux libraries. Build on the target distribution when distributing to older
systems; this is not a statically linked universal Linux binary.

Runtime tools: `kscreen-doctor` for output information and scaling;
`kpackagetool6`, `kwriteconfig6`, `qdbus6` for KWin installation;
`kdialog` for setup and About; `xdg-open` for opening config/logs.
Optional zoom requires `kdotool`, `ydotool`, an accessible ydotoold socket and
readable input state. No permission escalation is attempted. If focus or
modifier state cannot be checked, zoom aborts.

The binary embeds `linux/kwin-script/`. Once built it can be copied elsewhere
and installed without the checkout. Installation targets
`$XDG_DATA_HOME/Multi-Deck/bin/multideck` (normally
`~/.local/share/Multi-Deck/bin/multideck`). The existing `linux/install.sh`
entrypoint now builds and installs Rust too.

## Correction modes

- `scaling.mode: "off"` (default): keep output scales unchanged. The KWin script
  corrects normal application window geometry after release, and enabled zoom
  profiles can correct content. This cannot shrink Plasma itself. A step-down
  zoom ladder cannot enlarge content above 100%; choose the denser reference
  display in setup when using this approach to shrink apps on coarser displays.
- `"once"`: apply EDID-derived compositor scales at startup.
- `"watch"`: also re-evaluate after hotplug and config changes. Resolution,
  rotation, enabled outputs and compositor scale/layout changes are detected
  without unplugging a monitor (a lightweight probe every five seconds). The fallback
  reference is the lowest-density enabled display. Targets below 100% are
  refused to avoid the documented XWayland failures.

With compositor scaling enabled, additional geometry correction is limited to
`windowScaling.x11CorrectionProcesses`, and zoom is suppressed unless
`zoom.evenWhenScaled` explicitly overrides it. `excludedProcesses` always wins.
Maximized/fullscreen/special windows are never resized; maximized application
transitions still reach the independent zoom path. The geometry calculation
measures any resize already performed by the compositor.

Output scale changes and neighbour positions are sent in **one**
`kscreen-doctor` invocation. The existing layout algorithm preserves screen
order and origin along the dominant axis. Mixed/L-shaped layouts are flattened
to a row or column; inspect `apply --dry-run` before opting into compositor
scaling. This limitation is not a claim of support for arbitrary layouts.

## Configuration and recovery

Existing Python configuration and state paths are reused without conversion:

- `$XDG_CONFIG_HOME/Multi-Deck/config.json` (normally `~/.config/Multi-Deck/`).
- `$XDG_DATA_HOME/Multi-Deck/state.json` and `logs/` (normally `~/.local/share/`).
- Same autostart entry, process lock and `org.multideck.Agent1` D-Bus interface.

Unknown JSON keys survive saves. Invalid configuration is retained for repair;
an invalid hot reload keeps the last valid configuration. An unreadable
restore point stops mutations. Atomic, synchronized writes must succeed before
scales change. A separate file lock serializes display/state operations,
including reading the restore point. After a real apply/restore, scales and
positions are read back; a command that exits successfully without applying
the change is reported as a failure and cannot authorize purge.

New backups contain `originalScales` and `originalPositions`, including moved
neighbours. The earliest values are retained. Legacy state containing only
scales is still readable; positions that were never recorded cannot be
reconstructed exactly. Keep all saved outputs connected and enabled for a full
restore. An error prevents purge from destroying recovery files.

```bash
./dist/multideck restore --dry-run
# Exit the resident agent from its tray menu before a manual restore:
./dist/multideck restore
./dist/multideck uninstall        # stop, restore, remove KWin/autostart
./dist/multideck purge --dry-run  # preview uninstall plus data/config deletion
./dist/multideck diagnose         # local Markdown report
```

Pause/tray Exit/SIGTERM stop new corrections; compositor scales remain in
place until explicit restore/uninstall. The panic shortcut `Ctrl+Alt+Shift+D`
pauses/resumes corrections and is rebindable through KDE's shortcut settings.
It cancels pending zoom work; it does not reset application-specific zoom
settings already applied. Unsupported uses such as `install --dry-run` fail
before performing installation.

After installation, log out/in or launch the installed binary. The installer
stops a previous Python/Rust agent, reloads an already loaded KWin script,
and replaces the autostart command. When migrating an existing Python install,
it preserves the package and old launcher under `bin/python-migration-<pid>/`
and redirects `multideck-run` to the native executable. `status` distinguishes disabled automatic
output scaling from a running agent and exposes the configured mode. Python
sources remain in `linux/multideck/` to preserve existing local work, but are
not copied into the Rust installation or needed at runtime.

## Development and validation

```bash
./linux-rs/check.sh
```

Requires Cargo, Node.js (KWin tests), `dbus-run-session`, `gdbus`, and standard
Unix tools. The CLI integration suite launches the real binary with fake
KDE/input commands, private XDG paths, and a private D-Bus session. It never
changes real display scales, opens kdialog, or sends keyboard input.

Source modules correspond to the original implementation: `config`, `edid`,
`engine`, `kscreen`, `daemon`, `zoom`, `tray`, `wizard`, `install`, `strings`,
`log`; `main.rs` owns the CLI. Keep `Cargo.lock`, use `cargo fmt` and Clippy,
and add behavior tests for restoration failures and transition round trips.

Automated checks establish protocol and calculation behavior, not visual
compatibility with every compositor/application. Final desktop acceptance:
setup/tray interaction, dock reconnect, a real dragged and programmatic
window round trip, pause/resume, native Wayland and XWayland apps, and an
explicit apply/restore round trip after reviewing the dry run. See
[VALIDATION.md](VALIDATION.md) for this migration's exact checks and limits.
