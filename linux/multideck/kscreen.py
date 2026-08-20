"""Per-output scale application through kscreen-doctor, the Linux
counterpart of applying Engine.cs ratios.

Reads the current topology from `kscreen-doctor -j` (JSON — the human
output is colourised and not meant for parsing) and applies changes as one
atomic invocation: `kscreen-doctor output.DP-2.scale.1.0 output.DP-3.scale.1.33`.
Only outputs whose |current - target| exceeds 1% are touched.

Restorability rule (AGENTS.md §4, Linux edition): before the first real
apply, the scale every touched output had before Multi-Deck is recorded in
state.json under `originalScales`, so `--restore` can put it back.
"""

from __future__ import annotations

import json
import subprocess
from dataclasses import dataclass

from . import config, log

# Same 1% significance threshold as Engine.NeedsCorrection on Windows.
_EPSILON = 0.01


@dataclass
class KscreenOutput:
    name: str = ""             # connector name, e.g. "DP-2"
    enabled: bool = False
    connected: bool = False
    scale: float = 1.0
    priority: int = 99         # kscreen priority 1 is the primary output
    rotation: int = 1
    mode_width: int = 0        # current mode, panel orientation
    mode_height: int = 0
    pos_x: int = 0             # logical position in the virtual desktop
    pos_y: int = 0


def query_outputs() -> list[KscreenOutput]:
    """Current topology. Returns an empty list rather than raising:
    display enumeration races with hot-plug and must degrade gracefully."""
    try:
        proc = subprocess.run(
            ["kscreen-doctor", "-j"],
            capture_output=True, text=True, timeout=15,
        )
    except (OSError, subprocess.SubprocessError) as ex:
        log.error("kscreen-doctor -j could not run.", ex)
        return []
    if proc.returncode != 0:
        log.error(f"kscreen-doctor -j exited {proc.returncode}: {proc.stderr.strip()}")
        return []
    try:
        data = json.loads(proc.stdout)
    except ValueError as ex:
        log.error("kscreen-doctor -j returned invalid JSON.", ex)
        return []

    outputs: list[KscreenOutput] = []
    for raw in data.get("outputs", []):
        out = KscreenOutput(
            name=raw.get("name", ""),
            enabled=bool(raw.get("enabled")),
            connected=bool(raw.get("connected")),
            scale=float(raw.get("scale") or 1.0),
            priority=int(raw.get("priority") or 99),
            rotation=int(raw.get("rotation") or 1),
        )
        # The current mode carries the panel's own orientation; the output's
        # top-level "size" is already rotated, so it would defeat the
        # orientation matching done in the engine.
        mode_id = str(raw.get("currentModeId", ""))
        for mode in raw.get("modes", []):
            if str(mode.get("id", "")) == mode_id:
                size = mode.get("size") or {}
                out.mode_width = int(size.get("width") or 0)
                out.mode_height = int(size.get("height") or 0)
                break
        pos = raw.get("pos") or {}
        out.pos_x = int(pos.get("x") or 0)
        out.pos_y = int(pos.get("y") or 0)
        if out.name:
            outputs.append(out)
    outputs.sort(key=lambda o: (o.priority, o.name))
    return outputs


def _fmt_scale(scale: float) -> str:
    """kscreen-doctor takes a plain decimal; KWin snaps to 1/24 internally."""
    return f"{scale:.2f}".rstrip("0").rstrip(".")


def build_command(targets: dict[str, float],
                  positions: dict[str, tuple[int, int]] | None = None) -> list[str]:
    args = [f"output.{name}.scale.{_fmt_scale(scale)}" for name, scale in targets.items()]
    for name, (x, y) in (positions or {}).items():
        args.append(f"output.{name}.position.{x},{y}")
    return ["kscreen-doctor"] + args


# KScreen Rotation enum: None=1, Left=2, Inverted=4, Right=8. Left/right
# swap the axes of the logical size.
_ROTATED = {2, 8}


def _logical_size(out: KscreenOutput, scale: float) -> tuple[int, int]:
    w, h = out.mode_width, out.mode_height
    if out.rotation in _ROTATED:
        w, h = h, w
    s = scale or 1.0
    return round(w / s), round(h / s)


