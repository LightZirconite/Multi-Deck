# Working on Multi-Deck

Conventions and constraints for anyone — human or agent — changing this code.

## What this project is

A resident Windows agent that corrects the apparent size difference between
displays of different pixel densities. It is small on purpose: one executable,
no service, no driver, no network.

## Hard constraints

These are not preferences. Breaking any of them is a defect.

1. **NativeAOT must keep working.** No reflection-based serialisation, no
   `Activator.CreateInstance`, no dynamic assembly loading. JSON goes through
   the source-generated `ConfigJsonContext`.
2. **No elevation, ever.** Everything runs as the interactive user. If a change
   would need administrator rights, it does not belong here.
3. **No network access.** There is no HTTP client in this project and there must
   not be one. No telemetry, no update check, no crash reporting.
4. **System state must always be restorable.** The agent replaces system cursors
   process-wide. Every exit path — normal, tray-exit, panic hotkey, unhandled
   exception, `ProcessExit` — must call `SystemParametersInfo(SPI_SETCURSORS)`.
   If you add another piece of global state, it needs the same treatment plus a
   backup in `state.json`.
5. **Registry writes are limited to two values**: the autostart `Run` entry and
   `MMTaskbarEnabled`. Anything else needs a very good reason and a recorded
   backup.
6. **No monitor model, PPI or ratio may be hard-coded.** Everything is derived
   from EDID at runtime. The tool must work on hardware its author never saw.

## Architecture

```
Program.cs        entry point, CLI verbs, single-instance mutex, crash safety
AppHost.cs        hidden top-level window, message loop, tray, hotkey, timers
Engine.cs         display model: reference, managed set, correction ratios
Displays.cs       CCD enumeration, EDID parsing, physical dimensions
WindowScaler.cs   WinEvent hooks, transition detection, geometry
ZoomController.cs application zoom via synthesized keystrokes
CursorController.cs SetSystemCursor swapping
SystemIntegration.cs autostart + taskbar, with backup/restore
Wizard.cs         first-run setup
Dialogs.cs        TaskDialogIndirect wrapper
DragPreview.cs    layered click-through outline of the destination rectangle
TrayIcon.cs       notification area + runtime-generated icon
Config.cs         model, paths, atomic load/save
Strings.cs        EN/FR string table
Native.cs         all P/Invoke
```

The host window must stay a **real top-level window**, not `HWND_MESSAGE`.
Message-only windows do not receive broadcasts, and `WM_DISPLAYCHANGE` is a
broadcast — that is how a dock reconnect would be missed.

## Things that look like bugs but are not

- **`WindowScaler` measures the observed resize instead of assuming one.** It
  reads the window rectangle before and after a move and divides the desired
  ratio by the observed one. This is what makes the same code correct for
  per-monitor-aware applications (which Windows already rescales) and for
  everything else (which it does not), without probing DPI awareness.
- **`ZoomController` aborts when the window is not foreground.** That is the
  guard doing its job, not a failure. It also refuses to type while the user is
  physically holding a modifier.
- **The Steam Deck internal panel needs the EDID plausibility check.** Its first
  descriptor is not a detailed timing descriptor, so bytes 66–68 are not
  dimensions. Reading them blindly yields 60 × 60 mm and a ×4 ratio.
- **Displays whose EDID dimensions are unreadable get ratio 1.0.** Doing nothing
  is the only honest response to an unknown density.
- **`IsRealAppWindow` and `IsGeometryEligible` are deliberately separate.** Zoom
  and geometry are independent corrections and must not share a veto. They used
  to, and the consequence was that every *maximized* window silently lost its
  zoom as well as its resize — which is most chat and browser windows. If you
  add a new eligibility rule, decide which of the two it belongs to.
- **After `SetWindowPos`, the remembered rectangle is the *intended* one, not a
  read-back.** `SWP_ASYNCWINDOWPOS` queues the change to the owning thread, so
  reading the rectangle immediately returns the old geometry. Storing that
  poisons the next transition's `observed` ratio: a window sent to a 0.75
  display and back came home at 1.778× its original size. The same-monitor
  branch of `OnLocationChange` refreshes the rectangle to the real value once
  the application has applied it.

  Always test transitions as a **round trip**. A one-way move cannot expose this
  class of bug.
- **Correction happens at `MOVESIZEEND`, never during the drag.** This was tried
  and measured: Windows runs a modal move loop that reapplies the size captured
  when the drag began, so a mid-drag `SetWindowPos` is issued, logged, and
  silently overwritten on the next mouse move. Worse, marking the transition
  handled mid-drag suppressed the correct post-release correction. If you want
  the user to see the destination size while dragging, draw a layered preview
  overlay — do not try to resize the window.

## Testing pitfalls

- `& .\MultiDeck.exe --install` does **not** block: the binary is GUI subsystem,
  so the shell returns immediately and any following assertion races the
  install. Use `Start-Process -Wait`.
