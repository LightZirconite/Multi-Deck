// Multi-Deck for Plasma 6. Rust decides whether and how much to scale.
// KWin owns placement, snapping, maximization and the lifetime of each window.
"use strict";

var tracked = {};
var outlineOwner = null;
var enabled = readConfig("enabled", true);
var settleDelayMs = readConfig("settleDelayMs", 150);
var hasSetTimeout = typeof setTimeout === "function";
var EPSILON = 0.01;

function key(win) {
    return win.internalId ? win.internalId.toString() : String(win.windowId);
}

function outputName(output) {
    return output ? String(output.name) : "";
}

function clone(rect) {
    return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
}

function connectIf(obj, signal, handler) {
    try {
        if (typeof obj[signal] === "function")
            obj[signal].connect(handler);
    } catch (e) {
        print("multideck: cannot connect " + signal + ": " + e);
    }
}

function daemonCall(method, args, callback) {
    var call = ["org.multideck.Agent", "/org/multideck/Agent",
                "org.multideck.Agent1", method].concat(args);
    call.push(callback);
    try {
        callDBus.apply(null, call);
    } catch (e) {
        print("multideck: " + method + " unavailable: " + e);
    }
}

function requestCorrection(win, from, to, done) {
    daemonCall("GetWindowCorrection", [from, to, String(win.resourceClass || ""),
               String(win.desktopFileName || "")], function (reply) {
        var policy;
        try {
            policy = JSON.parse(String(reply));
        } catch (e) {
            print("multideck: invalid correction reply: " + e);
        }
        done(policy);
    });
}

function toggleCorrections() {
    daemonCall("GetEnabled", [], function (active) {
        if (typeof active === "boolean")
            daemonCall("SetEnabled", [!active], function () {});
    });
}

function isSpecial(win) {
    if (win.normalWindow !== undefined)
        return !win.normalWindow;
    return !!(win.specialWindow || win.dock || win.desktop || win.popupWindow ||
              win.notification || win.dockWindow || win.desktopWindow);
}

function workArea(output) {
    // MaximizeArea excludes panels. Some script engines expose only the enum value.
    var option = typeof ClientAreaOption !== "undefined" &&
                 ClientAreaOption.MaximizeArea !== undefined ? ClientAreaOption.MaximizeArea : 2;
    try {
        return workspace.clientArea(option, output, workspace.currentDesktop) || output.geometry;
    } catch (e) {
        return output.geometry; // Older KWin builds may lack this overload.
    }
}

function managedFrame(st) {
    var win = st.win;
    // The requested maximize state can precede both the frame and maximizeMode
    // on Wayland. Either axis belongs to KWin, as do quick and custom tiles.
    if (st.maximizing || win.fullScreen || Number(win.maximizeMode || 0) !== 0 ||
        win.maximized || win.maximizedVertically || win.maximizedHorizontally ||
        win.tile || win.quickTileMode)
        return true;
    var g = win.frameGeometry;
    if (!g || !win.output)
        return true;
    var area = workArea(win.output);
    if (!area || area.width <= 0 || area.height <= 0)
        return true;
    // Some clients fill the work area before reporting any state flags.
    // Compare edges in the destination's coordinate system. A wide window
    // above a vertically offset monitor is not necessarily snapped to it.
    var left = Math.abs(g.x - area.x);
    var top = Math.abs(g.y - area.y);
    var right = Math.abs(g.x + g.width - area.x - area.width);
    var bottom = Math.abs(g.y + g.height - area.y - area.height);
    return (left <= 30 && top <= 30 && right <= 30 && bottom <= 30) ||
           (top <= 10 && left <= 50 && right <= 50);
}

function atSnapEdge(output) {
    // A top-edge drop can still have a small floating frame at release.
    // Leave the gesture to KDE, including its setting to disable edge actions.
    var p = workspace.cursorPos;
    var g = output.geometry;
    if (!p || !g || p.x < g.x || p.x >= g.x + g.width ||
        p.y < g.y || p.y >= g.y + g.height)
        return false;
    return p.y < g.y + 1 || p.x < g.x + 1 || p.x >= g.x + g.width - 1;
}

