"""Resident agent: watches the display topology and the config, owns the
D-Bus service the KWin script talks to, and applies per-output scales when
scaling.mode says so.

Deliberately simple: a GLib main loop with a 2 s poll of
/sys/class/drm/card*-*/ (connector status + sha1 of the EDID blob). No
elevation, no network. Every failure path logs and keeps the loop alive —
a resident agent that dies on a transient error is worse than one that
limps.
"""

from __future__ import annotations

import fcntl
import glob
import hashlib
import json
import os
import signal
import sys

from . import __version__, config, engine, kscreen, log, strings, zoom
from .strings import t

DBUS_NAME = "org.multideck.Agent"
DBUS_PATH = "/org/multideck/Agent"
DBUS_IFACE = "org.multideck.Agent1"

DBUS_XML = f"""
<node>
  <interface name="{DBUS_IFACE}">
    <method name="GetTransitionFactor">
      <arg name="from_output" type="s" direction="in"/>
      <arg name="to_output" type="s" direction="in"/>
      <arg name="factor" type="d" direction="out"/>
    </method>
    <method name="GetOutputInfo">
      <arg name="json" type="s" direction="out"/>
    </method>
    <method name="GetX11CorrectionList">
      <arg name="processes" type="as" direction="out"/>
    </method>
    <method name="GetCorrectionConfig">
      <arg name="json" type="s" direction="out"/>
    </method>
    <method name="GetEnabled">
      <arg name="enabled" type="b" direction="out"/>
    </method>
    <method name="WindowTransitioned">
      <arg name="window_class" type="s" direction="in"/>
      <arg name="from_output" type="s" direction="in"/>
      <arg name="to_output" type="s" direction="in"/>
    </method>
    <method name="SetEnabled">
      <arg name="enabled" type="b" direction="in"/>
    </method>
    <signal name="Changed">
      <arg name="what" type="s"/>
    </signal>
  </interface>
</node>
"""

LOCK_FILE = os.path.join(config.DATA_DIR, "agent.lock")

_POLL_MS = 2000              # sysfs topology poll
_REFRESH_DEBOUNCE_MS = 1500  # topology settle, latest deadline wins
_CONFIG_SETTLE_MS = 700      # config.json settle after mtime change

_GCONNECTOR_GLOB = "/sys/class/drm/card*-*/"


def _read(path: str, binary: bool = False) -> bytes | str:
    try:
        with open(path, "rb" if binary else "r", encoding=None if binary else "ascii") as fh:
            return fh.read()
    except OSError:
        return b"" if binary else ""


def _snapshot_connectors() -> dict[str, tuple[str, str]]:
    """{connector: (status, sha1-of-edid)}. The EDID hash catches a dock
    swap that keeps the same connector names; the status catches plain
    unplug."""
    snap: dict[str, tuple[str, str]] = {}
    for directory in sorted(glob.glob(_GCONNECTOR_GLOB)):
        name = os.path.basename(directory.rstrip("/"))
        if "-" in name:
            name = name.split("-", 1)[1]
        if name.startswith("Writeback"):
            continue
        status = _read(os.path.join(directory, "status")).strip()
        blob = _read(os.path.join(directory, "edid"), binary=True)
        digest = hashlib.sha1(blob).hexdigest() if blob else ""
        snap[name] = (status, digest)
    return snap


