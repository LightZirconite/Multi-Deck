"""Display model: who the reference is, which displays are managed, and by
how much each one must be corrected. Port of Engine.cs, correlated with
kscreen-doctor outputs instead of Win32 monitor handles.

One deliberate deviation from Engine.cs: when no reference is configured,
the fallback is the **lowest-density enabled display**, not the primary.
Density correction is applied as a compositor scale here, and picking the
coarsest panel keeps every target scale >= 1.0 — the sub-100% direction is
the one that produces blurry, downscaled rendering. The wizard (later
phase) lets the user pin a different reference via `referenceMonitor`.
"""

from __future__ import annotations

from dataclasses import dataclass, field

from . import edid, kscreen, log


@dataclass
class Monitor:
    """One physical display: the kscreen output plus its EDID identity."""

    connector: str = ""
    output: kscreen.KscreenOutput | None = None
    identity: edid.EdidInfo | None = None
    width_mm: float = 0.0       # already matched to the desktop orientation
    height_mm: float = 0.0

    @property
    def stable_key(self) -> str:
        if self.identity is not None:
            return self.identity.stable_key
        # No EDID at all: the connector name is all we have, and it follows
        # the port rather than the panel. Better than nothing, never trusted
        # with a config rule the user did not write.
        return f"UNKNOWN#{self.connector}"

    @property
    def model(self) -> str:
        if self.identity is not None and self.identity.model:
            return self.identity.model
        if self.identity is not None and self.identity.hardware_id:
            return self.identity.hardware_id
        return self.connector

    @property
    def enabled(self) -> bool:
        return self.output.enabled if self.output else False

    @property
    def current_scale(self) -> float:
        return self.output.scale if self.output else 1.0

    @property
    def pixel_width(self) -> int:
        return self.output.mode_width if self.output else 0

    @property
    def pixel_height(self) -> int:
        return self.output.mode_height if self.output else 0

    @property
    def ppi(self) -> float:
        """True physical pixel density, from EDID physical dimensions."""
        if self.width_mm > 1 and self.pixel_width > 0:
            return self.pixel_width / (self.width_mm / 25.4)
        return 0.0

    def describe(self) -> str:
        size = f"{self.identity.diagonal_inches:.1f}\"" if (
            self.identity and self.identity.diagonal_inches > 1
        ) else "?"
        ppi = f"{self.ppi:.1f} PPI" if self.ppi > 1 else "PPI unknown"
        return (f"{self.model} — {self.pixel_width}x{self.pixel_height}, "
                f"{size}, {ppi}, {self.current_scale * 100:.0f}%")


