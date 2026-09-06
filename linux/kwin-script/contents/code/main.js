// Multi-Deck KWin companion script — geometry correction for legacy X11
// (XWayland) windows moving between outputs of different pixel density.
//
// Scope: what the script may resize depends on the daemon's correction
// mode (GetCorrectionConfig):
// - "all" (scaling.mode off, the Windows approach): every real app window
//   is resized by the transition factor — measure, don't assume — except
//   the excludedProcesses veto. Output scales are never touched, so the
//   desktop itself cannot break.
// - "x11" (compositor scaling in effect): native Wayland windows are
//   already correct — resizing them would double-correct. Only the opt-in
//   X11 list is touched (windowScaling.x11CorrectionProcesses).
// - "off": the script resizes nothing and only reports transitions.
//
// Correction mechanics are ported from WindowScaler.cs: measure, don't
// assume. desired factor comes from the daemon, observed factor from the
// geometry before/after the move, and the window is resized by
// desired/observed at interactiveMoveResizeFinished — never mid-drag
// (Windows proved the modal move loop overwrites mid-drag resizes; the drag
// preview outline is how the user sees the destination size instead).
//
// Every real app window transition is ALSO reported to the daemon
// (WindowTransitioned): the zoom profiles are the wider net, exactly like
// Windows raising Transitioned for any IsRealAppWindow window.

"use strict";

var DBUS_SERVICE = "org.multideck.Agent";
var DBUS_PATH = "/org/multideck/Agent";
var DBUS_IFACE = "org.multideck.Agent1";

var cfg = {
    enabled: readConfig("enabled", true),
    showDragPreview: readConfig("showDragPreview", true),
    settleDelayMs: readConfig("settleDelayMs", 150),
    minWindowSize: readConfig("minWindowSize", 120)
};

// Port of Engine.NeedsCorrection: below 1% the difference is invisible.
var EPSILON = 0.01;
// Re-entrancy guard after we set frameGeometry ourselves.
var SUPPRESS_MS = 300;

var x11List = [];            // mode "x11": lowercase app ids we may touch
var excludedList = [];       // hard veto, lowercase app ids — always wins
var correctionMode = "off";  // "all" | "x11" | "off", from the daemon
var daemonAnnounced = false; // "daemon reachable" printed at most once
var waitingPrinted = false;
var tracked = {};            // window key -> {win, geom, output, suppressUntil, correct}
var outlineShown = false;

var hasSetTimeout = (typeof setTimeout === "function");

// ---------------------------------------------------------------- helpers

function key(win) {
    return win.internalId ? win.internalId.toString() : String(win.windowId);
}

function clone(rect) {
    return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
}

function connectIf(obj, signalName, handler) {
    try {
        if (obj && typeof obj[signalName] === "function") {
            obj[signalName].connect(handler);
            return true;
        }
    } catch (e) {
        print("multideck: could not connect " + signalName + ": " + e);
    }
    return false;
}

function daemonCall(method, args, callback) {
    try {
        var full = [DBUS_SERVICE, DBUS_PATH, DBUS_IFACE, method].concat(args);
        full.push(function (reply) {
            if (!daemonAnnounced) {
                daemonAnnounced = true;
                print("multideck: daemon reachable.");
            }
            callback(reply);
        });
        callDBus.apply(null, full);
    } catch (e) {
        noteDaemonAbsent(e);
    }
}

function noteDaemonAbsent(err) {
    if (!waitingPrinted) {
        waitingPrinted = true;
        print("multideck: agent " + DBUS_SERVICE + " not reachable (" + err +
              "); X11 window correction idles until it appears.");
    }
}

var configFetched = false;   // retry path when the daemon was absent

