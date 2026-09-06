"""Application zoom via synthesized keystrokes, port of ZoomController.cs.

Triggered by the KWin script calling WindowTransitioned over D-Bus. Matches
the window class against config zoom.profiles, picks the ladder entry
closest to the destination's correction, and types the application's own
zoom chords through ydotool.

Linux adaptations, kept deliberately conservative like the Windows original:

- Selection logic is the ported ClosestLadderIndex, applied to 1/ratio: the
  shipped ladders are step-*down* ladders, and on a denser destination
  (ratio > 1) the content must shrink, so the target zoom is the reciprocal.
  A ratio below 1 needs zoom-in, which a step-down ladder cannot express —
  the closest entry is then 1.0, i.e. reset only. Same asymmetry as Windows.
- SafeToSend (a): the target window class must still own the active window,
  checked with kdotool. Unverifiable means abort — the safe direction.
- SafeToSend (b): "never type while the user physically holds a modifier".
  Wayland hides input state from unprivileged clients, but on this machine
  /dev/input/event* is group/ACL-readable, so we query modifier state
  directly with EVIOCGKEY. When no input device is readable the guard is
  skipped — that is documented here because it is a real (small) hole: an
  unobservable modifier can merge with a synthesized chord.
- The sequence runs on a worker thread (ydotool subprocesses block on a
  socket round-trip). Only log writes cross back; the GLib loop never
  blocks. 140 ms settle before the reset chord, keyDelayMs between presses,
  guard re-checked before every press.
"""

from __future__ import annotations

import glob
import os
import shutil
import struct
import subprocess
import threading
import time

from . import log

# evdev key codes (linux/input-event-codes.h), QWERTY base.
_KEYCODES = {
    "escape": 1, "enter": 28, "tab": 15, "space": 57, "backspace": 14,
    "minus": 12, "equal": 13, "comma": 51, "period": 52,
    "up": 103, "down": 108, "left": 105, "right": 106,
    "1": 2, "2": 3, "3": 4, "4": 5, "5": 6, "6": 7, "7": 8, "8": 9,
    "9": 10, "0": 11,
    "q": 16, "w": 17, "e": 18, "r": 19, "t": 20, "y": 21, "u": 22,
    "i": 23, "o": 24, "p": 25,
    "a": 30, "s": 31, "d": 32, "f": 33, "g": 34, "h": 35, "j": 36,
    "k": 37, "l": 38,
    "z": 44, "x": 45, "c": 46, "v": 47, "b": 48, "n": 49, "m": 50,
    "numpad0": 82, "numpad1": 79, "numpad2": 80, "numpad3": 81,
    "numpad4": 75, "numpad5": 76, "numpad6": 77, "numpad7": 71,
    "numpad8": 72, "numpad9": 73,
}
_MODIFIERS = {
    "ctrl": 29, "control": 29, "alt": 56, "shift": 42,
    "super": 125, "meta": 125, "win": 125,
}
# Modifier bits for the EVIOCGKEY guard: both left and right variants.
_MODIFIER_HELD_CODES = (29, 97, 56, 100, 42, 54, 125, 126)

_KEY_MAX_BYTES = 96  # KEY_MAX is 0x2ff -> 768 bits


def parse_chord(chord: str) -> tuple[list[int], int] | None:
    """"ctrl+numpad0" -> ([29], 82). None when any part is unknown."""
    parts = [p.strip().lower() for p in chord.split("+") if p.strip()]
    if not parts:
        return None
    mods: list[int] = []
    for name in parts[:-1]:
        code = _MODIFIERS.get(name)
        if code is None:
            return None
        mods.append(code)
    key = _KEYCODES.get(parts[-1])
    if key is None:
        return None
    return mods, key


def chord_to_ydotool_args(chord: str) -> list[str] | None:
    """ydotool takes raw press/release events: "29:1 11:1 11:0 29:0"."""
    parsed = parse_chord(chord)
    if parsed is None:
        return None
    mods, key = parsed
    events = [f"{m}:1" for m in mods] + [f"{key}:1", f"{key}:0"]
    events += [f"{m}:0" for m in reversed(mods)]
    return events