class Daemon:
    def __init__(self) -> None:
        self.config = config.load_config()
        self.state = config.load_state()
        log.configure(self.config.get("logLevel", "Info"),
                      self.config.get("logRetentionDays", 7))
        strings.configure(self.config.get("language", "auto"))

        # Master switch, flipped over D-Bus (mirrors Engine.Active).
        self.active = True
        self.eng = engine.Engine(self.config, self.state)
        self.zoom = zoom.ZoomController(self)
        self._tray = None

        self._loop = None
        self._connection = None
        self._refresh_source = 0
        self._config_source = 0
        self._snapshot = _snapshot_connectors()
        self._config_mtime = self._mtime(config.CONFIG_FILE)

    # ------------------------------------------------------------ plumbing

    @staticmethod
    def _mtime(path: str) -> float:
        try:
            return os.stat(path).st_mtime
        except OSError:
            return 0.0

    @staticmethod
    def _acquire_lock() -> int | None:
        """flock on agent.lock; returns the fd to hold, or None when another
        instance owns it. Raises OSError when the lock file itself is
        unusable."""
        os.makedirs(config.DATA_DIR, exist_ok=True)
        fd = os.open(LOCK_FILE, os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            os.close(fd)
            return None
        try:
            os.ftruncate(fd, 0)
            os.write(fd, f"{os.getpid()}\n".encode("ascii"))
        except OSError:
            pass  # the pid is informational; the lock itself is what matters
        return fd

    def _quit(self) -> bool:
        log.info("Daemon stopping.")
        if self._loop is not None:
            self._loop.quit()
        return False

    # ------------------------------------------------------------- D-Bus

    def _on_bus_acquired(self, connection, _name) -> None:
        self._connection = connection
        try:
            node = Gio.DBusNodeInfo.new_for_xml(DBUS_XML)
            connection.register_object(
                DBUS_PATH, node.interfaces[0], self._on_method_call, None, None)
            log.info(f"D-Bus service {DBUS_NAME} registered.")
        except GLib.Error as ex:
            # Without the bus object the KWin script idles; the agent still
            # does its scaling job, so keep running.
            log.error("Could not register the D-Bus object.", ex)

    def _on_name_lost(self, _connection, _name) -> None:
        # The flock should make this unreachable; if the name is lost anyway
        # there is another agent out there and two agents must never run.
        log.error(f"Lost D-Bus name {DBUS_NAME}; another instance must own it. Stopping.")
        self._quit()

    def _emit_changed(self, what: str) -> None:
        if self._connection is None:
            return
        try:
            self._connection.emit_signal(
                None, DBUS_PATH, DBUS_IFACE, "Changed",
                GLib.Variant("(s)", (what,)))
        except GLib.Error as ex:
            log.debug(f"Could not emit Changed({what}): {ex}")

    def _on_method_call(self, _connection, _sender, _path, _iface,
                        method, params, invocation) -> None:
        try:
            if method == "GetTransitionFactor":
                from_output, to_output = params.unpack()
                factor = self._transition_factor(from_output, to_output)
                invocation.return_value(GLib.Variant("(d)", (factor,)))
            elif method == "GetOutputInfo":
                invocation.return_value(GLib.Variant("(s)", (self._output_info(),)))
            elif method == "GetX11CorrectionList":
                invocation.return_value(GLib.Variant("(as)", (self._x11_list(),)))
            elif method == "GetCorrectionConfig":
                invocation.return_value(
                    GLib.Variant("(s)", (self._correction_config(),)))
            elif method == "GetEnabled":
                enabled = self.active and self.config.get("enabled", True)
                invocation.return_value(GLib.Variant("(b)", (bool(enabled),)))
            elif method == "WindowTransitioned":
                window_class, from_output, to_output = params.unpack()
                self.zoom.on_transition(window_class, from_output, to_output)
                invocation.return_value(None)
            elif method == "SetEnabled":
                (enabled,) = params.unpack()
                self.active = bool(enabled)
                log.info(f"Corrections {'enabled' if self.active else 'disabled'} via D-Bus.")
                self._emit_changed("enabled")
                if self._tray is not None:
                    self._tray.refresh()
                invocation.return_value(None)
            else:
                invocation.return_dbus_error(
                    f"{DBUS_IFACE}.UnknownMethod", f"Unknown method: {method}")
        except Exception as ex:  # a bad call must never kill the loop
            log.error(f"D-Bus method {method} failed.", ex)
            invocation.return_dbus_error(f"{DBUS_IFACE}.Error", str(ex))

    def _transition_factor(self, from_output: str, to_output: str) -> float:
        if not self.active or not self.config.get("enabled", True):
            return 1.0
        if from_output == to_output:
            return 1.0
        a = self.eng.find(from_output)
        b = self.eng.find(to_output)
        if a is None or b is None:
            return 1.0
        if not self.eng.is_managed(a) or not self.eng.is_managed(b):
            return 1.0
        return self.eng.transition_factor(a, b)

    def _output_info(self) -> str:
        eng = self.eng
        payload = {
            "version": __version__,
            "active": self.active,
            "reference": eng.reference.connector if eng.reference else None,
            "outputs": [
                {
                    "connector": m.connector,
                    "model": m.model,
                    "stableKey": m.stable_key,
                    "resolution": [m.pixel_width, m.pixel_height],
                    "physicalMm": [round(m.width_mm, 1), round(m.height_mm, 1)],
                    "ppi": round(m.ppi, 1),
                    "ratio": round(eng.relative_scale(m), 4),
                    "targetScale": round(eng.relative_scale(m), 2),
                    "currentScale": m.current_scale,
                    "managed": eng.is_managed(m),
                    "enabled": m.enabled,
                }
                for m in eng.monitors
            ],
        }
        return json.dumps(payload)

    def _x11_list(self) -> list[str]:
        """Opt-in X11 correction list, minus the hard veto list. The veto
        always wins: a process in excludedProcesses is never touched even if
        also listed in x11CorrectionProcesses."""
        ws = self.config.get("windowScaling", {})
        excluded = {p.lower() for p in ws.get("excludedProcesses", [])}
        return [p for p in ws.get("x11CorrectionProcesses", [])
                if p.lower() not in excluded]

    def _correction_config(self) -> str:
        """JSON for the KWin script: which windows it may resize.

        Modes:
        - "off": windowScaling disabled — the script resizes nothing.
        - "x11": compositor scaling is in effect (scaling.mode set), so
          native Wayland windows are already correct and only the opt-in
          X11 list may be touched.
        - "all": no compositor scaling — the Windows approach: every real
          app window is resized by the transition factor (measure, don't
          assume), except the excludedProcesses veto. This mode never
          changes output scales, so nothing KWin/XWayland-related can
          break the desktop itself.
        """
        ws = self.config.get("windowScaling", {})
        scaling = self.config.get("scaling", {})
        excluded = sorted({p.lower() for p in ws.get("excludedProcesses", [])})
        if not ws.get("enabled", True):
            mode = "off"
        elif scaling.get("mode", "off") != "off" and scaling.get(
                "applyPerOutputScale", True):
            mode = "x11"
        else:
            mode = "all"
        return json.dumps({
            "mode": mode,
            "excluded": excluded,
            "x11List": self._x11_list(),
        })

    # ------------------------------------------------------- polling loop

    def _tick(self) -> bool:
        try:
            snap = _snapshot_connectors()
            if snap != self._snapshot:
                self._snapshot = snap
                self._schedule_refresh()
            mtime = self._mtime(config.CONFIG_FILE)
            if mtime != self._config_mtime:
                self._config_mtime = mtime
                self._schedule_config_reload()
        except Exception as ex:  # a polling error must never kill the loop
            log.error("Topology poll failed.", ex)
        return True

    def _schedule_refresh(self) -> None:
        if self._refresh_source:
            GLib.source_remove(self._refresh_source)
        self._refresh_source = GLib.timeout_add(_REFRESH_DEBOUNCE_MS, self._do_refresh)

    def _schedule_config_reload(self) -> None:
        if self._config_source:
            GLib.source_remove(self._config_source)
        self._config_source = GLib.timeout_add(_CONFIG_SETTLE_MS, self._do_config_reload)

    def _do_refresh(self) -> bool:
        self._refresh_source = 0
        try:
            self.eng.refresh()
            scaling = self.config.get("scaling", {})
            if (self.active and self.config.get("enabled", True)
                    and scaling.get("mode") == "watch"
                    and scaling.get("applyPerOutputScale", True)):
                targets = self.eng.target_scales()
                if targets:
                    kscreen.apply_scales(targets)
            else:
                targets = self.eng.target_scales()
                log.info(
                    "Topology settled (scaling.mode="
                    f"{scaling.get('mode', 'off')}, no apply). Targets: "
                    + (json.dumps(targets) if targets else "all at target"))
            self._emit_changed("topology")
        except Exception as ex:  # a refresh error must never kill the loop
            log.error("Display refresh failed.", ex)
        return False

    def _do_config_reload(self) -> bool:
        self._config_source = 0
        try:
            self.config = config.load_config()
            log.configure(self.config.get("logLevel", "Info"),
                          self.config.get("logRetentionDays", 7))
            strings.configure(self.config.get("language", "auto"))
            self.eng.replace_config(self.config)
            log.info("config.json reloaded.")
            self._emit_changed("config")
            # A config change can move the targets (reference display,
            # overrides, manage flags) without any topology change, so the
            # watch path must re-evaluate — otherwise the new settings only
            # take effect on the next hotplug or restart.
            self._schedule_refresh()
        except Exception as ex:
            log.error("Config reload failed.", ex)
        return False

    # -------------------------------------------------------------- entry

    def run(self) -> int:
        try:
            lock_fd = self._acquire_lock()
        except OSError as ex:
            log.error("Could not open the lock file.", ex)
            print(t("daemon.lock_error", path=LOCK_FILE, error=ex))
            return 1
        if lock_fd is None:
            print(t("daemon.already_running", path=LOCK_FILE))
            return 0

        # First-run setup: blocks until the wizard finishes, fails, or is
        # cancelled. A failure here must never prevent the agent from
        # running with defaults.
        if not self.state.get("setupCompleted"):
            try:
                from . import wizard
                if wizard.run_wizard(self.eng, self.config, self.state):
                    self.config = config.load_config()
                    self.state = config.load_state()
                    log.configure(self.config.get("logLevel", "Info"),
                                  self.config.get("logRetentionDays", 7))
                    strings.configure(self.config.get("language", "auto"))
                    self.eng.replace_config(self.config)
            except Exception as ex:
                log.error("First-run wizard failed; continuing with defaults.", ex)

        # "watch" must also apply at startup: the desired scales are normally
        # already right, but after setup or a config change the topology may
        # not change for hours — waiting for a hotplug would leave the session
        # uncorrected (this exact gap made the first real run a no-op).
        if self.config.get("scaling", {}).get("mode") in ("once", "watch"):
            self._apply_scales_once()

        self._loop = GLib.MainLoop()
        Gio.bus_own_name(
            Gio.BusType.SESSION, DBUS_NAME, Gio.BusNameOwnerFlags.NONE,
            self._on_bus_acquired, None, self._on_name_lost)
        try:
            from .tray import Tray
            self._tray = Tray(self)
            self._tray.start()
        except Exception as ex:
            # The tray is cosmetic; the agent must run without it.
            log.error("Tray icon failed to start.", ex)
        GLib.timeout_add(_POLL_MS, self._tick)
        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGINT, self._quit)
        GLib.unix_signal_add(GLib.PRIORITY_DEFAULT, signal.SIGTERM, self._quit)

        log.info(f"Multi-Deck agent {__version__} started (pid {os.getpid()}).")
        try:
            self._loop.run()
        finally:
            os.close(lock_fd)  # releases the flock
        return 0

    def _apply_scales_once(self) -> None:
        try:
            scaling = self.config.get("scaling", {})
            if not scaling.get("applyPerOutputScale", True):
                return
            targets = self.eng.target_scales()
            if targets:
                kscreen.apply_scales(targets)
        except Exception as ex:
            log.error("Startup scale apply failed.", ex)


def run_daemon() -> int:
    try:
        import gi  # noqa: F401
        gi.require_version("Gio", "2.0")
        gi.require_version("GLib", "2.0")
    except (ImportError, ValueError) as ex:
        log.error("python-gobject is required for the daemon.", ex)
        print(f"python-gobject/Gio unavailable: {ex}", file=sys.stderr)
        return 1
    global Gio, GLib
    from gi.repository import Gio, GLib  # noqa: E402
    return Daemon().run()