function refreshList(done) {
    daemonCall("GetCorrectionConfig", [], function (reply) {
        if (reply === undefined || reply === null) {
            noteDaemonAbsent("empty reply");
            return;
        }
        var info;
        try {
            info = JSON.parse(String(reply));
        } catch (e) {
            print("multideck: bad correction config: " + e);
            return;
        }
        configFetched = true;
        if (info.options) {
            cfg.showDragPreview = info.options.showDragPreview !== false;
            cfg.minWindowSize = Math.max(1, Number(info.options.minWindowSize) || 120);
            cfg.settleDelayMs = Math.max(0, Number(info.options.settleDelayMs) || 0);
        }
        correctionMode = String(info.mode || "off");
        x11List = (info.x11List || []).map(function (s) { return String(s).toLowerCase(); });
        excludedList = (info.excluded || []).map(function (s) { return String(s).toLowerCase(); });
        // Existing windows may join or leave the corrected set.
        for (var k in tracked)
            tracked[k].correct = isWatched(tracked[k].win);
        print("multideck: correction mode = " + correctionMode +
              ", x11 list = [" + x11List.join(", ") + "]" +
              ", excluded = [" + excludedList.join(", ") + "]");
        if (done) done();
    });
}

// Panic hotkey, port of Program.cs's ctrl+alt+shift+d. Registered as a
// script shortcut so it is rebindable in System Settings like any other.
function toggleCorrections() {
    daemonCall("GetEnabled", [], function (enabled) {
        daemonCall("SetEnabled", [enabled !== true], function () {});
    });
}

// ------------------------------------------------------------------ vetoes

function isSpecial(win) {
    try {
        if (win.normalWindow !== undefined)
            return !win.normalWindow;
        return !!(win.specialWindow || win.dock || win.desktop ||
                  win.popupWindow || win.notification ||
                  win.dockWindow || win.desktopWindow);
    } catch (e) {
        return true; // unreadable type flags: safest is to leave it alone
    }
}

function isMaximized(win) {
    try {
        // KWin 6 exposes a bitmask: 1 = vertical, 2 = horizontal, 3 = both.
        // Preserve partially maximized geometry as well as full maximization.
        if (win.maximizeMode !== undefined)
            return Number(win.maximizeMode) !== 0;
        if (win.maximized !== undefined)
            return !!win.maximized;
        if (win.maximizedHorizontally !== undefined ||
            win.maximizedVertically !== undefined)
            return !!(win.maximizedHorizontally && win.maximizedVertically);
    } catch (e) {
        // property unknown on this KWin version: treat as not maximized
    }
    return false;
}

function vetoed(win) {
    if (!cfg.enabled)
        return true;
    if (isSpecial(win))
        return true;
    if (win.fullScreen || isMaximized(win))
        return true;
    var g = win.frameGeometry;
    if (g.width < cfg.minWindowSize || g.height < cfg.minWindowSize)
        return true;
    return false;
}

function isWatched(win) {
    var rc = String(win.resourceClass || "").toLowerCase();
    var df = String(win.desktopFileName || "").toLowerCase();
    var i;
    // The veto always wins, in every mode.
    for (i = 0; i < excludedList.length; i++) {
        if (rc === excludedList[i] || df === excludedList[i])
            return false;
    }
    if (correctionMode === "all")
        return true;
    if (correctionMode === "x11") {
        for (i = 0; i < x11List.length; i++) {
            if (rc === x11List[i] || df === x11List[i])
                return true;
        }
    }
    return false;
}

// ---------------------------------------------------------------- geometry

function clientAreaOption() {
    // KWin 6 exposes the enum; numeric 2 (MaximizeArea) is the fallback.
    if (typeof ClientAreaOption !== "undefined" &&
        ClientAreaOption.MaximizeArea !== undefined)
        return ClientAreaOption.MaximizeArea;
    return 2;
}

function workArea(output) {
    try {
        return workspace.clientArea(clientAreaOption(), output,
                                    workspace.currentDesktop);
    } catch (e) {
        return output.geometry; // degenerate but safe: the whole output
    }
}

// Uniform scale preserving aspect, capped to the work area, re-centered on
// the old center, clamped inside the area.
function fittedRect(geom, factor, area) {
    var w = geom.width * factor;
    var h = geom.height * factor;
    if (w > area.width) { h *= area.width / w; w = area.width; }
    if (h > area.height) { w *= area.height / h; h = area.height; }
    var x = geom.x + (geom.width - w) / 2;
    var y = geom.y + (geom.height - h) / 2;
    x = Math.max(area.x, Math.min(x, area.x + area.width - w));
    y = Math.max(area.y, Math.min(y, area.y + area.height - h));
    return { x: x, y: y, width: w, height: h };
}

// -------------------------------------------------------------- correction

