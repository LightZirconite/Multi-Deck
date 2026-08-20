"""Config and state persistence, port of Config.cs.

- config.json is user-editable; state.json is tool-owned so hand-editing the
  config can never destroy a restore point.
- Writes are atomic (temp file + rename) so a crash mid-write can never leave
  a truncated file behind.
- An unreadable file is quarantined to *.invalid and replaced with defaults.
- Paths: ~/.config/Multi-Deck/config.json and ~/.local/share/Multi-Deck/.

Schema notes versus the Windows Config.cs:
- taskbar.hideOnSecondaryDisplays is dropped: Plasma panels follow their
  screen's scale natively, there is nothing to work around.
- The cursor section is dropped entirely: KWin Wayland already scales the
  cursor per output, so CursorController.cs has no Linux counterpart.
- windowScaling.dragPreviewOpacity is dropped: the KWin drag preview is
  workspace.showOutline(), which has no opacity setting.
- scaling.mode ("off"|"once"|"watch") and scaling.applyPerOutputScale are
  Linux-specific: they drive kscreen.py, the replacement for window-level
  correction that Wayland makes native.
"""

from __future__ import annotations

import copy
import json
import os

from . import log

_CONFIG_HOME = os.environ.get("XDG_CONFIG_HOME") or os.path.join(
    os.path.expanduser("~"), ".config"
)
_DATA_HOME = os.environ.get("XDG_DATA_HOME") or os.path.join(
    os.path.expanduser("~"), ".local", "share"
)

CONFIG_DIR = os.path.join(_CONFIG_HOME, "Multi-Deck")
DATA_DIR = os.path.join(_DATA_HOME, "Multi-Deck")
CONFIG_FILE = os.path.join(CONFIG_DIR, "config.json")
STATE_FILE = os.path.join(DATA_DIR, "state.json")

# Zoom profiles ported verbatim from ZoomController.cs (ZoomOptions.DefaultProfiles).
# Process names are matched case-insensitively against the window's app id in a
# later phase; the Windows-only entries are harmless until then.
DEFAULT_CONFIG: dict = {
    "version": 1,
    "language": "auto",  # "auto", "en" or "fr"
    "enabled": True,
    # Stable key ("HwId#Serial") of the display whose apparent size is the
    # target. Empty means "pick the lowest-density enabled display".
    "referenceMonitor": "",
    # Emergency stop. Disables every correction.
    "panicHotkey": "ctrl+alt+shift+d",
    "logLevel": "Info",
    "logRetentionDays": 7,
    # Keyed by Monitor.stable_key.
    "monitors": {},
    "scaling": {
        # "off": never touch output scales; "once": apply at startup;
        # "watch": re-apply on hotplug/topology change.
        "mode": "off",
        # Master switch for the kscreen-doctor per-output scale path.
        "applyPerOutputScale": True,
    },
    "windowScaling": {
        # Geometric correction for legacy X11 (XWayland) windows, via the
        # companion KWin script. Wayland-native windows need nothing.
        "enabled": True,
        # Opt-in list of X11 app ids (resourceClass / desktopFileName,
        # lowercase) whose windows the KWin script resizes on output changes.
        # Distinct from excludedProcesses below: that one is a hard veto
        # ("never touch these"), this one is the allow-list ("only touch
        # these"). excludedProcesses always wins — so steam ships in both
        # lists, and correcting it requires removing it from the veto.
        "x11CorrectionProcesses": ["steam", "steamwebhelper"],
        "excludedProcesses": [
            "steam", "steamwebhelper", "gameoverlayui",
            "cs2", "hl2", "gmod",
            "explorer",
        ],
        "skipMaximized": True,
        "skipFullscreen": True,
        "settleDelayMs": 150,
        "showDragPreview": True,
        "minWindowSize": 120,
    },
    "zoom": {
        "enabled": True,
        "cooldownMs": 1500,
        "keyDelayMs": 35,
        # When per-output compositor scaling is in effect (scaling.mode set),
        # window geometry AND content density are already equalized, so the
        # keystroke zoom would double-correct and is suppressed. Set this to
        # True only if you run with scaling.mode "off" and want the
        # keystroke compensation regardless.
        "evenWhenScaled": False,
        "profiles": [
            {
                "name": "Chromium and Electron",
                # One ladder covers the whole family. 75% is a native stop, so
                # on a 1440p/1080p pair of the same size the match is exact.
                "enabled": True,
                "processes": [
                    # browsers
                    "chrome", "msedge", "brave", "vivaldi", "opera", "operagx",
                    "thorium", "chromium",
                    # chat and media
                    "spotify", "vesktop", "discord", "discordptb",
                    "discordcanary", "slack", "teams", "whatsapp", "signal",
                    "telegram", "element", "stremio", "plex", "youtubemusic",
                    # AI and productivity
                    "chatgpt", "claude", "perplexity", "notion", "obsidian",
                    "logseq", "todoist", "linear", "figma", "miro",
                    # developer tools
                    "postman", "insomnia", "bruno", "antigravity", "cursor",
                    "windsurf", "termius", "mongodbcompass", "azuredatastudio",
                    "beekeeper-studio",
                    # password managers
                    "1password", "bitwarden", "proton pass",
                ],
                "resetKey": "ctrl+0",
                "stepDownKey": "ctrl+minus",
                "ladder": [1.0, 0.90, 0.80, 0.75, 0.67, 0.50, 0.33, 0.25],
            },
            {
                "name": "Visual Studio Code",
                # VS Code zooms by powers of 1.2 and resets on Ctrl+NumPad0.
                # window.zoomPerWindow (on by default) keeps this per-window,
                # which is exactly what makes per-display zoom possible here.
                "enabled": True,
                "processes": ["code", "code - insiders", "vscodium"],
                "resetKey": "ctrl+numpad0",
                "stepDownKey": "ctrl+minus",
                "ladder": [1.0, 0.8333, 0.6944, 0.5787, 0.4823],
            },
            {
                "name": "Windows Terminal",
                # Steps the font size by 1pt from the 12pt default, so the
                # ladder is n/12. Three steps lands on exactly 0.75.
                "enabled": True,
                "processes": ["windowsterminal", "wt"],
                "resetKey": "ctrl+0",
                "stepDownKey": "ctrl+minus",
                "ladder": [1.0, 11 / 12, 10 / 12, 9 / 12, 8 / 12, 7 / 12],
            },
            {
                "name": "Notepad",
                # Windows 10 1809+ Notepad zooms in 10% steps.
                "enabled": True,
                "processes": ["notepad"],
                "resetKey": "ctrl+0",
                "stepDownKey": "ctrl+minus",
                "ladder": [1.0, 0.90, 0.80, 0.70, 0.60, 0.50],
            },
            {
                # Off by default, and deliberately so. Firefox has no 75% stop,
                # and its zoom is per *site* and persistent: driving it from
                # here would quietly rewrite the zoom level of every site you
                # visit on the secondary display. It also only scales page
                # content — tabs and the address bar stay at 100%.
                #
                # For a whole-UI match, set layout.css.devPixelsPerPx in
                # about:config instead. That is global to Firefox, so it only
                # makes sense if Firefox lives on the lower-density display.
                "name": "Firefox (content only — opt in, see comment)",
                "enabled": False,
                "processes": ["firefox", "librewolf", "waterfox", "zen"],
                "resetKey": "ctrl+0",
                "stepDownKey": "ctrl+minus",
                "ladder": [1.0, 0.90, 0.80, 0.67, 0.50],
            },
        ],
    },
}

