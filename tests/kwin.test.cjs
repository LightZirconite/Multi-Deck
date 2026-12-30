const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../kwin-script/contents/code/main.js'), 'utf8');

function signal() {
    const listeners = [];
    const emit = (...args) => listeners.forEach(fn => fn(...args));
    emit.connect = fn => listeners.push(fn);
    return emit;
}

function fixture() {
    const a = { name: 'A', geometry: { x: 0, y: 0, width: 3000, height: 2000 } };
    const b = { name: 'B', geometry: { x: 3000, y: 0, width: 3000, height: 2000 } };
    const win = { internalId: '1', normalWindow: true, resourceClass: 'code', output: a,
        frameGeometry: { x: 50, y: 50, width: 800, height: 600 }, move: false,
        outputChanged: signal(), frameGeometryChanged: signal(), closed: signal(),
        interactiveMoveResizeStarted: signal(), interactiveMoveResizeFinished: signal(),
        maximizedAboutToChange: signal(), maximizedChanged: signal(), tileChanged: signal() };
    const state = { enabled: true, mode: 'all', deferred: [], delay: false, transitions: [],
        outlines: [], requests: [], preview: true, fitOnly: false, factor: 0.75 };
    const workspace = {
        windowList: () => [win], clientArea: (_type, output) => output.area || output.geometry,
        showOutline(rect) { state.outlines.push(rect); }, hideOutline() { state.outlines.push(null); }
    };
    const ctx = vm.createContext({
        print() {}, readConfig: (_key, fallback) => fallback, registerShortcut() {}, workspace,
        callDBus(_service, _path, _iface, method, ...args) {
            const cb = args.pop();
            if (method === 'GetWindowCorrection') {
                const [from, to, cls, desktop] = args;
                state.requests.push(args);
                const allowed = state.enabled && state.mode === 'all' && cls !== 'steam' && desktop !== 'steam';
                const fitOnly = allowed && from !== to && state.fitOnly;
                const factor = !allowed || fitOnly || from === to ? 1 : (from === 'A' ? state.factor : 1 / state.factor);
                const reply = JSON.stringify({
                    factor, fitOnly, minWindowSize: 120, showDragPreview: state.preview, settleDelayMs: 150
                });
                if (state.delay) state.deferred.push(() => cb(reply)); else cb(reply);
            } else if (method === 'WindowTransitioned') { state.transitions.push(args); cb(); }
            else throw new Error('Unexpected method ' + method);
        }
    });
    vm.runInContext(source, ctx);
    function start() {
        win.move = true;
        win.interactiveMoveResizeStarted();
    }
    function finish() {
        win.move = win.resize = false;
        win.interactiveMoveResizeFinished();
    }
    function cross(to) {
        const previous = win.output;
        win.output = to;
        win.outputChanged(previous);
    }
    function frame(rect) {
        const previous = win.frameGeometry;
        win.frameGeometry = { ...previous, ...rect };
        win.frameGeometryChanged(previous);
    }
    function drag(to, observed = 1) {
        start();
        cross(to);
        frame({ width: win.frameGeometry.width * observed, height: win.frameGeometry.height * observed });
        finish();
    }
    return { ctx, state, win, a, b, drag, start, cross, frame, finish, workspace };
}

test('drag is corrected only after release and round trip restores dimensions', () => {
    const { ctx, win, a, b, drag } = fixture();
    win.move = true; win.output = b;
    win.outputChanged(a);
    assert.equal(win.frameGeometry.width, 800);
    assert.equal(ctx.tracked['1'].output, 'A');
    win.output = a; win.move = false;
    drag(b); assert.equal(win.frameGeometry.width, 600);
    drag(a); assert.equal(win.frameGeometry.width, 800);
    assert.equal(win.frameGeometry.height, 600);
});

test('observed compositor resize is measured on both legs', () => {
    const { win, a, b, drag } = fixture();
    drag(b, 0.75); assert.equal(win.frameGeometry.width, 600);
    drag(a, 1 / 0.75); assert.equal(win.frameGeometry.width, 800);
});