function desiredFactor(from, to, callback) {
    // Query each transition: this script does not subscribe to daemon
    // changes, so cached factors would survive pause/config changes.
    daemonCall("GetTransitionFactor", [from, to], function (factor) {
        factor = Number(factor);
        if (!isFinite(factor) || factor <= 0)
            factor = 1.0;
        callback(factor);
    });
}

function applyCorrection(win, from, to, desired) {
    var st = tracked[key(win)];
    if (!st || st.output !== from || String(win.output ? win.output.name : "") !== to)
        return; // Reply belongs to an earlier move or a closed window.
    if (!st.correct || vetoed(win)) {
        onTransitionStateOnly(win, from);
        return;
    }
    var after = clone(win.frameGeometry);
    var before = st.geom;
    var observed = (before.width > 0) ? after.width / before.width : 1.0;
    var correction = observed > 0 ? desired / observed : 1.0;
    if (Math.abs(correction - 1.0) <= EPSILON) {
        st.geom = after;
        st.output = to;
        return;
    }
    var rect = fittedRect(after, correction, workArea(win.output));
    st.suppressUntil = Date.now() + SUPPRESS_MS;
    win.frameGeometry = rect;
    // Store the INTENDED geometry, not a read-back: the compositor applies
    // the resize asynchronously, so reading it back now returns the old
    // rect and poisons the next transition's observed ratio — the exact
    // SWP_ASYNCWINDOWPOS trap documented in AGENTS.md. Always test moves as
    // a round trip: a one-way move cannot expose this class of bug.
    st.geom = clone(rect);
    st.output = to;
    print("multideck: corrected " + String(win.resourceClass || "") + " " + from +
          " -> " + to + ": desired=" + desired.toFixed(3) +
          " observed=" + observed.toFixed(3) +
          " applied=" + correction.toFixed(3) +
          " " + Math.round(before.width) + "x" + Math.round(before.height) +
          " -> " + Math.round(rect.width) + "x" + Math.round(rect.height));
}

function onTransition(win, from) {
    var st = tracked[key(win)];
    if (!st)
        return;
    var to = win.output ? String(win.output.name) : "";
    if (!to || !from || from === to) {
        st.output = to || st.output;
        st.geom = clone(win.frameGeometry);
        return;
    }
    desiredFactor(from, to, function (factor) {
        applyCorrection(win, from, to, factor);
    });
}

// Report every real app window transition: the zoom profiles are the wider
// net (this mirrors Windows raising Transitioned for any IsRealAppWindow).
function fireTransition(win, from, to) {
    var cls = String(win.resourceClass || "");
    if (!cls || !from || !to || from === to)
        return;
    daemonCall("WindowTransitioned", [cls, from, to], function () {});
}

// Correction happens at MOVESIZEEND-equivalent, never during the drag.
function onMoveResizeFinished(win) {
    hidePreview();
    var st = tracked[key(win)];
    if (!st)
        return;
    var from = st.output;
    // Fetch current eligibility before correcting: pause and config edits
    // must take effect even when the display pair has already been visited.
    refreshList(function () {
        if (!tracked[key(win)] || tracked[key(win)].output !== from) return;
        fireTransition(win, from, String(win.output ? win.output.name : ""));
        if (tracked[key(win)].correct) onTransition(win, from);
        else onTransitionStateOnly(win, from);
    });
}

function onTransitionStateOnly(win, from) {
    var st = tracked[key(win)];
    if (!st)
        return;
    st.output = String(win.output ? win.output.name : "") || st.output;
    st.geom = clone(win.frameGeometry);
}

// Programmatic moves (no drag) fire outputChanged; give the compositor a
// settle delay when a timer exists, correct immediately otherwise.
function onOutputChanged(win) {
    if (win.move || win.resize) return; // Keep the drag's original rectangle until release.
    var st = tracked[key(win)];
    if (!st)
        return;
    var from = st.output;
    var act = function () { refreshList(function () {
        if (!tracked[key(win)] || win.move || win.resize || tracked[key(win)].output !== from)
            return;
        fireTransition(win, from, String(win.output ? win.output.name : ""));
        if (tracked[key(win)].correct)
            onTransition(win, from);
        else
            onTransitionStateOnly(win, from);
    }); };
    if (hasSetTimeout)
        setTimeout(act, cfg.settleDelayMs);
    else
        act();
}

