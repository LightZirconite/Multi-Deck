const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const source = fs.readFileSync(path.join(__dirname, '../../linux/kwin-script/contents/code/main.js'), 'utf8');

function fixture() {
    const a = { name: 'A', geometry: { x: 0, y: 0, width: 3000, height: 2000 } };
    const b = { name: 'B', geometry: { x: 3000, y: 0, width: 3000, height: 2000 } };
    const win = { internalId: '1', normalWindow: true, resourceClass: 'code', output: a,
        frameGeometry: { x: 50, y: 50, width: 800, height: 600 }, move: false };
    const state = { enabled: true, mode: 'all', deferred: [], delay: false, transitions: [] };
    const ctx = vm.createContext({
        print() {}, readConfig: (_key, fallback) => fallback, registerShortcut() {},
        workspace: { windowList: () => [win], clientArea: (_type, output) => output.geometry },
        callDBus(_service, _path, _iface, method, ...args) {
            const cb = args.pop();
            if (method === 'GetCorrectionConfig') cb(JSON.stringify({ mode: state.enabled ? state.mode : 'off', excluded: ['steam'], x11List: [] }));
            else if (method === 'GetTransitionFactor') {
                const factor = state.enabled ? (args[0] === 'A' ? 0.75 : 1 / 0.75) : 1;
                if (state.delay) state.deferred.push(() => cb(factor)); else cb(factor);
            } else if (method === 'WindowTransitioned') { state.transitions.push(args); cb(); }
        }
    });
    vm.runInContext(source, ctx);
    function drag(to, observed = 1) {
        win.move = true;
        ctx.tracked['1'].geom = ctx.clone(win.frameGeometry);
        win.output = to;
        win.frameGeometry = { ...win.frameGeometry, width: win.frameGeometry.width * observed, height: win.frameGeometry.height * observed };
        ctx.onOutputChanged(win);
        win.move = false;
        ctx.onMoveResizeFinished(win);
    }
    return { ctx, state, win, a, b, drag };
}

test('drag is corrected only after release and round trip restores dimensions', () => {
    const { ctx, win, a, b, drag } = fixture();
    win.move = true; win.output = b;
    ctx.onOutputChanged(win);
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
