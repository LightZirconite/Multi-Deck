"""Deployment, teardown and diagnostics — the Linux counterpart of
SystemIntegration.cs's install/backup/restore duties.

Single source of truth for `--install` / `--uninstall` / `--purge` /
`--diagnose`; linux/install.sh is a thin wrapper over `--install`. No root,
no network. Uninstall honours the restorability rule: recorded original
scales are reapplied before anything is removed.
"""

from __future__ import annotations

import datetime
import fcntl
import os
import shutil
import signal
import subprocess
import sys
import time

from . import __version__, config, engine, kscreen, log, wizard
from .daemon import LOCK_FILE
from .strings import t

BIN_DIR = os.path.join(config.DATA_DIR, "bin")
PKG_DEST = os.path.join(BIN_DIR, "multideck")
LAUNCHER = os.path.join(BIN_DIR, "multideck-run")
KWIN_SCRIPT_ID = "multideck"
KWIN_SCRIPTS_DIR = os.path.join(os.path.dirname(config.DATA_DIR), "kwin", "scripts")

LAUNCHER_TEMPLATE = """#!/usr/bin/env bash
# Launches the installed Multi-Deck package (bin/ holds the multideck package).
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHONPATH="$here" exec python3 -m multideck "$@"
"""


def _package_source() -> str:
    return os.path.dirname(os.path.abspath(__file__))


def _kwin_script_source() -> str:
    return os.path.join(os.path.dirname(_package_source()), "kwin-script")


def _run(cmd: list[str], timeout: int = 30) -> tuple[int, str]:
    """Best-effort subprocess; never raises."""
    try:
        proc = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        return proc.returncode, (proc.stdout + proc.stderr).strip()
    except (OSError, subprocess.SubprocessError) as ex:
        log.error(f"Command failed: {' '.join(cmd)}", ex)
        return -1, str(ex)


# --------------------------------------------------------------- install