// Measure both axes against the floating source frame. A client may have
// already handled part or all of the change in density before our reply.
function correctedRect(before, after, policy, output, preview) {
    if (!policy || !(policy.factor > 0) || !isFinite(policy.factor) ||
        Math.abs(policy.factor - 1) <= EPSILON)
        return null;
    var min = Math.max(1, Number(policy.minWindowSize) || 120);
    if (before.width < min || before.height < min || after.width < min || after.height < min)
        return null;
    var fx = policy.factor / (after.width / before.width);
    var fy = policy.factor / (after.height / before.height);
    if (!preview && Math.abs(fx - 1) <= EPSILON && Math.abs(fy - 1) <= EPSILON)
        return null;
    var area = workArea(output);
    if (!area || !(area.width > 0 && area.height > 0))
        return null;
    var w = after.width * fx;
    var h = after.height * fy;
    var fit = Math.min(1, area.width / w, area.height / h);
    w *= fit;
    h *= fit;
    var x = after.x + (after.width - w) / 2;
    var y = after.y + (after.height - h) / 2;
    return {
        x: Math.max(area.x, Math.min(x, area.x + area.width - w)),
        y: Math.max(area.y, Math.min(y, area.y + area.height - h)),
        width: w, height: h
    };
}

function hidePreview(st) {
    st.preview = null;
    if (outlineOwner === st) {
        outlineOwner = null;
        try {
            workspace.hideOutline();
        } catch (e) {
            print("multideck: cannot hide outline: " + e);
        }
    }
}

function landingOutput(win) {
    var g = win.frameGeometry;
    if (typeof workspace.outputAt === "function") {
        try {
            return workspace.outputAt({ x: g.x + g.width / 2, y: g.y + g.height / 2 }) || win.output;
        } catch (e) {
            // The point overload is optional. The window's output is the fallback.
        }
    }
    return win.output;
}

function updatePreview(st) {
    var win = st.win;
    var drag = st.drag;
    if (!enabled || !win.move || !drag || !drag.before || win.resizeable === false ||
        isSpecial(win) || win.minimized || managedFrame(st) ||
        typeof workspace.showOutline !== "function")
        return hidePreview(st);
    var target = landingOutput(win);
    var to = outputName(target);
    if (!to || to === drag.from || atSnapEdge(target))
        return hidePreview(st);

    // Reuse a single preview request while the pointer stays on this output.
    // Release always gets a fresh decision, even for the same pair.
    if (!st.preview || st.preview.to !== to) {
        hidePreview(st);
        var preview = st.preview = { to: to };
        requestCorrection(win, drag.from, to, function (policy) {
            if (st.preview !== preview || !policy || !policy.showDragPreview)
                return;
            preview.policy = policy;
            updatePreview(st);
        });
    } else if (st.preview.policy) {
        var rect = correctedRect(drag.before, win.frameGeometry, st.preview.policy, target, true);
        if (rect) {
            workspace.showOutline(rect);
            outlineOwner = st;
        } else if (outlineOwner === st) {
            hidePreview(st);
        }
    }
}

function finishTransition(st, move, policy) {
    // Identity matters even for A -> B -> A -> B. Output names alone cannot
    // distinguish the first visit from the last, or a reused window id.
    if (st.pending !== move)
        return;
    st.pending = null;
    var win = st.win;
    if (st.drag || win.move || win.resize || outputName(win.output) !== move.to)
        return;
    st.geom = clone(win.frameGeometry);
    if (isSpecial(win) || win.minimized || win.resizeable === false || managedFrame(st))
        return;
    var rect = correctedRect(move.before, st.geom, policy, win.output);
    if (!rect)
        return;
    // A Wayland client commits asynchronously. Remember the intended frame
    // until a same-output frameGeometryChanged supplies the actual result.
    st.geom = clone(rect);
    win.frameGeometry = rect;
    print("multideck: corrected " + move.from + " -> " + move.to +
          " " + Math.round(move.before.width) + "x" + Math.round(move.before.height) +
          " -> " + Math.round(rect.width) + "x" + Math.round(rect.height));
}