def _ydotool_socket() -> str | None:
    candidates = [
        os.environ.get("YDOTOOL_SOCKET", ""),
        f"/run/user/{os.getuid()}/.ydotool_socket",
        "/run/ydotoold/socket",
        "/tmp/.ydotool_socket",
    ]
    for path in candidates:
        if path and os.path.exists(path):
            return path
    return None


class ZoomController:
    def __init__(self, daemon) -> None:
        self._daemon = daemon
        self._cooldown: dict[str, float] = {}
        self._available = shutil.which("ydotool") is not None \
            and _ydotool_socket() is not None
        if not self._available:
            # One clear warning, then zoom goes inert. The daemon must run
            # fine on machines without ydotoold.
            log.warn(
                "ydotool/ydotoold not available (no binary or no socket); "
                "application zoom is disabled."
            )

    # ----------------------------------------------------------- selection

    @staticmethod
    def closest_ladder_index(ladder: list[float], target: float) -> int:
        """Port of ZoomController.ClosestLadderIndex: the number of
        step-downs whose factor is closest to the target. This is what lets
        one profile serve any monitor combination."""
        if not ladder:
            return 0
        best, best_delta = 0, float("inf")
        for i, value in enumerate(ladder):
            delta = abs(value - target)
            if delta < best_delta:
                best, best_delta = i, delta
        return best

    @staticmethod
    def steps_for_ratio(ladder: list[float], ratio: float) -> int:
        """Destination ratio -> ladder steps. Port of the Windows semantics:
        the target is the display's RelativeScale itself — a lower-density
        destination (ratio < 1) shows content physically larger, so it gets
        zoomed *out* to the closest ladder stop. Ratios above 1.0 land on
        the reset stop: a step-down ladder cannot zoom in, by design."""
        if ratio <= 0 or ratio != ratio:
            return 0
        return ZoomController.closest_ladder_index(ladder, ratio)

    # ---------------------------------------------------------- D-Bus entry

    def on_transition(self, window_class: str, from_output: str,
                      to_output: str) -> None:
        daemon = self._daemon
        opts = daemon.config.get("zoom", {})
        if not self._available:
            return
        if not daemon.active or not daemon.config.get("enabled", True):
            return
        if not opts.get("enabled", True):
            return
        # Double-correction guard: with per-output scales actually applied,
        # the compositor already equalizes geometry AND content density for
        # every window (native and XWayland alike). Sending the app's own
        # zoom-out keys on top would shrink the content a second time.
        # zoom.evenWhenScaled is the escape hatch for users who keep scales
        # off but still want the keystroke compensation.
        scaling = daemon.config.get("scaling", {})
        if (scaling.get("applyPerOutputScale", True)
                and scaling.get("mode", "off") != "off"
                and not opts.get("evenWhenScaled", False)):
            log.debug(
                f"Zoom '{window_class}' suppressed: compositor scaling is "
                f"in effect (set zoom.evenWhenScaled to override)."
            )
            return
        if not window_class:
            return

        profile = self._find_profile(opts, window_class)
        if profile is None:
            return

        now = time.monotonic()
        cooldown_ms = int(opts.get("cooldownMs", 1500))
        if now < self._cooldown.get(window_class, 0.0):
            return
        self._cooldown[window_class] = now + cooldown_ms / 1000.0
        if len(self._cooldown) > 128:
            self._prune(now)

        dest = daemon.eng.find(to_output)
        if dest is None:
            return
        ratio = daemon.eng.relative_scale(dest)
        ladder = [float(v) for v in profile.get("ladder", [1.0])]
        steps = self.steps_for_ratio(ladder, ratio)

        reset = chord_to_ydotool_args(profile.get("resetKey", "ctrl+0"))
        step = chord_to_ydotool_args(profile.get("stepDownKey", "ctrl+minus"))
        if reset is None or (steps > 0 and step is None):
            log.warn(
                f"Zoom profile for '{window_class}': unparsable key chord "
                f"(resetKey={profile.get('resetKey')!r}, "
                f"stepDownKey={profile.get('stepDownKey')!r})."
            )
            return

        reached = ladder[steps] if steps < len(ladder) else ratio
        log.info(
            f"Zoom '{window_class}' on {to_output}: ratio={ratio:.3f}, "
            f"ladder match={reached:.3f} ({steps} step(s) after reset)."
        )
        key_delay = max(10, int(opts.get("keyDelayMs", 35))) / 1000.0
        threading.Thread(
            target=self._run_sequence,
            args=(window_class, reset, step or reset, steps, key_delay),
            daemon=True, name="multideck-zoom",
        ).start()

    @staticmethod
    def _find_profile(opts: dict, window_class: str) -> dict | None:
        wanted = window_class.lower()
        for profile in opts.get("profiles", []):
            if not profile.get("enabled", True):
                continue
            for name in profile.get("processes", []):
                if str(name).lower() == wanted:
                    return profile
        return None

    def _prune(self, now: float) -> None:
        stale = [k for k, until in self._cooldown.items() if until < now]
        for k in stale:
            del self._cooldown[k]

    # -------------------------------------------------------------- guards

    def _safe_to_send(self, window_class: str) -> bool:
        """Port of SafeToSend, Wayland edition: (a) the class must still own
        the active window (kdotool), (b) no modifier physically held
        (EVIOCGKEY). Either check failing closed = abort."""
        if not self._active_window_matches(window_class):
            return False
        if self._any_modifier_held():
            log.debug("Zoom aborted: a modifier is physically held.")
            return False
        return True

    @staticmethod
    def _active_window_matches(window_class: str) -> bool:
        try:
            wid = subprocess.run(
                ["kdotool", "getactivewindow"],
                capture_output=True, text=True, timeout=5,
            ).stdout.strip()
            if not wid:
                return False
            cls = subprocess.run(
                ["kdotool", "getwindowclassname", wid],
                capture_output=True, text=True, timeout=5,
            ).stdout.strip()
            return cls.lower() == window_class.lower()
        except (OSError, subprocess.SubprocessError) as ex:
            log.debug(f"Zoom guard: kdotool failed ({ex}); aborting.")
            return False

    @staticmethod
    def _any_modifier_held() -> bool:
        """EVIOCGKEY on every readable input device; a modifier reported by
        any of them counts. Unreadable devices (the common case on locked-down
        systems) are simply skipped — see the module docstring for why that
        hole is accepted."""
        # _IOR('E', 0x18, 96) — direction read, type 'E', nr 0x18 (EVIOCGKEY).
        eviocgkey = (2 << 30) | (_KEY_MAX_BYTES << 16) | (0x45 << 8) | 0x18
        for path in glob.glob("/dev/input/event*"):
            if not os.access(path, os.R_OK):
                continue
            try:
                with open(path, "rb") as dev:
                    import fcntl
                    state = fcntl.ioctl(dev, eviocgkey,
                                        bytes(_KEY_MAX_BYTES), True)
                if len(state) < _KEY_MAX_BYTES:
                    state = state + bytes(_KEY_MAX_BYTES - len(state))
                for code in _MODIFIER_HELD_CODES:
                    if state[code // 8] & (1 << (code % 8)):
                        return True
            except OSError:
                continue  # not a keyboard, or revoked: other devices remain
        return False

    # ------------------------------------------------------------ sequence

    def _send(self, events: list[str]) -> bool:
        try:
            proc = subprocess.run(
                ["ydotool", "key", *events],
                capture_output=True, text=True, timeout=5,
            )
        except (OSError, subprocess.SubprocessError) as ex:
            log.error("ydotool invocation failed.", ex)
            return False
        if proc.returncode != 0:
            log.error(f"ydotool key exited {proc.returncode}: {proc.stderr.strip()}")
            return False
        return True

    def _run_sequence(self, window_class: str, reset: list[str],
                      step: list[str], steps: int, key_delay: float) -> None:
        try:
            # Let the drag finish and focus settle before touching the
            # keyboard.
            time.sleep(0.140)
            if not self._safe_to_send(window_class):
                log.debug("Zoom aborted: window is no longer the active window.")
                return
            if not self._send(reset):
                return
            for _ in range(steps):
                time.sleep(key_delay)
                if not self._safe_to_send(window_class):
                    log.debug("Zoom aborted mid-sequence: focus changed.")
                    return
                if not self._send(step):
                    return
        except Exception as ex:  # the daemon loop must never see this die
            log.error("Zoom sequence failed.", ex)