DEFAULT_STATE: dict = {
    "setupCompleted": False,
    "setupVersion": "",
    "setupDate": "",
    # Connector name -> scale in effect before Multi-Deck first touched it.
    # This is the restore point; it lives in state.json precisely so that
    # editing config.json cannot destroy it.
    "originalScales": {},
}


def _merge(defaults: dict, loaded: dict) -> dict:
    """Defaults deep-merged with the loaded file: unknown keys survive,
    missing keys fall back to defaults, lists are replaced wholesale."""
    result = copy.deepcopy(defaults)
    for key, value in loaded.items():
        if isinstance(value, dict) and isinstance(result.get(key), dict):
            result[key] = _merge(result[key], value)
        else:
            result[key] = value
    return result


def _read(path: str, defaults: dict) -> dict:
    try:
        if not os.path.exists(path):
            return copy.deepcopy(defaults)
        with open(path, "r", encoding="utf-8") as fh:
            loaded = json.load(fh)
        if not isinstance(loaded, dict):
            raise ValueError("top-level value is not an object")
        return _merge(defaults, loaded)
    except (OSError, ValueError) as ex:
        log.error(f"{os.path.basename(path)} is unreadable; falling back to defaults.", ex)
        _quarantine(path)
        return copy.deepcopy(defaults)


def _write(path: str, data: dict) -> None:
    try:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump(data, fh, indent=2, ensure_ascii=False)
            fh.write("\n")
        os.replace(tmp, path)
    except OSError as ex:
        log.error(f"Could not write {os.path.basename(path)}.", ex)


def _quarantine(path: str) -> None:
    try:
        if os.path.exists(path):
            os.replace(path, path + ".invalid")
    except OSError:
        pass  # best effort; the caller already fell back to defaults


def load_config() -> dict:
    return _read(CONFIG_FILE, DEFAULT_CONFIG)


def save_config(cfg: dict) -> None:
    _write(CONFIG_FILE, cfg)


def load_state() -> dict:
    return _read(STATE_FILE, DEFAULT_STATE)


def save_state(state: dict) -> None:
    _write(STATE_FILE, state)