test('pause takes effect for an already visited output pair', () => {
    const { state, win, a, b, drag } = fixture();
    drag(b); drag(a);
    state.enabled = false;
    drag(b); assert.equal(win.frameGeometry.width, 800);
});

test('maximized windows still report transitions and refresh their baseline', () => {
    const { ctx, state, win, b, drag } = fixture();
    win.maximized = true;
    drag(b);
    assert.equal(win.frameGeometry.width, 800);
    assert.equal(ctx.tracked['1'].output, 'B');
    assert.equal(state.transitions.length, 1);
});

test('late D-Bus response cannot resize a window that moved back', () => {
    const { state, win, a, b, drag } = fixture();
    state.preview = false;
    state.delay = true;
    drag(b); drag(a);
    state.deferred.forEach(cb => cb());
    assert.equal(win.frameGeometry.width, 800);
});

test('exclusions and compositor opt-in list remain authoritative', () => {
    const { state, win, a, b, drag } = fixture();
    win.resourceClass = 'steam';
    drag(b); assert.equal(win.frameGeometry.width, 800);
    win.resourceClass = 'code'; state.mode = 'x11';
    drag(a); assert.equal(win.frameGeometry.width, 800);
});

test('KWin 6 maximizeMode protects fully and partially maximized windows', () => {
    for (const mode of [1, 2, 3]) {
        const { ctx, state, win, b, drag } = fixture();
        win.maximizeMode = mode;
        drag(b);
        assert.equal(win.frameGeometry.width, 800);
        assert.equal(ctx.tracked['1'].output, 'B');
        assert.equal(state.transitions.length, 1);
    }
});

test('KWin 6 tile and workArea fill protect snapped and tiled windows', () => {
    // 1. Tiled window
    {
        const { ctx, state, win, b, drag } = fixture();
        win.tile = { row: 0, col: 0 };
        drag(b);
        assert.equal(win.frameGeometry.width, 800);
        assert.equal(ctx.tracked['1'].output, 'B');
        assert.equal(state.transitions.length, 1);
    }
    // 2. Window filling the destination workArea (e.g. snapped to full screen)
    {
        const { ctx, state, win, b, drag } = fixture();
        win.frameGeometry = { x: 3000, y: 0, width: 3000, height: 2000 };
        drag(b);
        assert.equal(win.frameGeometry.width, 3000);
        assert.equal(win.frameGeometry.height, 2000);
        assert.equal(ctx.tracked['1'].output, 'B');
    }
    // 3. Window dragged to top edge (snapped to top)
    {
        const { ctx, state, win, b, drag } = fixture();
        win.frameGeometry = { x: 3000, y: 0, width: 2980, height: 1200 };
        drag(b);
        assert.equal(win.frameGeometry.width, 2980);
        assert.equal(ctx.tracked['1'].output, 'B');
    }
});

test('dragging a maximized window to the middle uses its restored floating size', () => {
    const { win, a, b, start, cross, frame, finish, drag, state } = fixture();
    a.geometry = { x: 1920, y: 0, width: 2560, height: 1440 };
    b.geometry = { x: 0, y: 0, width: 1920, height: 1080 };
    win.output = b;
    win.maximizeMode = 3;
    frame(b.geometry);
    start();
    win.maximizeMode = 0;
    win.maximizedChanged();
    frame({ x: 300, y: 180, width: 960, height: 600 });
    cross(a);
    frame({ x: 2550 });
    finish();
    assert.equal(win.maximizeMode, 0);
    assert.equal(win.frameGeometry.width, 1280);
    assert.equal(win.frameGeometry.height, 800);
    drag(b);
    assert.equal(win.frameGeometry.width, 960);
    assert.equal(win.frameGeometry.height, 600);
    assert.deepEqual(state.transitions, [['code', 'B', 'A'], ['code', 'A', 'B']]);
});

