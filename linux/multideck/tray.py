"""System tray via the StatusNotifierItem protocol (KDE/Plasma native).

Two D-Bus objects, both implemented by hand over Gio:

- /StatusNotifierItem exposing org.kde.StatusNotifierItem (icon, title,
  status, pointer to the menu object);
- /org/multideck/TrayMenu exposing com.canonical.dbusmenu — the fiddly one.
  The model is a flat static list rebuilt on every state change, with the
  revision bumped and LayoutUpdated emitted, which is all Plasma needs.

The icon is generated at runtime like TrayIcon.cs: two overlapping
rectangles, written as an SVG to ~/.local/share/icons/multideck.svg and
referenced by name (IconThemePath points the host at the directory, so no
icon-cache refresh is needed).
"""

from __future__ import annotations

import datetime
import os
import subprocess
import sys

from gi.repository import Gio, GLib

from . import __version__, config, log, wizard
from .strings import t

SNI_NAME = "org.kde.StatusNotifierItem-multideck-1"
SNI_PATH = "/StatusNotifierItem"
MENU_PATH = "/org/multideck/TrayMenu"

ICON_DIR = os.path.join(
    os.environ.get("XDG_DATA_HOME") or os.path.join(
        os.path.expanduser("~"), ".local", "share"),
    "icons",
)

# Two overlapping rectangles, the larger (lower-density) one outlined —
# the same glyph the Windows tray draws with GDI.
_ICON_SVG = """<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48">
  <rect x="16" y="18" width="28" height="20" rx="2" fill="none" stroke="#3daee9" stroke-width="3"/>
  <rect x="4" y="8" width="20" height="14" rx="2" fill="#3daee9"/>
</svg>
"""

_SNI_XML = """
<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <method name="Activate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="SecondaryActivate">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="ContextMenu">
      <arg name="x" type="i" direction="in"/>
      <arg name="y" type="i" direction="in"/>
    </method>
    <method name="Scroll">
      <arg name="delta" type="i" direction="in"/>
      <arg name="orientation" type="s" direction="in"/>
    </method>
    <signal name="NewIcon"/>
    <signal name="NewStatus">
      <arg name="status" type="s"/>
    </signal>
  </interface>
</node>
"""

_MENU_XML = """
<node>
  <interface name="com.canonical.dbusmenu">
    <method name="GetLayout">
      <arg name="parentId" type="i" direction="in"/>
      <arg name="recursionDepth" type="i" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="revision" type="u" direction="out"/>
      <arg name="layout" type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg name="ids" type="ai" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="properties" type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg name="id" type="i" direction="in"/>
      <arg name="name" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="Event">
      <arg name="id" type="i" direction="in"/>
      <arg name="eventId" type="s" direction="in"/>
      <arg name="data" type="v" direction="in"/>
      <arg name="timestamp" type="u" direction="in"/>
    </method>
    <method name="AboutToShow">
      <arg name="id" type="i" direction="in"/>
      <arg name="needUpdate" type="b" direction="out"/>
    </method>
    <signal name="ItemsPropertiesUpdated">
      <arg name="updatedProps" type="a(ia{sv})"/>
      <arg name="removedProps" type="a(ias)"/>
    </signal>
    <signal name="LayoutUpdated">
      <arg name="revision" type="u"/>
      <arg name="parent" type="i"/>
    </signal>
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
  </interface>
</node>
"""


def _write_icon() -> None:
    try:
        os.makedirs(ICON_DIR, exist_ok=True)
        with open(os.path.join(ICON_DIR, "multideck.svg"), "w", encoding="utf-8") as fh:
            fh.write(_ICON_SVG)
    except OSError as ex:
        # Without the icon the host shows a placeholder; not fatal.
        log.debug(f"Could not write the tray icon: {ex}")


