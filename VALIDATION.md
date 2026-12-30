# Testing Multi-Deck

Run from the repository root with a populated Cargo cache.

```bash
./check.sh
./build-linux.sh --offline
./tests/kwin-virtual.sh
./tests/kwin-virtual.sh --xwayland
git diff --check
```

## Offline suite

`check.sh` runs Rust formatting, Clippy with warnings denied, unit and CLI
integration tests, a JavaScript syntax check and the KWin behavior tests.
It needs Rust with rustfmt and Clippy, Node.js, Bash, `dbus-run-session`
and `gdbus`. The process must be able to create a private Unix socket.

- The Rust tests cover EDID parsing, display selection, managed outputs,
  density overrides, layout, restore points, installer upgrades and zoom
  guards. The embedded KWin script and metadata must match the source.
- [CLI tests](tests/cli.rs) use temporary XDG directories, fake desktop
  tools and the actual executable. The private D-Bus test checks both
  directions of a transition, exclusions, pause, reload, logical topology
  changes, single-instance protection and shutdown.
- [KWin tests](tests/kwin.test.cjs) execute the actual script with simulated
  window signals and D-Bus replies. They cover drags, restored sizes,
  edge drops, partial maximization, tiles, preview lifetime, late replies
  and frame notifications arriving on either side of an output change.

## Virtual compositor

[The optional desktop test](tests/kwin-virtual.sh) starts KWin with
`--virtual`, a private session bus, temporary HOME and XDG directories and
two virtual outputs. It requires a working Plasma 6 installation with
`kwin_wayland`, `kscreen-doctor`, `qdbus6` and Konsole. It uses
`dist/multideck` and the current KWin source, so rebuild after editing.

The fixture supplies a scale override because virtual outputs have no
EDID. Automatic output scaling and zoom are disabled. The test moves only
a disposable Konsole window through KWin methods without keyboard or
pointer injection. The default uses native Wayland. The optional
`--xwayland` run needs Xwayland and Qt's xcb plugin and uses shared
memory for the virtual display. Each step waits for a new frame and mode.

| Case | Source | Destination | Return |
| --- | --- | --- | --- |
| Floating | 800 × 600 | 600 × 450 | 800 × 600 |
| Maximized | 1440 × 960, mode 3 | 1440 × 960, mode 3 | 1440 × 960, mode 3 |
| Fit only after hot reload | 800 × 600 | 800 × 600 at x=1440 | 800 × 600 at x=640 |
| 110% on the second output, three round trips | 800 × 600 | 660 × 495 | 800 × 600 |
| Limited by work area, starting on the second output | 1320 × 880 | 1440 × 960 | 1320 × 880 |

The fit-only test deliberately places part of the window across the shared
edge at x=1440 in each direction. The virtual desktops use the same output
size. Node tests also exercise unequal work areas, oversize windows, a
late client resize and manual resizing between moves. Rust tests check
that disabling zoom prevents both reset and step commands.

The last two cases reload the per-monitor preference without changing
the fixture's display scales. The last case starts from a newly chosen
size that would require 1600 pixels of width on a 1440-pixel output.
The return trip must recover the full original width. Node tests also
simulate whole-pixel client rounding on repeated crossings.

## Physical desktop acceptance

A virtual run does not exercise a real pointer or every client's Wayland
and XWayland behavior. On an authorized test desktop, check both directions
of each move with native and XWayland clients.

1. Inspect `status` and verify the current modes, EDID sizes and ratios.
2. Drag a floating window across the boundary and back. Check its outline
   and final size. Repeat with a quick reversal and a cancelled drag.
3. Pull a maximized window to the middle of the other display. It should
   use its restored size. Repeat with a top-edge drop and check KDE's
   native maximize action, then test side tiling and partial maximization.
4. Test manual resizing across a boundary, pause/resume, a dock reconnect
   and a change of layout without disconnecting the display.

Use only dry runs for display operations unless a live test is explicitly
authorized. A real apply/restore check must compare scales **and positions**
before and after the round trip. Never automate zoom input or wizard dialogs.