test('top-edge release leaves the floating frame alone until KWin commits maximize', () => {
    const { win, a, b, start, cross, frame, finish, state, workspace } = fixture();
    b.geometry = { x: -1920, y: -300, width: 1920, height: 1080 };
    b.area = { x: -1920, y: -260, width: 1920, height: 1040 };
    for (const output of [b, a]) {
        start();
        cross(output);
        workspace.cursorPos = { x: output.geometry.x + 450, y: output.geometry.y };
        frame({ x: output.geometry.x + 50, y: output.geometry.y + 5, width: 800, height: 600 });
        finish();
        assert.equal(win.frameGeometry.width, 800);
        win.maximizeMode = 3;
        win.maximizedChanged();
        frame(output.area || output.geometry);
        win.maximizeMode = 0;
        win.maximizedChanged();
        frame({ width: 800, height: 600 });
    }
    assert.equal(state.transitions.length, 2);
});

test('pending maximize and tiling win against a delayed correction', () => {
    for (const kind of ['maximize', 'tile', 'fullscreen', 'legacy partial']) {
        const { win, b, state, cross } = fixture();
        state.delay = true;
        cross(b);
        if (kind === 'maximize') win.maximizedAboutToChange(3);
        if (kind === 'tile') { win.tile = {}; win.tileChanged(); }
        if (kind === 'fullscreen') win.fullScreen = true;
        if (kind === 'legacy partial') win.maximizedVertically = true;
        state.deferred.forEach(cb => cb());
        assert.equal(win.frameGeometry.width, 800, kind);
        assert.equal(state.transitions.length, 1);
    }
});

test('outputChanged followed by an asynchronous frame does not double scale', () => {
    const { win, a, b, state, cross, frame } = fixture();
    state.delay = true;
    cross(b);
    frame({ x: 3300, width: 600, height: 450 });
    state.deferred.shift()();
    assert.equal(win.frameGeometry.width, 600);
    cross(a);
    frame({ x: 500, width: 800, height: 600 });
    state.deferred.shift()();
    assert.equal(win.frameGeometry.width, 800);
    assert.equal(win.frameGeometry.height, 600);
});

test('an old reply cannot apply to a later visit to the same output', () => {
    const { win, a, b, state, cross } = fixture();
    state.delay = true;
    cross(b);
    cross(a);
    cross(b);
    state.deferred.shift()();
    assert.equal(win.frameGeometry.width, 800);
    state.deferred.reverse().forEach(cb => cb());
    assert.equal(win.frameGeometry.width, 600);
    assert.deepEqual(state.transitions, [['code', 'A', 'B'], ['code', 'B', 'A'], ['code', 'A', 'B']]);
});

test('resize, same-screen drag and close invalidate outstanding replies', () => {
    for (const action of ['resize', 'drag', 'close']) {
        const { win, b, state, cross, frame, start, finish } = fixture();
        state.delay = true;
        cross(b);
        if (action === 'close') win.closed();
        else {
            if (action === 'resize') { win.resize = true; win.interactiveMoveResizeStarted(); }
            else start();
            frame({ width: 900 });
            finish();
        }
        state.deferred.forEach(cb => cb());
        assert.equal(win.frameGeometry.width, action === 'close' ? 800 : 900);
    }
});

test('a resize across screens keeps the explicit user size and reports zoom once', () => {
    const { win, b, state, cross, frame, finish } = fixture();
    win.resize = true;
    win.interactiveMoveResizeStarted();
    cross(b);
    frame({ width: 1500, height: 920 });
    finish();
    win.outputChanged();
    assert.equal(win.frameGeometry.width, 1500);
    assert.equal(win.frameGeometry.height, 920);
    assert.equal(state.transitions.length, 1);
});

