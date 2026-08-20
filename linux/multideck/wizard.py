"""First-run setup via kdialog, port of Wizard.cs.

Same flow as the Windows wizard: overview of the detected displays, pick
the reference, per-display opt-in, feature toggles, write config + state.
Every kdialog call is a subprocess with a generous timeout; cancellation
(Esc / closing the dialog) aborts the wizard without writing anything, and
the daemon simply continues with defaults.

Non-interactive pieces (overview text, result application, autostart
management) are separate functions so they can be exercised without a human
clicking through dialogs.
"""

from __future__ import annotations

import datetime
import os
import subprocess
import sys

from . import __version__, config, log
from .strings import t

# A human needs time to read; a hung session must not wedge the daemon.
_KDIALOG_TIMEOUT_S = 900

AUTOSTART_FILE = os.path.join(
    os.environ.get("XDG_CONFIG_HOME") or os.path.join(os.path.expanduser("~"), ".config"),
    "autostart", "multideck.desktop",
)


# ------------------------------------------------------------ autostart

def autostart_installed() -> bool:
    return os.path.exists(AUTOSTART_FILE)


def install_autostart(exec_cmd: str | None = None, workdir: str | None = None) -> None:
    """XDG autostart entry. With no arguments it targets the source
    checkout (Path= pins the working directory so `python3 -m multideck`
    resolves); install.py passes the installed launcher instead."""
    if exec_cmd is None:
        exec_cmd = f"{sys.executable} -m multideck"
        workdir = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    lines = [
        "[Desktop Entry]",
        "Type=Application",
        "Name=Multi-Deck",
        "Comment=Per-display density correction agent",
        f"Exec={exec_cmd}",
    ]
    if workdir:
        lines.append(f"Path={workdir}")
    lines += [
        "Icon=multideck",
        "Terminal=false",
        "X-GNOME-Autostart-enabled=true",
    ]
    try:
        os.makedirs(os.path.dirname(AUTOSTART_FILE), exist_ok=True)
        with open(AUTOSTART_FILE, "w", encoding="utf-8") as fh:
            fh.write("\n".join(lines) + "\n")
        log.info(f"Autostart entry written to {AUTOSTART_FILE}")
    except OSError as ex:
        log.error("Could not write the autostart entry.", ex)


def remove_autostart() -> None:
    try:
        if os.path.exists(AUTOSTART_FILE):
            os.unlink(AUTOSTART_FILE)
            log.info("Autostart entry removed.")
    except OSError as ex:
        log.error("Could not remove the autostart entry.", ex)


# ------------------------------------------------------------ wizard

def displays_overview(eng) -> str:
    """Text shown in the wizard's first dialog. Separated from kdialog so it
    is testable without a GUI."""
    lines = []
    for m in eng.monitors:
        ratio = eng.relative_scale(m)
        ppi = f"{m.ppi:.0f} PPI" if m.ppi > 1 else t("wizard.ppi_unknown")
        tag = f" [{t('status.reference_tag')}]" if (
            eng.reference and m.stable_key == eng.reference.stable_key) else ""
        lines.append(f"• {m.connector} — {m.model}: "
                     f"{m.pixel_width}x{m.pixel_height}, {ppi}, "
                     f"{t('wizard.ratio')} {ratio:.2f}{tag}")
    return "\n".join(lines)


def apply_result(cfg: dict, state: dict, result: dict, save: bool = True) -> None:
    """Writes the wizard's choices into config and state. Kept free of any
    kdialog call so it can be tested headlessly."""
    cfg["referenceMonitor"] = result.get("reference", "")
    monitors = cfg.setdefault("monitors", {})
    for stable_key, rule in result.get("manage", {}).items():
        monitors[stable_key] = {
            "name": rule.get("name", ""),
            "manage": bool(rule.get("manage", True)),
            "scaleOverride": None,
        }
    scaling = cfg.setdefault("scaling", {})
    scaling["applyPerOutputScale"] = bool(result.get("apply_scales", True))
    # Per-output scale is the whole point of the Linux port: opting in means
    # the daemon watches hotplug and keeps the scales right.
    scaling["mode"] = "watch" if scaling["applyPerOutputScale"] else "off"
    cfg.setdefault("windowScaling", {})["enabled"] = bool(result.get("x11_resize", True))
    cfg.setdefault("zoom", {})["enabled"] = bool(result.get("zoom", True))

    state["setupCompleted"] = True
    state["setupVersion"] = __version__
    state["setupDate"] = datetime.date.today().isoformat()

    if save:
        config.save_config(cfg)
        config.save_state(state)

    if result.get("autostart"):
        install_autostart()
    else:
        remove_autostart()


def _kdialog(args: list[str]) -> tuple[int, str]:
    """Returns (exit_code, stdout). 0 means the user confirmed."""
    try:
        proc = subprocess.run(
            ["kdialog", *args], capture_output=True, text=True,
            timeout=_KDIALOG_TIMEOUT_S,
        )
        return proc.returncode, proc.stdout.strip()
    except (OSError, subprocess.SubprocessError) as ex:
        log.error("kdialog invocation failed.", ex)
        return -1, ""


def run_wizard(eng, cfg: dict, state: dict) -> bool:
    """Interactive first-run flow. Returns True when setup completed."""
    log.info("First-run wizard starting.")

    # 1. Overview of what was detected.
    rc, _ = _kdialog(["--title", t("wizard.title"),
                      "--msgbox", t("wizard.overview",
                                    displays=displays_overview(eng))])
    if rc != 0:
        log.info("Wizard cancelled at the overview step.")
        return False

    # 2. Reference display: radiolist, engine's pick preselected.
    args = ["--title", t("wizard.title"), "--radiolist",
            t("wizard.pick_reference")]
    for m in eng.monitors:
        selected = "on" if (eng.reference and m.stable_key == eng.reference.stable_key) else "off"
        args += [m.stable_key, f"{m.connector} — {m.describe()}", selected]
    rc, choice = _kdialog(args)
    if rc != 0 or not choice:
        log.info("Wizard cancelled at the reference step.")
        return False
    reference_key = choice

    # 3. Per-display opt-in, for displays worth correcting: usable EDID and
    # a ratio that actually differs from the reference. Unknown-density
    # panels get ratio 1.0 anyway, so asking would be noise.
    manage: dict[str, dict] = {}
    for m in eng.monitors:
        if m.stable_key == reference_key:
            continue
        if m.ppi <= 1 or abs(eng.relative_scale(m) - 1.0) <= 0.01:
            continue
        rc, _ = _kdialog(["--title", t("wizard.title"),
                          "--yesno", t("wizard.manage_display",
                                       description=f"{m.connector} — {m.describe()}")])
        if rc == -1:
            return False  # kdialog itself broke; yes/no answers are 0/1
        manage[m.stable_key] = {"name": m.model, "manage": rc == 0}

    # 4. Feature toggles.
    features = {}
    for key, label in (
        ("apply_scales", "wizard.feat_scales"),
        ("x11_resize", "wizard.feat_x11"),
        ("zoom", "wizard.feat_zoom"),
        ("autostart", "wizard.feat_autostart"),
    ):
        rc, _ = _kdialog(["--title", t("wizard.title"),
                          "--yesno", t(label)])
        if rc == -1:
            return False
        features[key] = rc == 0

    # 5. Persist.
    apply_result(cfg, state, {
        "reference": reference_key,
        "manage": manage,
        **features,
    })
    log.info("First-run wizard completed.")
    return True