// ------------------------------------------------------------ drag preview

function landingOutput(win) {
    var g = win.frameGeometry;
    try {
        if (typeof workspace.outputAt === "function") {
            var out = workspace.outputAt({
                x: g.x + g.width / 2,
                y: g.y + g.height / 2
            });
            if (out)
                return out;
        }
    } catch (e) {
        // fall through to the current output
    }
    return win.output;
}

function updatePreview(win) {
    if (!cfg.showDragPreview || typeof workspace.showOutline !== "function")
        return;
    var st = tracked[key(win)];
    if (!st || !st.correct)
        return;
    if (Date.now() < st.suppressUntil)
        return; // the geometry change is ours, not the user's
    if (!win.move) {
        hidePreview();
        return;
    }
    if (isSpecial(win) || win.fullScreen || isMaximized(win))
        return;
    var target = landingOutput(win);
    var from = st.output;
    var to = String(target ? target.name : "");
    if (!from || !to || from === to) {
        hidePreview();
        return;
    }
    desiredFactor(from, to, function (factor) {
        var current = tracked[key(win)];
        if (!current || !win.move)
            return;
        var rect = fittedRect(clone(win.frameGeometry), factor,
                              workArea(target));
        workspace.showOutline(rect);
        outlineShown = true;
    });
}

function hidePreview() {
    if (outlineShown) {
        outlineShown = false;
        try {
            workspace.hideOutline();
        } catch (e) {
            // already hidden or never shown; nothing to clean up
        }
    }
}

// ------------------------------------------------------------- bookkeeping

function track(win) {
    if (isSpecial(win))
        return;
    var k = key(win);
    if (tracked[k])
        return;
    tracked[k] = {
        win: win,
        geom: clone(win.frameGeometry),
        output: String(win.output ? win.output.name : ""),
        suppressUntil: 0,
        correct: isWatched(win)
    };
    connectIf(win, "outputChanged", function () { onOutputChanged(win); });
    connectIf(win, "interactiveMoveResizeStarted", function () {
        var st = tracked[k];
        if (st) {
            st.geom = clone(win.frameGeometry);
            st.output = String(win.output ? win.output.name : "");
        }
    });
    connectIf(win, "interactiveMoveResizeFinished", function () {
        onMoveResizeFinished(win);
    });
    connectIf(win, "frameGeometryChanged", function () {
        var st = tracked[k];
        if (!st)
            return;
        if (Date.now() < st.suppressUntil)
            return;
        if (win.move || win.resize) {
            updatePreview(win);
        } else {
            // Settled user resize outside a drag: track it so the next
            // transition's observed ratio starts from the truth.
            st.geom = clone(win.frameGeometry);
        }
    });
    connectIf(win, "closed", function () {
        delete tracked[k];
        hidePreview();
    });
}

function onWindowAdded(win) {
    if (!configFetched)
        refreshList(); // also the retry path when the daemon was absent
    track(win);
}

function onWindowRemoved(win) {
    delete tracked[key(win)];
    hidePreview();
}

// ------------------------------------------------------------------- init

function init() {
    print("multideck: script loaded (setTimeout: " +
          (hasSetTimeout ? "yes" : "no") + ", enabled: " + cfg.enabled + ")");
    refreshList();

    try {
        registerShortcut("Multi-Deck: toggle corrections",
                         "Multi-Deck: toggle corrections",
                         "Ctrl+Alt+Shift+D", toggleCorrections);
    } catch (e) {
        print("multideck: could not register the panic shortcut: " + e);
    }

    connectIf(workspace, "windowAdded", onWindowAdded);
    connectIf(workspace, "windowRemoved", onWindowRemoved);
    // Topology changes are a good moment to retry a missing daemon and to
    // drop cached factors that no longer match the world.
    var onTopology = function () {
        refreshList();
    };
    connectIf(workspace, "outputAdded", onTopology);
    connectIf(workspace, "outputRemoved", onTopology);

    // Windows that already exist when the script (re)loads.
    try {
        var list = (typeof workspace.windowList === "function")
            ? workspace.windowList() : [];
        for (var i = 0; i < list.length; i++)
            track(list[i]);
    } catch (e) {
        print("multideck: could not enumerate existing windows: " + e);
    }
}

init();