function transition(st, drag) {
    var win = st.win;
    var to = outputName(win.output);
    var from = drag ? drag.from : st.output;
    if (!to || (!drag && from === to))
        return;
    var earlier = drag ? drag.earlier : st.pending;
    st.pending = null;
    st.output = to;
    var before = drag ? drag.before : st.geom;
    st.geom = clone(win.frameGeometry);
    if (!from || from === to || isSpecial(win))
        return;

    // Zoom depends on the actual destination, independent of geometry vetoes.
    var cls = String(win.resourceClass || "");
    if (cls)
        daemonCall("WindowTransitioned", [cls, from, to], function () {});
    if (!enabled || win.minimized || win.resizeable === false || managedFrame(st) ||
        (drag && (drag.resize || atSnapEdge(win.output))))
        return;

    // If an earlier programmatic move hasn't been applied yet, its source
    // frame is still the baseline. A quick return requires no correction.
    var move = { from: earlier ? earlier.from : from, to: to,
                 before: earlier ? earlier.before : (before || st.geom) };
    if (move.from === to)
        return;
    st.pending = move;
    function request() {
        if (st.pending !== move)
            return;
        requestCorrection(win, move.from, to, function (policy) {
            if (st.pending === move && policy && typeof policy.settleDelayMs === "number")
                settleDelayMs = Math.max(0, policy.settleDelayMs);
            finishTransition(st, move, policy);
        });
    }
    if (!drag && hasSetTimeout && settleDelayMs > 0)
        setTimeout(request, settleDelayMs);
    else
        request();
}

function beginDrag(st) {
    var win = st.win;
    st.drag = {
        earlier: st.pending,
        from: outputName(win.output),
        resize: !!win.resize,
        // Pulling a maximized window off its edge restores a different frame.
        // Never scale the original screen-sized rectangle as a floating window.
        before: managedFrame(st) ? null : clone(win.frameGeometry)
    };
    st.pending = null;
}

function frameChanged(st) {
    var win = st.win;
    if (st.drag) {
        if (!st.drag.before && !managedFrame(st))
            st.drag.before = clone(win.frameGeometry);
        updatePreview(st);
    } else if (!win.move && !win.resize && !st.pending &&
               outputName(win.output) === st.output && outputName(landingOutput(win)) === st.output) {
        // A new frame can precede outputChanged. Its center must still be on
        // the source before it can replace the source dimensions.
        st.geom = clone(win.frameGeometry);
    }
}

function cancelCorrection(st) {
    st.pending = null;
    hidePreview(st);
}

function forget(st) {
    if (!st || tracked[st.id] !== st)
        return;
    cancelCorrection(st);
    st.drag = null;
    delete tracked[st.id];
}

function track(win) {
    if (isSpecial(win) || !win.frameGeometry)
        return;
    var id = key(win);
    if (tracked[id])
        return;
    var st = tracked[id] = {
        id: id, win: win, output: outputName(win.output), geom: clone(win.frameGeometry),
        drag: null, preview: null, pending: null, maximizing: false
    };
    connectIf(win, "interactiveMoveResizeStarted", function () { beginDrag(st); });
    connectIf(win, "interactiveMoveResizeFinished", function () {
        hidePreview(st);
        var drag = st.drag;
        st.drag = null;
        transition(st, drag);
    });
    connectIf(win, "outputChanged", function () {
        if (!st.drag && !win.move && !win.resize)
            transition(st, null);
    });
    connectIf(win, "frameGeometryChanged", function () { frameChanged(st); });
    connectIf(win, "maximizedAboutToChange", function (mode) {
        st.maximizing = Number(mode) !== 0;
        if (st.maximizing)
            cancelCorrection(st);
    });
    connectIf(win, "maximizedChanged", function () {
        st.maximizing = false;
        if (win.maximizeMode)
            cancelCorrection(st);
    });
    connectIf(win, "tileChanged", function () {
        if (win.tile)
            cancelCorrection(st);
    });
    connectIf(win, "fullScreenChanged", function () {
        if (win.fullScreen)
            cancelCorrection(st);
    });
    connectIf(win, "closed", function () { forget(st); });
}

try {
    registerShortcut("Multi-Deck: toggle corrections", "Multi-Deck: toggle corrections",
                     "Ctrl+Alt+Shift+D", toggleCorrections);
} catch (e) {
    print("multideck: cannot register shortcut: " + e);
}
connectIf(workspace, "windowAdded", track);
connectIf(workspace, "windowRemoved", function (win) { forget(tracked[key(win)]); });
if (typeof workspace.windowList === "function")
    workspace.windowList().forEach(track);