test('preview follows the measured size and cannot reappear after crossing back', () => {
    const { win, a, b, state, start, cross, frame, finish } = fixture();
    start();
    cross(b);
    frame({ x: 3500, width: 600, height: 450 });
    assert.equal(state.outlines.at(-1).width, 600);
    state.delay = true;
    frame({ x: 3600 });
    cross(a);
    frame({ x: 300, width: 800, height: 600 });
    state.deferred.forEach(cb => cb());
    assert.equal(state.outlines.at(-1), null);
    finish();
    assert.equal(win.frameGeometry.width, 800);
    assert.equal(state.transitions.length, 0);
});

test('restore immediately after correction updates the next programmatic baseline', () => {
    const { win, a, b, cross, frame } = fixture();
    cross(b);
    assert.equal(win.frameGeometry.width, 600);
    frame({ width: 720, height: 540 });
    cross(a);
    assert.equal(win.frameGeometry.width, 960);
    assert.equal(win.frameGeometry.height, 720);
});

test('a floating window above a staggered work area is not a top snap', () => {
    const { win, b, drag } = fixture();
    b.geometry.y = 500;
    win.frameGeometry = { x: 3000, y: 200, width: 2970, height: 1000 };
    drag(b);
    assert.equal(win.frameGeometry.width, 2227.5);
    assert.equal(win.frameGeometry.y, 500);
});

test('a later maximize and restore supersede any in-flight move', () => {
    const { state, win, b, cross, frame } = fixture();
    state.delay = true;
    cross(b);
    win.maximizedAboutToChange(3);
    win.maximizeMode = 3;
    win.maximizedChanged();
    frame(b.geometry);
    win.maximizedAboutToChange(0);
    win.maximizeMode = 0;
    win.maximizedChanged();
    frame({ x: 3100, y: 100, width: 900, height: 640 });
    state.deferred.forEach(cb => cb());
    assert.equal(win.frameGeometry.width, 900);
    assert.equal(win.frameGeometry.height, 640);
});

test('a destination frame can arrive before outputChanged', () => {
    const { win, a, b, workspace, frame, cross } = fixture();
    workspace.outputAt = point => point.x >= b.geometry.x ? b : a;
    frame({ x: 3400, width: 600, height: 450 });
    cross(b);
    assert.equal(win.frameGeometry.width, 600);
    frame({ x: 100, width: 800, height: 600 });
    cross(a);
    assert.equal(win.frameGeometry.width, 800);
});

test('one preview request per destination, fresh policy at release', () => {
    const { state, win, b, start, cross, frame, finish } = fixture();
    start();
    cross(b);
    for (let i = 0; i < 50; i++) frame({ x: 3200 + i });
    assert.equal(state.requests.length, 1);
    assert.equal(win.frameGeometry.width, 800);
    state.enabled = false;
    finish();
    assert.equal(state.requests.length, 2);
    assert.equal(state.outlines.at(-1), null);
    assert.equal(win.frameGeometry.width, 800);
});

test('a deferred outline cannot reopen after release or a cancelled drag', () => {
    const { state, win, a, b, start, cross, frame, finish } = fixture();
    state.delay = true;
    start();
    cross(b);
    frame({ x: 3200 });
    cross(a);
    frame({ x: 200 });
    finish();
    assert.equal(state.deferred.length, 1);
    state.deferred.shift()();
    assert.equal(state.outlines.length, 0);
    assert.equal(state.transitions.length, 0);
    assert.equal(win.frameGeometry.width, 800);
});

test('a frame already corrected by KWin is preserved while paused', () => {
    const { win, state, a, b, drag } = fixture();
    state.enabled = false;
    drag(b, 0.75);
    assert.equal(win.frameGeometry.width, 600);
    drag(a, 1 / 0.75);
    assert.equal(win.frameGeometry.width, 800);
});

test('fixed size, minimized and non-application windows are never resized', () => {
    for (const flags of [{resizeable: false}, {minimized: true}, {normalWindow: false}]) {
        const { win, b, drag } = fixture();
        Object.assign(win, flags);
        drag(b);
        assert.equal(win.frameGeometry.width, 800);
    }
});

