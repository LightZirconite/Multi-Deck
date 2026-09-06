# Rust migration — validation record

Date: 2026-09-06. Workspace: Multi-Deck, Linux/KDE implementation.

## Delivered artifact

- Canonical build command: `./build-linux.sh --offline` (remove `--offline` to
  allow Cargo to obtain locked build dependencies).
- Artifact: `dist/multideck`, version 0.1.0, 4,280,728 bytes (~4.08 MiB).
- ELF x86-64 PIE, stripped, dynamically linked; build reports GNU/Linux 6.1.0.
- SHA-256: `87dc405b52c7a62d0cfb83b4eb141d8d269fafdcf3e4be10398911160ba628a8`.
- Compiler inspected: `rustc 1.98.0 (88d9e12ae 2026-08-18)`.
- Final release build completed successfully. Embedded KWin script matches
  `linux/kwin-script/contents/code/main.js`; no Python runtime dependency.

## Executed checks

`./linux-rs/check.sh` completed with exit code 0:

| Check | Result |
| --- | --- |
| `cargo fmt --check` | Passed |
| `cargo clippy --locked --offline --all-targets -- -D warnings` | Passed, no warnings |
| Rust unit tests | 88 passed, 0 failed, 0 ignored |
| Executable integration tests | 13 passed, 0 failed, 0 ignored |
| `node --check` on KWin source | Passed |
| Node KWin behavior tests | 7 passed, 0 failed, 0 skipped |
| `bash -n build-linux.sh linux/install.sh linux-rs/check.sh` | Passed |
| `git diff --check` | Passed |

The 108 tests cover EDID parsing, fallback/reference behavior, unknown-density
preservation, scale limits, layout computation, atomic write failure, large
child stdout/stderr and timeout handling, configuration validation, zoom guards,
tray/wizard models and IPC introspection.

The executable tests use private XDG paths and fake desktop commands. They
exercise apply/restore command round trips, preservation of original scales and
positions, dry-run rejection before side effects, corrupted restore points,
compositor refusal, query failure, disconnected outputs, failed purge retaining
recovery files, self-reinstallation of the running installed binary, and startup
bus failure without any scale application.

One integration test runs the actual daemon and `gdbus` on a private
`dbus-run-session` bus: method calls, pause/resume, changed configuration reload,
second-instance exclusion and successful SIGTERM shutdown all passed. This is
real IPC evidence; the display commands and tray host remain simulated/absent.

KWin tests execute the actual JavaScript in Node with simulated windows and
D-Bus responses. Both directions of a window move are tested, including an
already observed compositor resize, no correction during dragging, pause after
an already visited pair, maximized-window reporting, stale replies and
exclusions. These are not real KWin visual tests.

## Read-only hardware verification

The final **release artifact** ran `--help`, `status` in English and French,
and `apply --dry-run`, all with exit code 0. Temporary XDG directories ensured
that the user's existing configuration/state was not edited.

Observed outputs:

| Output | Model | Current mode | EDID dimensions | Current scale | Enabled |
| --- | --- | --- | --- | --- | --- |
| DP-3 | PL2745Q | 2560 × 1440 | 597 × 336 mm | 1.00 | yes |
| DP-2 | EK271 G | 1920 × 1080 | 597 × 336 mm | 1.00 | yes |
| eDP-1 | ANX7530 U | 800 × 1280 | 100 × 150 mm | 1.35 | no |

With default configuration, DP-2 was selected as reference (81.7 PPI), DP-3
reported 108.9 PPI and ratio 1.333. The only dry-run command was:

```text
kscreen-doctor output.DP-3.scale.1.33
```

That scale command was **not executed**. Installation/startup and disposable
window checks were subsequently authorized and performed (see below). No real
keyboard injection or setup dialog was used; output scales were preserved.

## Changes and remaining acceptance

This finishes the existing Rust implementation's local migration/package work:
persistence now fails closed, positions join scale backups, restoration errors
propagate, purge retains recovery data on failure, installation stages a new
executable inode, dry-run cannot silently invoke unsupported mutating verbs,
configuration reload rejects malformed edits, and KWin/zoom obey updated pause
and transition guards. The installer and root Linux documentation now point to
Rust. The previous Python modifications were preserved; they are not installed
with the native artifact. Windows source and `build.ps1` have no diff.