class Tray:
    def __init__(self, daemon) -> None:
        self.daemon = daemon
        self._connection = None
        self._revision = 1
        self._items: list[dict] = []
        self._by_id: dict[int, dict] = {}
        self._build_items()

    # -------------------------------------------------------------- model

    def _build_items(self) -> None:
        cfg = self.daemon.config
        items = [
            {"key": "enabled", "label": t("tray.enabled"),
             "toggle": True, "checked": self.daemon.active},
            {"key": "zoom", "label": t("tray.zoom"),
             "toggle": True, "checked": cfg.get("zoom", {}).get("enabled", True)},
            {"key": "x11", "label": t("tray.x11"),
             "toggle": True, "checked": cfg.get("windowScaling", {}).get("enabled", True)},
            {"separator": True},
            {"key": "autostart", "label": t("tray.autostart"),
             "toggle": True, "checked": wizard.autostart_installed()},
            {"key": "setup", "label": t("tray.setup")},
            {"separator": True},
            {"key": "open_config", "label": t("tray.open_config")},
            {"key": "open_log", "label": t("tray.open_log")},
            {"key": "about", "label": t("tray.about")},
            {"separator": True},
            {"key": "exit", "label": t("tray.exit")},
        ]
        self._by_id = {}
        for i, item in enumerate(items, start=1):
            item["id"] = i
            self._by_id[i] = item
        self._items = items

    def refresh(self) -> None:
        """Rebuild the model and tell the host. Cheap enough to call on any
        state change."""
        self._build_items()
        self._revision += 1
        if self._connection is None:
            return
        try:
            self._connection.emit_signal(
                None, MENU_PATH, "com.canonical.dbusmenu", "LayoutUpdated",
                GLib.Variant("(ui)", (self._revision, 0)))
            self._connection.emit_signal(
                None, SNI_PATH, "org.kde.StatusNotifierItem", "NewStatus",
                GLib.Variant("(s)", (self._status(),)))
        except GLib.Error as ex:
            log.debug(f"Tray refresh signal failed: {ex}")

    def _status(self) -> str:
        return "Active" if self.daemon.active else "Passive"

    # ------------------------------------------------------------- actions

    def _dispatch(self, key: str) -> None:
        daemon = self.daemon
        try:
            if key == "enabled":
                daemon.active = not daemon.active
                log.info(f"Corrections {'enabled' if daemon.active else 'disabled'} via tray.")
                daemon._emit_changed("enabled")
            elif key == "zoom":
                opts = daemon.config.setdefault("zoom", {})
                opts["enabled"] = not opts.get("enabled", True)
                config.save_config(daemon.config)  # daemon hot-reload picks it up
            elif key == "x11":
                opts = daemon.config.setdefault("windowScaling", {})
                opts["enabled"] = not opts.get("enabled", True)
                config.save_config(daemon.config)
            elif key == "autostart":
                if wizard.autostart_installed():
                    wizard.remove_autostart()
                else:
                    wizard.install_autostart()
            elif key == "setup":
                # Detached: the wizard blocks on human input and must not
                # stall the main loop.
                subprocess.Popen(
                    [sys.executable, "-m", "multideck", "--setup"],
                    cwd=os.path.dirname(os.path.dirname(os.path.abspath(__file__))),
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            elif key == "open_config":
                subprocess.Popen(["xdg-open", config.CONFIG_DIR],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            elif key == "open_log":
                today = datetime.date.today().isoformat()
                path = os.path.join(log.LOG_DIR, f"multideck-{today}.log")
                try:
                    os.makedirs(log.LOG_DIR, exist_ok=True)
                    open(path, "a", encoding="utf-8").close()  # xdg-open needs it to exist
                except OSError:
                    pass  # xdg-open will just fail visibly; nothing else to do
                subprocess.Popen(["xdg-open", path],
                                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            elif key == "about":
                subprocess.Popen(
                    ["kdialog", "--title", "Multi-Deck", "--msgbox",
                     t("tray.about_text", version=__version__,
                       config=config.CONFIG_FILE, state=config.STATE_FILE,
                       logs=log.LOG_DIR)],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            elif key == "exit":
                GLib.idle_add(daemon._quit)
                return  # no refresh: we are going away
        except Exception as ex:  # a menu click must never kill the daemon
            log.error(f"Tray action '{key}' failed.", ex)
        self.refresh()

    # ---------------------------------------------------------- SNI object

    def start(self) -> None:
        _write_icon()
        Gio.bus_own_name(
            Gio.BusType.SESSION, SNI_NAME, Gio.BusNameOwnerFlags.NONE,
            self._on_bus_acquired, None, self._on_sni_name_lost)

    def _on_sni_name_lost(self, _connection, _name) -> None:
        # Two agents should be impossible (flock), so this is informational.
        log.warn(f"Tray name {SNI_NAME} lost; the tray icon disappears.")

    def _on_bus_acquired(self, connection, _name) -> None:
        self._connection = connection
        sni_node = Gio.DBusNodeInfo.new_for_xml(_SNI_XML)
        menu_node = Gio.DBusNodeInfo.new_for_xml(_MENU_XML)
        connection.register_object(
            SNI_PATH, sni_node.interfaces[0],
            self._on_sni_method, self._on_sni_get_property, None)
        connection.register_object(
            MENU_PATH, menu_node.interfaces[0],
            self._on_menu_method, self._on_menu_get_property, None)
        self._register_with_watcher()

    def _register_with_watcher(self) -> None:
        try:
            self._connection.call(
                "org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher",
                "org.kde.StatusNotifierWatcher", "RegisterStatusNotifierItem",
                GLib.Variant("(s)", (SNI_NAME,)), None,
                Gio.DBusCallFlags.NONE, 5000, None, self._on_registered)
        except GLib.Error as ex:
            log.error("Could not reach the StatusNotifierWatcher.", ex)

    def _on_registered(self, connection, result) -> None:
        try:
            connection.call_finish(result)
            log.info("Tray registered with the StatusNotifierWatcher.")
        except GLib.Error as ex:
            log.error("StatusNotifierWatcher registration failed.", ex)

    def _on_sni_method(self, _conn, _sender, _path, _iface, method,
                       _params, invocation) -> None:
        # Activate / SecondaryActivate / ContextMenu / Scroll: Plasma shows
        # the dbusmenu itself on click; there is nothing extra to do.
        invocation.return_value(None)

    def _on_sni_get_property(self, _conn, _sender, _path, _iface,
                             prop) -> GLib.Variant:
        values = {
            "Category": GLib.Variant("s", "ApplicationStatus"),
            "Id": GLib.Variant("s", "multideck"),
            "Title": GLib.Variant("s", "Multi-Deck"),
            "Status": GLib.Variant("s", self._status()),
            "IconName": GLib.Variant("s", "multideck"),
            "IconThemePath": GLib.Variant("s", ICON_DIR),
            "Menu": GLib.Variant("o", MENU_PATH),
            "ItemIsMenu": GLib.Variant("b", False),
        }
        # NB: no `values.get(prop) or default` — a Variant wrapping False is
        # itself falsy and would be replaced by the default.
        if prop in values:
            return values[prop]
        return GLib.Variant("s", "")

    # ---------------------------------------------------- dbusmenu object

    @staticmethod
    def _item_props(item: dict) -> dict:
        if item.get("separator"):
            return {
                "type": GLib.Variant("s", "separator"),
                "visible": GLib.Variant("b", True),
            }
        props = {
            "label": GLib.Variant("s", item["label"]),
            "enabled": GLib.Variant("b", True),
            "visible": GLib.Variant("b", True),
        }
        if item.get("toggle"):
            props["toggle-type"] = GLib.Variant("s", "checkmark")
            props["toggle-state"] = GLib.Variant("i", 1 if item.get("checked") else 0)
        return props

    def _layout_tree(self) -> tuple:
        # Elements of an `av` array must be explicit Variants: PyGObject
        # cannot infer the type inside a variant-typed leaf.
        children = [
            GLib.Variant("(ia{sv}av)", (item["id"], self._item_props(item), []))
            for item in self._items
        ]
        return (0, {"children-display": GLib.Variant("s", "submenu")}, children)

    def _on_menu_method(self, _conn, _sender, _path, _iface, method,
                        params, invocation) -> None:
        try:
            if method == "GetLayout":
                invocation.return_value(
                    GLib.Variant("(u(ia{sv}av))",
                                 (self._revision, self._layout_tree())))
            elif method == "GetGroupProperties":
                ids, _property_names = params.unpack()
                wanted = ids or list(self._by_id)
                entries = [
                    (i, self._item_props(self._by_id[i]))
                    for i in wanted if i in self._by_id
                ]
                invocation.return_value(GLib.Variant("(a(ia{sv}))", (entries,)))
            elif method == "GetProperty":
                item_id, name = params.unpack()
                item = self._by_id.get(item_id)
                value = self._item_props(item).get(name) if item else None
                if value is None:
                    invocation.return_dbus_error(
                        "com.canonical.dbusmenu.Error",
                        f"no such property {name} on item {item_id}")
                else:
                    invocation.return_value(GLib.Variant("(v)", (value,)))
            elif method == "Event":
                item_id, event_id, _data, _timestamp = params.unpack()
                if event_id == "clicked":
                    item = self._by_id.get(item_id)
                    if item and not item.get("separator"):
                        self._dispatch(item["key"])
                invocation.return_value(None)
            elif method == "AboutToShow":
                # The model is rebuilt eagerly on every state change, so the
                # layout the host holds is always current.
                invocation.return_value(GLib.Variant("(b)", (False,)))
            else:
                invocation.return_dbus_error(
                    "com.canonical.dbusmenu.UnknownMethod",
                    f"Unknown method: {method}")
        except Exception as ex:  # a menu call must never kill the daemon
            log.error(f"dbusmenu method {method} failed.", ex)
            invocation.return_dbus_error("com.canonical.dbusmenu.Error", str(ex))

    def _on_menu_get_property(self, _conn, _sender, _path, _iface,
                              prop) -> GLib.Variant:
        values = {
            "Version": GLib.Variant("u", 4),
            "TextDirection": GLib.Variant("s", "ltr"),
            "Status": GLib.Variant("s", "normal"),
            "IconThemePath": GLib.Variant("as", [ICON_DIR]),
        }
        if prop in values:
            return values[prop]
        return GLib.Variant("s", "")