def install(out=print) -> bool:
    """Copy the package, install/upgrade + enable the KWin script, register
    autostart. Never touches display scales."""
    ok = True

    # 1. Deploy the package (no __pycache__, no stale files).
    try:
        os.makedirs(BIN_DIR, exist_ok=True)
        shutil.copytree(
            _package_source(), PKG_DEST, dirs_exist_ok=True,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc"))
        with open(LAUNCHER, "w", encoding="utf-8") as fh:
            fh.write(LAUNCHER_TEMPLATE)
        os.chmod(LAUNCHER, 0o755)
        out(t("install.deployed", path=BIN_DIR))
    except OSError as ex:
        log.error("Package deployment failed.", ex)
        out(t("install.failed", error=ex))
        return False

    # 2. KWin script: upgrade when already installed, install otherwise.
    kwin_src = _kwin_script_source()
    already = os.path.isdir(os.path.join(KWIN_SCRIPTS_DIR, KWIN_SCRIPT_ID))
    rc, output = _run(["kpackagetool6", "-t", "KWin/Script",
                       "-u" if already else "-i", kwin_src])
    if rc != 0:
        ok = False
        log.error(f"kpackagetool6 failed: {output}")
    out(t("install.kwin_script", detail=output.splitlines()[-1] if output else "?"))
    # Enable + reload (no-op outside a KWin session; still correct then).
    _run(["kwriteconfig6", "--file", "kwinrc", "--group", "Plugins",
          "--key", f"{KWIN_SCRIPT_ID}Enabled", "true"])
    rc, _ = _run(["qdbus6", "org.kde.KWin", "/KWin", "reconfigure"], timeout=10)
    if rc != 0:
        # KWin not reachable (e.g. running from a TTY): the script is
        # enabled in kwinrc and will load at the next login.
        log.info("KWin reconfigure skipped (not reachable).")

    # 3. Autostart, pointing at the installed launcher.
    wizard.install_autostart(exec_cmd=LAUNCHER, workdir=None)
    out(t("install.autostart", path=wizard.AUTOSTART_FILE))

    out(t("install.done" if ok else "install.done_with_errors"))
    return ok


# ------------------------------------------------------------- uninstall

def daemon_pid() -> int | None:
    """Pid of the running agent, or None. The flock is the source of truth:
    a stale pid in an unlocked file means nothing."""
    try:
        fd = os.open(LOCK_FILE, os.O_RDWR)
    except OSError:
        return None
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
            return None  # lock was free: no daemon holds it
        except OSError:
            pass
        with os.fdopen(os.dup(fd), "r") as fh:
            return int(fh.read().strip() or "0") or None
    except (OSError, ValueError):
        return None
    finally:
        os.close(fd)


def _stop_daemon(out, dry_run: bool) -> None:
    pid = daemon_pid()
    if pid is None:
        out(t("uninstall.not_running"))
        return
    if dry_run:
        out(t("uninstall.would_stop", pid=pid))
        return
    try:
        os.kill(pid, signal.SIGTERM)
    except OSError as ex:
        log.warn(f"Could not signal pid {pid}: {ex}")
    for _ in range(30):  # up to 3 s for a clean exit
        if daemon_pid() is None:
            break
        time.sleep(0.1)
    out(t("uninstall.stopped", pid=pid))


def uninstall(purge: bool = False, dry_run: bool = False, out=print) -> bool:
    _stop_daemon(out, dry_run)

    if dry_run:
        out(t("uninstall.would_remove", path=wizard.AUTOSTART_FILE))
    else:
        wizard.remove_autostart()
        out(t("uninstall.autostart_removed"))

    # Disable first, so a running KWin drops the script before its files go.
    disable = ["kwriteconfig6", "--file", "kwinrc", "--group", "Plugins",
               "--key", f"{KWIN_SCRIPT_ID}Enabled", "false"]
    reconfigure = ["qdbus6", "org.kde.KWin", "/KWin", "reconfigure"]
    remove = ["kpackagetool6", "-t", "KWin/Script", "-r", KWIN_SCRIPT_ID]
    if dry_run:
        out("dry-run: " + " ".join(remove))
    else:
        _run(disable)
        _run(reconfigure, timeout=10)
        rc, output = _run(remove)
        if rc == 0:
            out(t("uninstall.kwin_removed"))
        else:
            out(t("install.failed", error=output))

    # Restorability: put the recorded original scales back before leaving.
    result = kscreen.restore_scales(dry_run=dry_run)
    if result.get("saved"):
        if result["command"]:
            verb = t("uninstall.restored" if not dry_run else "uninstall.would_restore")
            out(verb + ": " + ", ".join(
                f"{n} -> {s:.2f}" for n, s in result["saved"].items()))
        else:
            out(t("restore.up_to_date"))
    else:
        out(t("restore.empty"))

    if purge:
        for path in (config.CONFIG_DIR, config.DATA_DIR):
            if dry_run:
                out(t("uninstall.would_remove", path=path))
            else:
                shutil.rmtree(path, ignore_errors=True)
                out(t("uninstall.removed", path=path))
    out(t("uninstall.done"))
    return True


# -------------------------------------------------------------- diagnose

def _read_text(path: str, limit: int = 100_000) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as fh:
            return fh.read(limit)
    except OSError as ex:
        return f"(unreadable: {ex})"


def diagnose(out=print) -> str:
    """Self-contained Markdown report, mirror of CmdDiagnose."""
    import platform

    cfg = config.load_config()
    state = config.load_state()
    eng = engine.Engine(cfg, state)

    rc, os_release = _run(["sh", "-c",
                           ". /etc/os-release && echo $PRETTY_NAME"])
    _, plasma = _run(["plasmashell", "--version"], timeout=10)
    pid = daemon_pid()
    _, script_info = _run(["kpackagetool6", "-t", "KWin/Script",
                           "-s", KWIN_SCRIPT_ID], timeout=10)
    _, loaded = _run(["qdbus6", "org.kde.KWin", "/Scripting",
                      "org.kde.kwin.Scripting.isScriptLoaded", KWIN_SCRIPT_ID],
                     timeout=10)

    lines = [
        f"# Multi-Deck diagnostics — {datetime.datetime.now().isoformat(timespec='seconds')}",
        "",
        "## System",
        "",
        f"- Multi-Deck: {__version__}",
        f"- OS: {os_release or platform.platform()}",
        f"- Kernel: {platform.release()}",
        f"- Plasma: {plasma or 'unknown'}",
        f"- Python: {platform.python_version()}",
        f"- Session: {os.environ.get('XDG_SESSION_TYPE', 'unknown')}",
        "",
        "## Status",
        "",
        f"- Daemon: {'running (pid ' + str(pid) + ')' if pid else 'not running'}",
        f"- KWin script loaded: {loaded or 'unknown'}",
        f"- Reference: {eng.reference.describe() if eng.reference else 'none'}",
        "",
        "## Displays",
        "",
        "| Connector | Model | Stable key | Resolution | Physical (mm) | PPI | Ratio | Target | Current | Managed | Enabled |",
        "|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for m in eng.monitors:
        lines.append(
            f"| {m.connector} | {m.model} | `{m.stable_key}` | "
            f"{m.pixel_width}x{m.pixel_height} | {m.width_mm:.0f}x{m.height_mm:.0f} | "
            f"{m.ppi:.1f} | {eng.relative_scale(m):.3f} | "
            f"{eng.relative_scale(m):.2f} | {m.current_scale:.2f} | "
            f"{eng.is_managed(m)} | {m.enabled} |")
    lines += [
        "",
        "## config.json",
        "",
        "```json",
        _read_text(config.CONFIG_FILE),
        "```",
        "",
        "## state.json",
        "",
        "```json",
        _read_text(config.STATE_FILE),
        "```",
        "",
        "## Log (last 200 lines)",
        "",
        "```",
    ]
    today = datetime.date.today().isoformat()
    log_lines = _read_text(os.path.join(log.LOG_DIR, f"multideck-{today}.log")).splitlines()
    lines += log_lines[-200:]
    lines += ["```", ""]

    report = "\n".join(lines)
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    path = os.path.join(config.DATA_DIR, f"multideck-diagnose-{stamp}.md")
    try:
        os.makedirs(config.DATA_DIR, exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(report)
        out(t("diagnose.written", path=path))
    except OSError as ex:
        log.error("Could not write the diagnostics report.", ex)
        out(t("install.failed", error=ex))
        return ""
    return path