class Engine:
    """Owns the display model. Everything else asks this."""

    def __init__(self, cfg: dict, state: dict):
        self.config = cfg
        self.state = state
        self.monitors: list[Monitor] = []
        self.reference: Monitor | None = None
        self.refresh()

    def refresh(self) -> None:
        """Re-reads the physical display topology. Safe to call as often as
        needed; it is the single recovery path after hot-plug, dock, resume
        and unlock."""
        outputs = {o.name: o for o in kscreen.query_outputs()}
        identities = edid.enumerate_edids()

        monitors: list[Monitor] = []
        for connector, output in outputs.items():
            if not output.connected:
                continue
            identity = identities.get(connector)
            if identity is None:
                log.warn(f"{connector}: no readable EDID; density will be treated as unknown.")
                monitors.append(Monitor(connector=connector, output=output))
                continue
            width_mm, height_mm = edid.match_orientation(
                identity.width_mm, identity.height_mm,
                output.mode_width, output.mode_height,
            )
            monitors.append(Monitor(
                connector=connector, output=output, identity=identity,
                width_mm=width_mm, height_mm=height_mm,
            ))

        reference = self._pick_reference(monitors)

        self.monitors = monitors
        self.reference = reference

        log.info(
            f"Displays: {len(monitors)} connected, "
            f"reference = {reference.describe() if reference else 'none'}"
        )
        for m in monitors:
            log.debug(
                f"  {m.stable_key:<32} {m.describe()}  "
                f"ratio={self.relative_scale(m):.4f}  managed={self.is_managed(m)}"
            )

    def _pick_reference(self, monitors: list[Monitor]) -> Monitor | None:
        configured = self.config.get("referenceMonitor", "")
        if configured:
            for m in monitors:
                if m.stable_key == configured:
                    return m
            log.warn(f"Configured referenceMonitor '{configured}' is not connected; falling back.")

        # Lowest-density enabled display: every other target scale then
        # lands at >= 1.0, and a disconnected primary cannot stall the tool.
        enabled_known = [m for m in monitors if m.enabled and m.ppi > 1]
        if enabled_known:
            return min(enabled_known, key=lambda m: m.ppi)
        enabled = [m for m in monitors if m.enabled]
        return enabled[0] if enabled else (monitors[0] if monitors else None)

    def relative_scale(self, monitor: Monitor) -> float:
        """Correction factor for this display so apparent physical size
        matches the reference display."""
        reference = self.reference
        if reference is None or monitor is reference \
                or monitor.stable_key == reference.stable_key:
            return 1.0

        rule = (self.config.get("monitors") or {}).get(monitor.stable_key)
        if rule and rule.get("scaleOverride") is not None:
            return _clamp(float(rule["scaleOverride"]))

        if monitor.ppi <= 1 or reference.ppi <= 1:
            # Without EDID dimensions there is no honest ratio to compute.
            # Doing nothing beats guessing.
            return 1.0

        return _clamp(monitor.ppi / reference.ppi)

    def is_managed(self, monitor: Monitor) -> bool:
        rule = (self.config.get("monitors") or {}).get(monitor.stable_key)
        if rule and not rule.get("manage", True):
            return False
        return True

    def replace_config(self, cfg: dict) -> None:
        """Hot-reload path: swap the config and re-read the topology."""
        self.config = cfg
        self.refresh()

    def find(self, connector: str) -> Monitor | None:
        for m in self.monitors:
            if m.connector == connector:
                return m
        return None

    def transition_factor(self, a: Monitor, b: Monitor) -> float:
        """Size multiplier for a window moving from a to b (port of
        Engine.TransitionFactor)."""
        f = self.relative_scale(b) / self.relative_scale(a)
        return f if f == f and f > 0 and f != float("inf") else 1.0

    def needs_correction(self, a: Monitor, b: Monitor) -> bool:
        """True when the pair differs enough to be worth acting on. One
        percent is well below what the eye resolves and well above float
        noise."""
        if a is b:
            return False
        if not self.is_managed(a) or not self.is_managed(b):
            return False
        factor = self.relative_scale(b) / self.relative_scale(a)
        return abs(factor - 1.0) > 0.01

    def target_scales(self) -> dict[str, float]:
        """{connector: compositor scale} for every managed, enabled output
        whose current scale differs from the target by more than 1%.

        Targets are clamped to >= 1.0: sub-100% output scales break
        XWayland clients (observed live on this machine: Electron/X11 apps
        maximize onto only part of the output, overlay windows anchor to
        stale absolute coordinates). Equalization must go *upward* — the
        lowest-density display stays at 1.0 and the denser ones scale up.
        A requested sub-1.0 target is refused and logged, not applied."""
        targets: dict[str, float] = {}
        for m in self.monitors:
            if not m.enabled or not self.is_managed(m):
                continue
            target = round(self.relative_scale(m), 2)
            if target < 1.0:
                log.warn(
                    f"{m.connector}: computed scale {target:.2f} is below "
                    f"1.0; refusing (breaks XWayland apps). Pick the "
                    f"lowest-density display as referenceMonitor instead."
                )
                continue
            if abs(m.current_scale - target) > 0.01:
                targets[m.connector] = target
        return targets

    def has_work_to_do(self) -> bool:
        """True when at least two managed displays differ in density: the
        tool's reason to exist on this machine right now."""
        managed = [m for m in self.monitors if self.is_managed(m)]
        for i in range(len(managed)):
            for j in range(i + 1, len(managed)):
                if self.needs_correction(managed[i], managed[j]):
                    return True
        return False


def _clamp(value: float) -> float:
    """Guards against absurd values from a malformed EDID or a typo in the
    config."""
    if value != value or value in (float("inf"), float("-inf")):  # NaN, inf
        return 1.0
    return max(0.25, min(4.0, value))