Still unverified in the real session (requires interactive desktop use and,
for scale changes, an explicit request):

- Wizard cancellation/choices, tray rendering and tray actions under Plasma.
- Real mouse-drag round trips, preview and pause/resume across applications.
  Programmatic Konsole round trips passed on Wayland and XWayland.
- Physical dock reconnect, monitor replacement, suspend/resume.
- Successful compositor apply/restore round trip and observed resulting sizes.
- Real keyboard zoom delivery and application-specific zoom behavior.
- Windows build/runtime; Windows code was outside this migration and unchanged.

Known retained limits: mixed screen layouts flatten to the dominant axis;
legacy backups without positions cannot reproduce an unrecorded old layout;
restore requires all saved outputs enabled/connected; scales remain in effect
after pausing/exiting until an explicit restore; zoom only uses the existing
step-down profiles; unobservable input state disables zoom. Distribution to
other architectures or older system libraries requires a compatible build.

## References consulted

- [freedesktop.org Desktop Entry Specification](https://specifications.freedesktop.org/desktop-entry/latest-single/): executable path quoting and escaping.
- [Rust filesystem documentation](https://doc.rust-lang.org/std/fs/index.html): filesystem operations.
- [Rust File documentation](https://doc.rust-lang.org/std/fs/struct.File.html): synchronized persistence.

For installation and recovery commands, see [README.md](README.md).


## Follow-up review before installation

User authorized commit, push, installation and startup on 2026-09-06.
The review added compositor read-back verification (including false-success
failure tests), a lock covering the restore snapshot and mutation, five-second
logical topology monitoring, explicit unloading of an already loaded KWin
script during upgrade, clearer runtime/mode status, and `--version`.

The private-bus test now waits for any config-triggered refresh to finish, then
changes only KScreen output data. The daemon notices the change without an EDID
hotplug. Tests also cover failure when another state transaction holds the lock,
retention of recovery files after a compositor reports success without applying
restoration, and unload-before-reconfigure ordering.

A further KWin review found that the installed kdotool uses KWin 6's
`maximizeMode` bitmask. Geometry eligibility now checks that property before
legacy fallbacks, including partially maximized windows; the independent zoom
transition still fires. A regression test covers modes 1, 2 and 3.

Current user config was read: compositor scaling is off, per-output apply is
false, a denser reference is explicitly configured, the internal panel is
unmanaged, and setup is complete. Install/start will preserve this configuration.
The Windows SDK is not installed here (`dotnet` is unavailable), so no Windows
build is claimed. Its safety entrypoints were inspected and its source unchanged.

Live installation/IPC/journal verification is recorded below.

The live installer exposed the old Python package directory occupying the
native executable path. Migration now preserves that directory and launcher
in a uniquely named backup, publishes the Rust binary, and redirects the old
launcher to Rust. An isolated regression test covers migration and reinstall.

## Live installation and runtime acceptance

- `dist/multideck install` succeeded after the migration fix. Existing Python
  package/launcher preserved in `bin/python-migration-1755202/`; the compatibility
  launcher now runs Rust and `multideck-run --version` succeeds.
- Installed binary SHA-256 equals the artifact above. The resident process was
  PID 1756053; `/proc/1756053/exe` resolves to the installed native binary.
- Config and state SHA-256 match their pre-install snapshots. Compositor scaling
  remains off and existing output scales/positions were not reconfigured.
- Autostart points at the native binary. D-Bus GetEnabled returns true and
  GetCorrectionConfig returns mode all with the user's exclusions intact.
- A second invocation exits with an already-running message; the first remains
  resident. Plasma StatusNotifierWatcher registered its item with ID multideck.
  Visual tray rendering/menu interactions remain unverified.
- KWin isScriptLoaded returns true; installed JavaScript matches the canonical
  source. The journal reports the daemon reachable and correction mode all.
- Disposable Konsole windows, first native Wayland then QT_QPA_PLATFORM=xcb,
  were moved DP-3 -> DP-2 -> DP-3. Both measured **800x600 -> 600x450 -> 800x600**.
  KWin logged desired/applied 0.750 outbound and 1.333 on return. Only test
  windows were manipulated, both were closed, and previous focus was restored.
- No new agent runtime error appeared during those checks. Earlier installer
  failure remains in the log as historical evidence. The agent stays running.
