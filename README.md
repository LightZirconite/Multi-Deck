# Multi-Deck

Keep floating windows close to the same physical size when moving between
displays of different pixel densities on **KDE Plasma 6 / Wayland**.

For example, on two panels of equal physical width, a window measuring
800 × 600 on a 2560 × 1440 display should measure 600 × 450 on a 1920 × 1080
display. Multi-Deck calculates that ratio from display data at runtime.
The default mode keeps the native resolutions, desktop layout and output
scales unchanged.

The Rust agent reads EDID and KScreen, watches for changes and provides a
tray menu. Its embedded [KWin script](kwin-script/contents/code/main.js)
handles window events. Multi-Deck runs as your desktop user. It needs no
network connection or system service.

## Build and inspect

Build with Rust, Cargo and a Linux C toolchain. The build downloads locked
dependencies if needed. Use `./build-linux.sh --offline` with a populated
Cargo cache.

```bash
./build-linux.sh
./dist/multideck --version
./dist/multideck status
./dist/multideck apply --dry-run
```

The build produces a single executable for the build system's architecture
and libraries. The commands above leave the desktop configuration unchanged.

## Install or upgrade

Run these commands from a Plasma session with `kscreen-doctor`,
`kpackagetool6`, `kwriteconfig6`, `qdbus6` and `kdialog` available.
The tray uses `xdg-open` to open files.

```bash
./dist/multideck install
"${XDG_DATA_HOME:-$HOME/.local/share}/Multi-Deck/bin/multideck"
```

Installation stops the previous agent, installs the matching executable and
KWin package, reloads the script and sets up login autostart. The second
command starts the agent immediately. Existing settings and restore points
are reused. If an old package directory occupies the executable path, the
installer backs it up before replacing it. The root `./install.sh` combines
the build and install steps.

The first run opens setup. Run `multideck setup` again from the binary
directory or use the tray to change your choices. **Ctrl+Alt+Shift+D**
pauses or resumes corrections. KDE can rebind this shortcut.

## Window behavior

- Drag a floating window to another display. A preview outlines its target
  size. Multi-Deck waits for release, accounts for resizing already done by
  the client and fits the result inside the destination work area.
- Pull a maximized window into the middle of another display. Multi-Deck
  uses its restored floating dimensions. Drop it on the top edge to use
  KDE's own maximize action if enabled. Side snapping and tiling stay with KDE.
- Maximized, partially maximized, fullscreen and tiled windows keep the
  geometry assigned by KWin. Deliberate interactive resizing also takes
  precedence. A move can still trigger application zoom.
- Zoom uses optional application-specific shortcuts. It requires `kdotool`,
  `ydotool`, a reachable user ydotoold socket and readable modifier state.
  It stops if focus or modifier state cannot be verified. The default ladders
  step down from 100%. Firefox zoom is opt-in because it persists per site.

## Settings

Open the configuration from the tray or edit
`${XDG_CONFIG_HOME:-$HOME/.config}/Multi-Deck/config.json`. Changes reload
automatically. Invalid edits leave the last valid settings active.

| Setting | Effect |
| --- | --- |
| `scaling.mode` = `off` (default) | Resize eligible windows without changing desktop scale. |
| `scaling.mode` = `once` | Apply output scales at agent startup. |
| `scaling.mode` = `watch` | Also re-evaluate after topology and configuration changes. |
| `scaling.applyPerOutputScale` = `false` | Disable automatic changes to output scales. |
| `referenceMonitor` | Choose a reference panel. The fallback is the lowest-density enabled display. |
| `monitors.<key>.windowSizePercent` | Desired physical width and height of floating windows on this panel, in percent. Defaults to 100. |
| `windowScaling.fitOnly` | Keep the current window size and fit it inside the destination work area. Defaults to `false` for density correction. |
| `windowScaling.excludedProcesses` | Exclude app IDs from geometry correction. This overrides the allow-list. |
| `windowScaling.x11CorrectionProcesses` | Allow extra geometry correction for selected apps when output scaling is active. |
| `zoom.enabled` = `false` | Preserve manual zoom on every display. No reset or zoom shortcuts are sent. |
| `zoom.evenWhenScaled` | Opt into extra zoom while output scaling is active. Normally suppressed. |

### Keep content readable on a more distant display

To make windows a little larger on a second panel, set its
`windowSizePercent` to `110` and leave the main panel at `100`.
Use the existing monitor key in `config.json` in place of `PANEL_KEY`.
For a panel missing from the file, the local `diagnose` report lists
stable keys. Keep the other settings and monitor entries.

```json
{
  "monitors": {
    "PANEL_KEY": { "windowSizePercent": 110 }
  },
  "windowScaling": { "enabled": true, "fitOnly": false },
  "zoom": { "enabled": false }
}
```

With equal-width 2560 and 1920 panels, the outgoing multiplier is
`1920 / 2560 × 110 / 100 = 0.825`. A 1600 × 1000 frame becomes
1320 × 825, physically 10% wider and taller. The return move uses the
inverse. Multi-Deck retains the ideal size across pixel rounding and
work-area limits until you resize the window or KDE takes over placement.
Applications can still impose their own size limits.

The preference accepts numbers from 25 to 400. It changes neither
application zoom nor output scaling. Save the file for automatic reload
and check the **Window size** column in `multideck status`. Changes
take effect on the next move between displays.

### Fit windows without density correction

Merge the following settings into the existing configuration to keep
application zoom under manual control and avoid routine window resizing.

```json
{
  "windowScaling": { "enabled": true, "fitOnly": true },
  "zoom": { "enabled": false }
}
```

In this mode, a floating window that straddles the boundary moves just
enough to fit. Only dimensions larger than the available space shrink.
Multi-Deck remembers the original size for the return trip unless the
window is resized manually or managed by KWin. Turning off zoom leaves
each application's current zoom level in place.

### Match physical density

To keep the denser desktop at native size while shrinking supported content
on the coarser one, leave output scaling and `fitOnly` off, enable zoom
and choose the denser reference.
Geometry correction by itself does not change font sizes or Plasma controls.

Automatic output scaling refuses targets below 100% to avoid XWayland
placement problems. It adjusts neighbouring positions in the same operation.
**Check the dry run first** if using a mixed or L-shaped layout. The current
layout calculation flattens it into a row or column.

## Recovery

State and logs live under `${XDG_DATA_HOME:-$HOME/.local/share}/Multi-Deck/`.
Pause and exit stop future corrections. They leave existing desktop scales
and application zoom in place.

| Command | Effect |
| --- | --- |
| `multideck diagnose` | Write a local report. Review it before sharing. |
| `multideck restore --dry-run` | Show the saved display changes without applying them. |
| `multideck restore` | Restore saved scales and positions after exiting the agent. |
| `multideck uninstall` | Stop the agent, restore the desktop, remove the script and autostart. |
| `multideck purge --dry-run` | Preview uninstall and removal of local settings and data. |

Reconnect and enable all saved outputs before restoration. Multi-Deck verifies
what KScreen actually applied. Incomplete restoration blocks purge. Older
scale-only backups cannot recover positions they never recorded.

## Development

Run `./check.sh` for the offline suite and `./tests/kwin-virtual.sh` after
building for an isolated compositor test. See [validation](VALIDATION.md)
and [project guidelines](AGENTS.md). Licensed under [MIT](LICENSE).