- A window launched from a script does not reliably become foreground, so the
  zoom path aborts by design. And a synthesized `SetCursorPos` + button-down on
  an inactive window is consumed as a click-to-activate rather than starting a
  drag. The most reliable evidence for the drag path is the log from real use.

## Facts established by measurement

Re-verify before contradicting any of these; they were measured, not assumed.

- `DisplayConfigSetDeviceInfo` with `SET_DPI_SCALE` and a relative value below
  the reported minimum returns `ERROR_SUCCESS` and the value reads back — but
  `GetDpiForMonitor` still reports 96 DPI. **Sub-100% scaling is clamped in the
  composition engine, not rejected at the API.**
- `CursorBaseSize` below 32 is stored and ignored: `SM_CXCURSOR` stays 32 and
  the live cursor bitmap stays 32 × 32. `SetSystemCursor` is the only way to get
  a smaller pointer.
- `GetWindowText` returns an empty string for a control owned by another
  process. Use `WM_GETTEXT` when testing keystroke delivery, or you will
  conclude `SendInput` is broken when it is not.

## Testing

There is no unit test project; the meaningful behaviour is all system
interaction. Verify changes against real displays:

```powershell
.\build.ps1
.\dist\MultiDeck.exe --status      # detection, ratios, EDID dimensions
```

Then, with the agent running, move a window between displays and check the log
line in `%LOCALAPPDATA%\Multi-Deck\logs\`:

```
'code' PL2745Q -> EK271 G: desired=0.750 observed=1.000 applied=0.750 880x640 -> 660x480
```

Set `"logLevel": "Debug"` in the config for per-display ratio dumps on every
topology change.

When scripting tests, note that a window launched from a script does not reliably
become the foreground window, so the zoom path will abort. That is the guard, not
a regression.

## Style

- English code and comments; the user-facing strings are bilingual via
  `Strings.cs`.
- Comments explain *why*, especially where the code looks odd — the Pack = 1 on
  `TASKDIALOGCONFIG`, the delegate fields kept alive for the hooks, the
  measure-don't-assume ratio.
- Every `catch` either logs or has a comment saying why swallowing is correct.

## Linux port (linux/)

A Python 3 port for KDE Plasma 6 / Wayland lives in `linux/`. The Windows
rules translate as follows:

1. **No elevation, ever.** Same rule. Everything runs as the user; ydotool
   talks to the user's own ydotoold socket.
2. **No network.** Same rule.
3. **EDID-derived only.** Same rule. EDID comes from
   `/sys/class/drm/card*-*/edid` — `stat` reports 0 bytes but reading yields
   the real blob; always read fully, never trust the size.
4. **Restorable state.** The global state here is per-output compositor
   scale. Before the first real apply, `kscreen.py` records each touched
   output's scale in `state.json` (`originalScales`); `--restore` and
   `--uninstall` reapply them.
5. **Every `except` logs or says why swallowing is correct.** Same rule.

Architecture:

```
__main__.py     CLI: bare = daemon; status, setup, install, apply, restore,
                uninstall, purge, diagnose
edid.py         sysfs enumeration + EDID parser (port of Displays.cs checks)
engine.py       display model, reference, ratios (port of Engine.cs)
kscreen.py      kscreen-doctor wrapper: query (-j JSON), atomic apply,
                originalScales backup/restore
daemon.py       GLib loop: sysfs topology poll (2 s, 1.5 s debounce), config
                hot-reload (0.7 s settle), flock single instance, D-Bus
                service org.multideck.Agent1
zoom.py         port of ZoomController.cs; keys via ydotool; SafeToSend via
                kdotool + EVIOCGKEY
