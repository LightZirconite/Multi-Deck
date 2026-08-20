"""Daily log files, same format as the Windows agent.

Files live in ~/.local/share/Multi-Deck/logs/multideck-YYYY-MM-DD.log and
each line is `HH:mm:ss.fff  LEVEL   message`. Every write is best-effort:
a logging failure must never crash the caller.
"""

from __future__ import annotations

import datetime
import os
import traceback

_DATA_HOME = os.environ.get("XDG_DATA_HOME") or os.path.join(
    os.path.expanduser("~"), ".local", "share"
)
LOG_DIR = os.path.join(_DATA_HOME, "Multi-Deck", "logs")

_LEVELS = {"debug": 10, "info": 20, "warn": 30, "error": 40}

_level = _LEVELS["info"]
_retention_days = 7
_retention_done = False  # purge runs at most once per process


def configure(level: str = "Info", retention_days: int = 7) -> None:
    """Called once the config is loaded; safe defaults apply before that."""
    global _level, _retention_days
    _level = _LEVELS.get(str(level).lower(), _LEVELS["info"])
    try:
        _retention_days = max(1, int(retention_days))
    except (TypeError, ValueError):
        # A malformed retention value is not worth a crash; keep the default.
        _retention_days = 7


def _purge_old_logs() -> None:
    global _retention_done
    if _retention_done:
        return
    _retention_done = True
    try:
        cutoff = datetime.date.today() - datetime.timedelta(days=_retention_days)
        for name in os.listdir(LOG_DIR):
            if not (name.startswith("multideck-") and name.endswith(".log")):
                continue
            try:
                day = datetime.date.fromisoformat(name[len("multideck-") : -len(".log")])
            except ValueError:
                continue  # not one of ours; leave it alone
            if day < cutoff:
                os.unlink(os.path.join(LOG_DIR, name))
    except OSError:
        pass  # retention is housekeeping; failing to purge is harmless


def _write(level: str, message: str) -> None:
    if _LEVELS[level] < _level:
        return
    try:
        os.makedirs(LOG_DIR, exist_ok=True)
        _purge_old_logs()
        now = datetime.datetime.now()
        stamp = now.strftime("%H:%M:%S.") + f"{now.microsecond // 1000:03d}"
        path = os.path.join(LOG_DIR, f"multideck-{now.date().isoformat()}.log")
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(f"{stamp}  {level.upper():<7} {message}\n")
    except OSError:
        pass  # logging must never take the agent down


def debug(message: str) -> None:
    _write("debug", message)


def info(message: str) -> None:
    _write("info", message)


def warn(message: str) -> None:
    _write("warn", message)


def error(message: str, exc: BaseException | None = None) -> None:
    if exc is not None:
        message = f"{message} {exc!r}"
        tb = traceback.format_exc()
        if tb and tb.strip() != "NoneType: None":
            message = f"{message}\n{tb.rstrip()}"
    _write("error", message)
