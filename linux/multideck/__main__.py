"""CLI entry point: `python3 -m multideck [--status|--restore|--apply|--help]`.

The dispatcher is a plain verb -> handler table so later phases (daemon,
--setup, --install, --diagnose…) can register new verbs without touching
the parsing. Both flag style (`--status`) and bare style (`status`) are
accepted.
"""

from __future__ import annotations

import sys

from . import __version__, config, engine, kscreen, log, strings
from .strings import t


def _bootstrap() -> tuple[dict, dict]:
    """Load config/state, then point logging and strings at the user's
    choices. Order matters: log lines before this use the defaults."""
    cfg = config.load_config()
    state = config.load_state()
    log.configure(cfg.get("logLevel", "Info"), cfg.get("logRetentionDays", 7))
    strings.configure(cfg.get("language", "auto"))
    return cfg, state


def cmd_status(_args: list[str]) -> int:
    cfg, state = _bootstrap()
    eng = engine.Engine(cfg, state)

    print(t("status.header", version=__version__))
    if state.get("setupCompleted"):
        print(t("status.setup_done", date=state.get("setupDate") or "?"))
    else:
        print(t("status.setup_missing"))
    print()

    if not eng.monitors:
        print(t("status.no_outputs"))
        return 1

    if eng.reference is not None:
        print(t("status.reference",
                description=f"{eng.reference.connector} — {eng.reference.describe()}"))
    else:
        print(t("status.no_reference"))
    print()

    headers = [
        t("status.col_connector"), t("status.col_model"),
        t("status.col_resolution"), t("status.col_physical"),
        t("status.col_ppi"), t("status.col_ratio"), t("status.col_target"),
        t("status.col_current"), t("status.col_managed"), t("status.col_state"),
    ]
    rows = []
    unknown = t("status.unknown")
    for m in eng.monitors:
        ratio = eng.relative_scale(m)
        target = round(ratio, 2)
        state_label = t("status.enabled") if m.enabled else t("status.disabled")
        if eng.reference is not None and m.stable_key == eng.reference.stable_key:
            state_label += f" [{t('status.reference_tag')}]"
        rows.append([
            m.connector,
            m.model,
            f"{m.pixel_width}x{m.pixel_height}" if m.pixel_width else unknown,
            f"{m.width_mm:.0f}x{m.height_mm:.0f} mm" if m.width_mm > 0 else unknown,
            f"{m.ppi:.1f}" if m.ppi > 1 else unknown,
            f"{ratio:.3f}",
            f"{target:.2f}",
            f"{m.current_scale:.2f}",
            t("status.yes") if eng.is_managed(m) else t("status.no"),
            state_label,
        ])

    widths = [len(h) for h in headers]
    for row in rows:
        for i, cell in enumerate(row):
            widths[i] = max(widths[i], len(cell))
    fmt = "  ".join(f"{{:<{w}}}" for w in widths)
    print(fmt.format(*headers))
    print(fmt.format(*(tuple("-" * w for w in widths))))
    for row in rows:
        print(fmt.format(*row))
    print()

    pending = eng.target_scales() if cfg.get("scaling", {}).get("applyPerOutputScale", True) else {}
    if pending:
        changes = ", ".join(
            t("status.scale_change", name=name, current=current, target=target)
            for name, target in pending.items()
            for current in [next((m.current_scale for m in eng.monitors
                                  if m.connector == name), 1.0)]
        )
        print(t("status.work_yes", changes=changes))
    else:
        print(t("status.work_no"))
    return 0


def cmd_apply(args: list[str]) -> int:
    """Manual apply path: computes the target scales and applies them for
    real (unless --dry-run). Originals are saved to state.json first, inside
    kscreen.apply_scales."""
    cfg, state = _bootstrap()
    dry_run = "--dry-run" in args
    if not cfg.get("scaling", {}).get("applyPerOutputScale", True):
        print(t("apply.nothing"))
        return 0
    eng = engine.Engine(cfg, state)
    result = kscreen.apply_scales(eng.target_scales(), dry_run=dry_run)
    if result.get("error"):
        print(t("apply.failed", error=result["error"]), file=sys.stderr)
        return 1
    if not result["command"]:
        print(t("apply.nothing"))
        return 0
    if dry_run:
        print(t("apply.dry_run", command=" ".join(result["command"])))
    else:
        changes = ", ".join(
            t("apply.change", name=name, current=old, target=new)
            for name, (old, new) in result["changed"].items()
        )
        print(t("apply.done", changes=changes))
    return 0


def cmd_setup(_args: list[str]) -> int:
    cfg, state = _bootstrap()
    from . import wizard
    eng = engine.Engine(cfg, state)
    ok = wizard.run_wizard(eng, cfg, state)
    print(t("wizard.done" if ok else "wizard.cancelled"))
    return 0 if ok else 1


def cmd_install(_args: list[str]) -> int:
    _bootstrap()
    from . import install
    return 0 if install.install() else 1


def cmd_uninstall(args: list[str], purge: bool = False) -> int:
    _bootstrap()
    from . import install
    dry_run = "--dry-run" in args
    return 0 if install.uninstall(purge=purge, dry_run=dry_run) else 1


def cmd_diagnose(_args: list[str]) -> int:
    _bootstrap()
    from . import install
    return 0 if install.diagnose() else 1


def cmd_daemon(_args: list[str]) -> int:
    # Imported lazily so the read-only verbs never require python-gobject.
    from .daemon import run_daemon
    return run_daemon()


def cmd_restore(args: list[str]) -> int:
    _bootstrap()
    dry_run = "--dry-run" in args
    result = kscreen.restore_scales(dry_run=dry_run)
    if not result.get("saved"):
        print(t("restore.empty"))
        return 0
    if not result["command"]:
        print(t("restore.up_to_date"))
        return 0
    changes = ", ".join(
        t("restore.change", name=name, scale=new)
        for name, (_old, new) in result["changed"].items()
    )
    if dry_run:
        print(t("restore.dry_run", changes=changes or "?"))
    else:
        print(t("restore.done", changes=changes))
    return 0


def cmd_help(_args: list[str]) -> int:
    print(t("cli.help"))
    return 0


_VERBS = {
    "daemon": cmd_daemon,
    "status": cmd_status,
    "setup": cmd_setup,
    "install": cmd_install,
    "uninstall": cmd_uninstall,
    "purge": lambda args: cmd_uninstall(args, purge=True),
    "diagnose": cmd_diagnose,
    "restore": cmd_restore,
    "apply": cmd_apply,
    "help": cmd_help,
}


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    # First non-flag argument (or the first --flag matching a verb) is the
    # verb; a bare invocation runs the resident agent.
    verb: str | None = None
    rest: list[str] = []
    for arg in args:
        if arg == "--dry-run":
            rest.append(arg)
        elif verb is None:
            verb = arg.lstrip("-")
        else:
            rest.append(arg)
    if verb is None:
        verb = "daemon"
    if verb not in _VERBS:
        strings.configure("auto")
        print(t("cli.unknown_verb", verb=verb), file=sys.stderr)
        return cmd_help([])
    return _VERBS[verb](rest)


if __name__ == "__main__":
    sys.exit(main())