function fitFixture() {
    const f = fixture();
    f.state.fitOnly = true;
    f.a.geometry = { x: 1920, y: 0, width: 2560, height: 1440 };
    f.a.area = { ...f.a.geometry, height: 1392 };
    f.b.geometry = { x: 0, y: 0, width: 1920, height: 1080 };
    f.win.resourceClass = 'Chatgpt';
    f.frame({ x: 2100, y: 50, width: 1200, height: 900 });
    f.drop = (output, rect) => {
        f.start();
        f.cross(output);
        f.frame(rect);
        f.finish();
    };
    return f;
}

test('fit only leaves fitting windows unchanged in both directions', () => {
    const { win, a, b, drop } = fitFixture();
    for (let i = 0; i < 3; i++) {
        drop(b, { x: 200, y: 50 });
        assert.deepEqual({ ...win.frameGeometry }, { x: 200, y: 50, width: 1200, height: 900 });
        drop(a, { x: 2000, y: 120 });
        assert.deepEqual({ ...win.frameGeometry }, { x: 2000, y: 120, width: 1200, height: 900 });
    }
});

test('fit only moves an overflowing window the minimum distance, including near-full frames', () => {
    const { win, a, b, drop, frame } = fitFixture();
    drop(b, { x: 766, y: 50 });
    assert.deepEqual({ ...win.frameGeometry }, { x: 720, y: 50, width: 1200, height: 900 });
    drop(a, { x: 1880, y: 30 });
    assert.equal(win.frameGeometry.x, 1920);
    frame({ x: 2100, y: 150, width: 1920, height: 1080 });
    drop(b, { x: 24, y: 0 });
    assert.deepEqual({ ...win.frameGeometry }, b.geometry);
});

test('fit only caps each dimension separately and restores the original on return', () => {
    const { win, a, b, drop, frame } = fitFixture();
    for (const [width, height] of [[2475, 1373], [2200, 700], [1200, 1200]]) {
        frame({ x: 1930, y: 5, width, height });
        drop(b, { x: 100, y: 20 });
        assert.equal(win.frameGeometry.width, Math.min(1920, width));
        assert.equal(win.frameGeometry.height, Math.min(1080, height));
        assert.ok(win.frameGeometry.x + win.frameGeometry.width <= 1920);
        assert.ok(win.frameGeometry.y + win.frameGeometry.height <= 1080);
        drop(a, { x: 2100, y: 75 });
        assert.equal(win.frameGeometry.width, width);
        assert.equal(win.frameGeometry.height, height);
        assert.ok(win.frameGeometry.x >= 1920);
        assert.ok(win.frameGeometry.y + height <= a.area.height);
    }
});

test('fit only forgets the old size after a deliberate resize', () => {
    const { win, a, b, drop, frame, finish } = fitFixture();
    frame({ width: 2300 });
    drop(b, { x: -40 });
    assert.equal(win.frameGeometry.width, 1920);
    win.resize = true;
    win.interactiveMoveResizeStarted();
    frame({ width: 1100, height: 800 });
    finish();
    drop(a, { x: 2200 });
    assert.equal(win.frameGeometry.width, 1100);
    assert.equal(win.frameGeometry.height, 800);
});

test('fit only respects pause, exclusions, top-edge maximization and tiles', () => {
    for (const kind of ['pause', 'excluded', 'top', 'tile', 'maximized']) {
        const { win, state, b, drop, workspace } = fitFixture();
        if (kind === 'pause') state.enabled = false;
        if (kind === 'excluded') win.resourceClass = 'steam';
        if (kind === 'top') workspace.cursorPos = { x: 1400, y: 0 };
        if (kind === 'tile') win.tile = {};
        if (kind === 'maximized') win.maximizeMode = 3;
        drop(b, { x: 900, y: 0 });
        assert.equal(win.frameGeometry.x, 900, kind);
    }
});