def layout_positions(outputs: list[KscreenOutput],
                     new_scales: dict[str, float]) -> dict[str, tuple[int, int]]:
    """Re-lay out the enabled outputs so the new logical sizes can neither
    overlap nor leave dead gaps.

    This is not cosmetic: changing a scale changes the output's logical
    size (1920 px at 0.75 becomes 2560 logical px wide). Leaving the
    neighbours at their old position makes the logical rectangles overlap,
    and KWin then *duplicates* the shared region on both screens — measured
    on the first real apply.

    The layout is rebuilt along the dominant axis of the current
    arrangement (side-by-side row or vertical stack), keeping the current
    order and the overall origin. Exotic mixed layouts are flattened to
    the dominant axis: a plain row beats duplicated pixels.
    Only positions that actually change are returned.
    """
    enabled = [o for o in outputs if o.enabled and o.mode_width and o.mode_height]
    if len(enabled) < 2:
        return {}
    span_x = max(o.pos_x for o in enabled) - min(o.pos_x for o in enabled)
    span_y = max(o.pos_y for o in enabled) - min(o.pos_y for o in enabled)
    positions: dict[str, tuple[int, int]] = {}
    if span_x >= span_y:
        order = sorted(enabled, key=lambda o: (o.pos_x, o.pos_y))
        x, y = min(o.pos_x for o in enabled), min(o.pos_y for o in enabled)
        for o in order:
            if (x, y) != (o.pos_x, o.pos_y):
                positions[o.name] = (x, y)
            x += _logical_size(o, new_scales.get(o.name, o.scale))[0]
    else:
        order = sorted(enabled, key=lambda o: (o.pos_y, o.pos_x))
        x, y = min(o.pos_x for o in enabled), min(o.pos_y for o in enabled)
        for o in order:
            if (x, y) != (o.pos_x, o.pos_y):
                positions[o.name] = (x, y)
            y += _logical_size(o, new_scales.get(o.name, o.scale))[1]
    return positions


def backup_original_scales(targets: dict[str, float],
                           outputs: list[KscreenOutput] | None = None) -> None:
    """Record the pre-Multi-Deck scale of every output we are about to touch.
    Outputs already recorded keep their earliest value — the restore point
    must be the state before we ever intervened, not before the latest run."""
    state = config.load_state()
    saved = state.setdefault("originalScales", {})
    current = {o.name: o.scale for o in (outputs if outputs is not None else query_outputs())}
    changed = False
    for name in targets:
        if name not in saved and name in current:
            saved[name] = current[name]
            changed = True
    if changed:
        config.save_state(state)
        log.info(f"Recorded original scales: {saved}")


def apply_scales(targets: dict[str, float], dry_run: bool = False) -> dict:
    """Apply {connector: scale} atomically, skipping outputs already within
    1% of target and outputs that are not enabled (scaling a disabled output
    would drag enablement questions into a pure scale change).

    Returns {"changed": {name: (old, new)}, "command": [...]}; with
    dry_run=True nothing is executed and no state is written.
    """
    outputs = {o.name: o for o in query_outputs()}
    effective: dict[str, float] = {}
    changed: dict[str, tuple[float, float]] = {}
    for name, target in targets.items():
        out = outputs.get(name)
        if out is None:
            log.warn(f"Scale target for unknown output '{name}' ignored.")
            continue
        if not out.enabled:
            log.debug(f"{name}: disabled output, scale left untouched.")
            continue
        if abs(out.scale - target) <= _EPSILON:
            continue
        effective[name] = target
        changed[name] = (out.scale, target)

    # A scale change alters the output's logical size, so every neighbour
    # must be repositioned in the same atomic call — otherwise the logical
    # rectangles overlap and KWin duplicates the shared region.
    all_outputs = list(outputs.values())
    positions = layout_positions(all_outputs, {**{o.name: o.scale for o in all_outputs},
                                                 **effective}) if effective else {}
    command = build_command(effective, positions) if effective else []
    if dry_run or not effective:
        return {"changed": changed, "command": command}

    backup_original_scales(effective)
    log.info(f"Applying scales: {' '.join(command)}")
    try:
        proc = subprocess.run(command, capture_output=True, text=True, timeout=30)
    except (OSError, subprocess.SubprocessError) as ex:
        log.error("kscreen-doctor could not run.", ex)
        return {"changed": {}, "command": command, "error": str(ex)}
    if proc.returncode != 0:
        log.error(f"kscreen-doctor exited {proc.returncode}: {proc.stderr.strip()}")
        return {"changed": {}, "command": command, "error": proc.stderr.strip()}
    return {"changed": changed, "command": command}


def restore_scales(dry_run: bool = False) -> dict:
    """Reapply the original scales recorded in state.json. Unknown or
    disabled outputs are skipped rather than failing the whole restore.
    The result carries "saved" so the caller can tell "nothing recorded"
    apart from "already at the recorded scales"."""
    state = config.load_state()
    saved = state.get("originalScales") or {}
    if not saved:
        return {"changed": {}, "command": [], "saved": {}}
    result = apply_scales(dict(saved), dry_run=dry_run)
    result["saved"] = dict(saved)
    return result