tray.py         StatusNotifierItem + com.canonical.dbusmenu by hand over Gio
wizard.py       kdialog first-run flow + XDG autostart helpers
install.py      deploy/teardown/diagnose; install.sh is a thin wrapper
strings.py      EN/FR table
kwin-script/    KWin 6 companion script: X11 opt-in geometry correction
                (measure, don't assume), drag outline, panic shortcut
```

Reference-display fallback differs deliberately: the **lowest-density
enabled** display, not the primary, so every target scale is >= 1.0.
`referenceMonitor` still wins when set.

Facts established by measurement (Linux side; re-verify before
contradicting):

- `X-Plasma-API` must be a **top-level** key in a KWin script's
  `metadata.json`. Inside `KPlugin` the script silently never loads
  (`isScriptLoaded` false, no error logged).
- The KWin 6 script engine has **no `setTimeout`** — feature-detect and fall
  back to immediate correction at `interactiveMoveResizeFinished`.
- dbusmenu over PyGObject: elements of an `av` array must be explicit
  `GLib.Variant("(ia{sv}av)", …)` ("Expected GLib.Variant, but got tuple"
  otherwise), and `dict.get(prop) or default` is wrong for Variants —
  `GLib.Variant("b", False)` is falsy.
- `kscreen-doctor -j` per-output fields: `name`, `enabled`, `connected`,
  `scale`, `priority` (1 = primary), `rotation`, `currentModeId`,
  `modes[].size`. The output's top-level `size` is already rotated; take the
  resolution from the current **mode** or orientation matching breaks.
- **Changing an output's scale changes its logical size, and neighbours must
  be repositioned in the same atomic `kscreen-doctor` call.** 1920 px at
  scale 0.75 becomes 2560 logical px wide; leave the next output at x=1920
  and the logical rectangles overlap — KWin then *duplicates the shared
  region on both screens*. Observed live: apply alone → left part of the
  desktop mirrored on the second screen, windows displaced, maximized
  windows not covering the panel. `kscreen.layout_positions` exists because
  of this.
- With per-output scales applied, the compositor equalizes geometry **and**
  content density for every window — auto-zoom keystrokes on top of that
  double-correct the content. `zoom.py` suppresses zoom when
  `scaling.mode != "off"` unless `zoom.evenWhenScaled` is set.
- **Sub-100% output scales break XWayland clients.** With an output at
  0.75, observed live: an Electron/X11 app (Spotify) maximized onto only
  the top-left part of the output, and an X11 overlay (OpenWhispr's
  indicator) anchored to stale absolute coordinates after the layout
  moved. Wayland-native apps were unaffected. `engine.target_scales`
  therefore refuses targets below 1.0 — equalize upward (lowest-density
  display stays at 1.0), never downward.
- XWayland clients see the layout through an emulated XRandR whose sizes
  follow the *logical* output sizes; apps that cache absolute coordinates
  at startup keep them across layout changes until restarted.
- KWin script `print()` lands in the journal as plain `kwin_wayland[...]:`
  lines (no `js:` prefix here).

Testing pitfalls (Linux side):

- Never run `kdialog` from an automated test: it blocks waiting for a human.
  wizard.py keeps its logic in kdialog-free functions for that reason.
- Never fire ydotool sequences in tests; the guard abort path (active-window
  mismatch) is the safe evidence.
- Never test `--uninstall`/`--purge` against the real HOME: redirect
  `XDG_CONFIG_HOME`/`XDG_DATA_HOME` to a tmp dir. kpackagetool6 honors
  `XDG_DATA_HOME`, so the real KWin script is safe in a redirected run —
  verified.
- `kscreen-doctor` changes the live session; tests use `--dry-run`. Never run
  a real `--apply` (or anything else that reconfigures displays) on the
  user's session without an explicit request — a wrong layout there is
  immediately visible and disruptive.


## Native Linux implementation (linux-rs/)

The production Linux entrypoint is now Rust (`linux-rs/`), built by
`./build-linux.sh` into `dist/multideck`. Read `linux-rs/README.md` and
`linux-rs/VALIDATION.md` before changing the Linux port. Python sources remain
legacy reference/local work; do not maintain two production implementations.
The shared canonical KWin script remains in `linux/kwin-script/` and is embedded
with `include_str!`, so rebuild after any script change.

The Linux constraints above still apply. Specific current behavior:

- Default `scaling.mode=off` permits geometry correction for normal app windows;
  compositor scaling restricts correction to the X11 opt-in list. Exclusions
  always win. Pause is included in `GetCorrectionConfig`.
- KWin script callbacks query current configuration/factors for each transition;
  do not cache enabled-dependent ratios indefinitely. `outputChanged` during
  an interactive move must leave the original baseline untouched until release.
- Before a display mutation, hold `state.lock` and successfully save scales
  **and positions**. Do not swallow persistence/restore errors or purge after
  partial restoration. Keep legacy `originalScales` state readable.
- Never write to an executing binary's inode; stage and rename on installation.
- Captured child processes drain stdout/stderr concurrently and have deadlines.
- Invalid config reloads retain the previous settings; unreadable restore points
  block mutations. Read-only commands must not quarantine the user's files.
- Zoom aborts if modifier state is unobservable. Tests must never send input.
- `./linux-rs/check.sh` runs Rust format/Clippy/tests and Node KWin round-trip
  tests with isolated XDG paths; integration tests use fake commands and a
  private D-Bus bus. Real apply/restore still requires explicit authorization.

- KWin 6 exposes maximization via `maximizeMode` (vertical/horizontal bits).
  Check that before legacy properties; preserve partial maximization too.
- Output restoration must verify the resulting compositor state, not just a
  subprocess exit code. Read the restore snapshot while holding `state.lock`.
- Logical output changes can occur without EDID hotplug; the Rust daemon
  probes KScreen every five seconds. Installation unloads the previous script
  before reconfigure so updates take effect without restarting KWin.