test('client size constraints arriving after a fit trigger one position adjustment', () => {
    const { win, b, drop, frame } = fitFixture();
    drop(b, { x: 780, y: 200 });
    assert.equal(win.frameGeometry.x, 720);
    frame({ width: 1270, height: 950 });
    assert.deepEqual({ ...win.frameGeometry }, { x: 650, y: 130, width: 1270, height: 950 });
    frame({ x: 700 });
    assert.equal(win.frameGeometry.x, 700);
});

test('density mode contains an already scaled window instead of skipping placement', () => {
    const { win, state, b, drop } = fitFixture();
    state.fitOnly = false;
    drop(b, { x: 1080, y: 230, width: 900, height: 675 });
    assert.deepEqual({ ...win.frameGeometry }, { x: 1020, y: 230, width: 900, height: 675 });
});

function adjustedFixture() {
    const f = fitFixture();
    f.state.fitOnly = false;
    f.state.factor = (1920 / 2560) * 1.1;
    return f;
}

test('physical size adjustment survives many round trips and client rounding', () => {
    const { win, frame, drop, a, b } = adjustedFixture();
    for (const [width, height] of [[1600, 1000], [1603, 1003]]) {
        frame({ width, height });
        for (let i = 0; i < 20; i++) {
            drop(b, { x: 250, y: 70 });
            assert.equal(Math.round(win.frameGeometry.width), Math.round(width * 0.825));
            assert.equal(Math.round(win.frameGeometry.height), Math.round(height * 0.825));
            frame({ width: Math.round(win.frameGeometry.width), height: Math.round(win.frameGeometry.height) });
            drop(a, { x: 2200, y: 130 });
            assert.equal(Math.round(win.frameGeometry.width), width);
            assert.equal(Math.round(win.frameGeometry.height), height);
            frame({ width, height });
        }
    }
});

test('density correction recovers an oversize window after fitting to a smaller work area', () => {
    const { win, frame, drop, a, b } = adjustedFixture();
    b.area = { x: 0, y: 36, width: 1920, height: 1044 };
    frame({ x: 1940, y: 8, width: 2475, height: 1373 });
    for (let i = 0; i < 5; i++) {
        drop(b, { x: -40, y: -50 });
        const g = win.frameGeometry;
        assert.ok(g.x >= 0 && g.x + g.width <= 1920);
        assert.ok(g.y >= 36 && g.y + g.height <= 1080);
        assert.ok(Math.abs(g.width / g.height - 2475 / 1373) < 1e-9);
        frame({ width: Math.round(g.width), height: Math.round(g.height) });
        drop(a, { x: 2120, y: 100 });
        assert.equal(Math.round(win.frameGeometry.width), 2475);
        assert.equal(Math.round(win.frameGeometry.height), 1373);
        assert.ok(win.frameGeometry.y >= 0 && win.frameGeometry.y + win.frameGeometry.height <= 1392);
    }
});

test('an explicit user resize on the smaller panel becomes the new baseline', () => {
    const { win, frame, drop, finish, a, b } = adjustedFixture();
    frame({ width: 2475, height: 1373 });
    drop(b, { x: -10, y: 20 });
    win.resize = true;
    win.interactiveMoveResizeStarted();
    frame({ x: 200, y: 120, width: 990, height: 660 });
    finish();
    drop(a, { x: 2100, y: 60 });
    assert.equal(Math.round(win.frameGeometry.width), 1200);
    assert.equal(Math.round(win.frameGeometry.height), 800);
});

test('preview agrees with the adjusted frame even if the compositor already resized', () => {
    const { win, state, start, frame, cross, finish, b } = adjustedFixture();
    frame({ width: 1600, height: 1000 });
    start();
    cross(b);
    frame({ x: 700, y: 150, width: 1320, height: 825 });
    const preview = state.outlines.at(-1);
    assert.equal(win.frameGeometry.x, 700);
    finish();
    assert.deepEqual({ ...win.frameGeometry }, { ...preview });
    assert.deepEqual({ ...win.frameGeometry }, { x: 600, y: 150, width: 1320, height: 825 });
});
