# Multi-Deck

Multi-Deck is a Linux desktop agent for KDE Plasma 6 on Wayland. Rust owns
display detection, correction policy, storage, IPC and the tray. The embedded
KWin script observes windows and applies geometry through the compositor.

## Entry points

- `src/main.rs` dispatches CLI verbs. `src/daemon.rs` owns the event loop,
  config reloads and the `org.multideck.Agent1` D-Bus interface.
- `src/edid.rs` and `src/engine.rs` determine physical densities and ratios.
  `src/kscreen.rs` queries and changes the logical desktop layout.
- `kwin-script/contents/code/main.js` handles window events. `src/install.rs`
  embeds it with `include_str!`. Keep `X-Plasma-API` at the top level of
  `kwin-script/metadata.json` or KWin can silently skip loading it.
- `src/config.rs` owns XDG config and recovery files. `src/zoom.rs` guards
  application zoom. The wizard and tray use the EN/FR table in `src/strings.rs`.

## Safety

- Run as the interactive user. No privilege escalation, network clients,
  telemetry or background system service.
- Preserve unknown config keys, the last good settings on invalid reloads
  and unreadable files on disk. Block mutations on unreadable recovery data.
- Hold `state.lock` across each display transaction, including reading the
  restore point. Persist original scales **and positions** before changing
  any output. Keep the earliest values and support scale-only backups.
- Apply scales and neighbour positions together. Overlapping logical outputs
  can mirror parts of the desktop. Verify the resulting layout by reading it
  back. A failed or partial restore must prevent purge.
- Install by staging and renaming the executable. Unload the previous KWin
  script before reconfigure. Preserve data from older installations.
- Drain captured stdout and stderr concurrently with deadlines. Log errors
  or explain why ignoring them is safe. Keep code and comments in English.

## Display and window invariants

- Read sysfs EDID to EOF even when stat reports zero bytes. Only use fine
  dimensions from a plausible detailed timing descriptor. Use the current
  mode's physical resolution before rotation. Never hard-code panel data.
- Prefer the configured reference, then the lowest-density enabled panel.
  Unknown densities are neutral unless explicitly overridden. Never apply
  compositor scales below 100% because they break XWayland geometry.
- Monitor logical KScreen changes as well as connector events. With
  `scaling.mode=off`, correct ordinary windows. With output scaling active,
  restrict extra geometry changes to the X11 opt-in list. Respect exclusions,
  pause and configuration changes on every transition.
- Let KWin handle maximization (including either bit of `maximizeMode`),
  fullscreen, snapping and tiling. Never write geometry during a drag.
  Preserve the floating source size through output changes until release.
  Measure resizes already applied and remember the intended rectangle until
  KWin reports the result. Discard replies for superseded moves.
- Geometry and zoom are independent. Check foreground and modifier state
  before every chord. If either is unknown, abort. Suppress double zoom
  under compositor scaling unless explicitly enabled.

## Checks

- Run `./check.sh` for offline Rust formatting, Clippy, unit and integration
  tests and Node KWin tests. Run `./build-linux.sh --offline` to rebuild
  `dist/multideck` after script changes. See [VALIDATION.md](VALIDATION.md).
- Test transitions in both directions. Exercise delayed replies, drag
  cancellation, maximization and tiling. KWin 6 can lack `setTimeout`.
- Use temporary HOME/XDG directories, fake desktop tools and a private
  D-Bus session in integration tests. Never open kdialog or send input in
  tests. Never run uninstall or purge against the real home during tests.
- Use `status` or `apply --dry-run` for inspection. Live installation and
  display changes, including apply and restore, require explicit permission.
