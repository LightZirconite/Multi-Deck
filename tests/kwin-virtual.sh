#!/usr/bin/env bash
# Optional end-to-end check with a disposable KWin and a Wayland or XWayland client.
set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
case "${1:-}" in
    "") platform=wayland ;;
    --xwayland) platform=xcb ;;
    *) echo "Usage: $0 [--xwayland]" >&2; exit 2 ;;
esac
binary="$root/dist/multideck"
[[ -x "$binary" ]] || { echo 'Build dist/multideck first.' >&2; exit 1; }
lab="$(mktemp -d -t multideck-virtual.XXXXXX)"
trap 'rm -rf -- "$lab"' EXIT
mkdir -p "$lab/config/Multi-Deck" "$lab/data/Multi-Deck" "$lab/runtime"
chmod 700 "$lab/runtime"
# Virtual outputs have no EDID. Simulate a density difference without changing
# either output's resolution or compositor scale.
cat > "$lab/config/Multi-Deck/config.json" <<'JSON'
{
  "referenceMonitor": "UNKNOWN#Virtual-0",
  "monitors": {"UNKNOWN#Virtual-1": {"scaleOverride": 0.75}},
  "scaling": {"mode": "off", "applyPerOutputScale": false},
  "zoom": {"enabled": false}
}
JSON
echo '{"setupCompleted":true}' > "$lab/data/Multi-Deck/state.json"

# Do not inherit a desktop socket, D-Bus address, or user configuration.
# Use shared memory for XWayland. Virtual outputs may not support DMA-BUF import.
env -i LANG=C.UTF-8 PATH=/usr/bin:/bin HOME="$lab" XDG_RUNTIME_DIR="$lab/runtime" \
    XDG_CONFIG_HOME="$lab/config" XDG_DATA_HOME="$lab/data" \
    QT_FORCE_STDERR_LOGGING=1 LIBGL_ALWAYS_SOFTWARE=1 XWAYLAND_NO_GLAMOR=1 \
    timeout -k 3 35 dbus-run-session -- bash -s "$root" "$platform" <<'SESSION'
set -euo pipefail
root="$1"
cd "$HOME"
export TEST_PLATFORM="$2"
extra=()
if [[ "$TEST_PLATFORM" == xcb ]]; then extra+=(--xwayland); fi
# Only a child of this compositor receives its private XWayland DISPLAY.
cat > client.sh <<'CLIENT'
#!/usr/bin/env bash
set -eu
for i in {1..120}; do
    if [[ -f "$HOME/ready" ]]; then break; fi
    sleep .1
done
[[ -f "$HOME/ready" ]] || exit 1
export QT_QPA_PLATFORM="$TEST_PLATFORM"
exec konsole --separate --nofork -e /usr/bin/sleep 30 >"$HOME/client.log" 2>&1
CLIENT
chmod +x client.sh
kwin_wayland --virtual --width 1440 --height 960 --output-count 2 \
    --no-lockscreen --no-kactivities --no-global-shortcuts --socket md-test \
    "${extra[@]}" "$HOME/client.sh" >kwin.log 2>&1 &
compositor=$!
finish() {
    if (( $? != 0 )); then tail -n 20 kwin.log client.log >&2 || true; fi
    for pid in ${agent:-} "$compositor"; do
        kill -TERM "$pid" 2>/dev/null || true
    done
    wait || true
}
trap finish EXIT
export WAYLAND_DISPLAY=md-test QT_QPA_PLATFORM=wayland
await_result() {
    for attempt in {1..60}; do
        if "$@" 2>/dev/null; then return; fi
        sleep 0.1
    done
    echo "Timed out waiting for $*" >&2
    exit 1
}
await_result test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
await_result qdbus6 org.kde.KWin /Scripting >/dev/null
"$root/dist/multideck" daemon >agent.log 2>&1 &
agent=$!
await_result qdbus6 org.multideck.Agent /org/multideck/Agent org.multideck.Agent1.GetEnabled >/dev/null

load_script() {
    local id
    id="$(qdbus6 org.kde.KWin /Scripting org.kde.kwin.Scripting.loadScript "$1" "$2")"
    qdbus6 org.kde.KWin "/Scripting/Script$id" org.kde.kwin.Script.run
}
# Read the actual committed frame, including the maximize flags. A successful
# method return alone says nothing about the client applying a resize.
cat > observe.js <<'JS'
workspace.windowAdded.connect(function (win) {
    if (!win.normalWindow) return;
    function report() {
        var g = win.frameGeometry;
        print("md-frame " + win.output.name + " " + g.width + "x" + g.height + " mode=" + win.maximizeMode +
              " pos=" + g.x + "," + g.y);
    }
    win.frameGeometryChanged.connect(report);
    win.maximizedChanged.connect(report);
    report();
});
JS
load_script "$HOME/observe.js" observe
touch ready
await_result grep -q 'md-frame ' kwin.log

step() {
    local line
    line="$(wc -l < kwin.log)"
    printf '%s\n' 'var w = workspace.windowList().filter(function(win) { return win.normalWindow; })[0];' "$2" > "$1.js"
    load_script "$HOME/$1.js" "$1"
    await_result new_frame "$line" "$3"
    echo "$TEST_PLATFORM  $1  $3"
}
new_frame() {
    tail -n "+$(($1 + 1))" kwin.log | grep -Fq "md-frame $2"
}
step initial 'w.frameGeometry={x:100,y:100,width:800,height:600};' 'Virtual-0 800x600 mode=0'
load_script "$root/kwin-script/contents/code/main.js" multideck
step outbound 'w.frameGeometry={x:1550,y:100,width:w.width,height:w.height};' 'Virtual-1 600x450 mode=0'
step return 'w.frameGeometry={x:100,y:100,width:w.width,height:w.height};' 'Virtual-0 800x600 mode=0'
step maximize 'w.setMaximize(true,true);' 'Virtual-0 1440x960 mode=3'
step max_outbound 'workspace.slotWindowToNextScreen();' 'Virtual-1 1440x960 mode=3'
step max_return 'workspace.slotWindowToNextScreen();' 'Virtual-0 1440x960 mode=3'

# Switch policies without restarting the agent, keeping the same density
# difference. Drop the frame across the shared edge and check both bounds.
sed -i 's/"zoom":/"windowScaling": {"fitOnly": true}, "zoom":/' "$XDG_CONFIG_HOME/Multi-Deck/config.json"
fit_ready() {
    qdbus6 org.multideck.Agent /org/multideck/Agent org.multideck.Agent1.GetWindowCorrection \
        Virtual-0 Virtual-1 konsole org.kde.konsole | grep -q '"fitOnly":true'
}
await_result fit_ready
step unmaximize 'w.setMaximize(false,false);' 'Virtual-0 800x600 mode=0'
step fit_outbound 'w.frameGeometry={x:1400,y:100,width:w.width,height:w.height};' 'Virtual-1 800x600 mode=0 pos=1440,100'
step fit_return 'w.frameGeometry={x:700,y:100,width:w.width,height:w.height};' 'Virtual-0 800x600 mode=0 pos=640,100'

# A viewing preference multiplies only the EDID-derived frame ratio.
# Verify the actual frame on both legs, including a round trip where the
# desktop cannot fit the full target size.
sed -i 's/"fitOnly": true/"fitOnly": false/; s/"scaleOverride": 0.75/"scaleOverride": 0.75, "windowSizePercent": 110/' "$XDG_CONFIG_HOME/Multi-Deck/config.json"
preference_ready() {
    qdbus6 org.multideck.Agent /org/multideck/Agent org.multideck.Agent1.GetWindowCorrection \
        Virtual-0 Virtual-1 konsole org.kde.konsole | grep -q '"factor":0.825'
}
await_result preference_ready
for cycle in 1 2 3; do
    step "adjusted_out_$cycle" 'w.frameGeometry={x:1560,y:100,width:w.width,height:w.height};' 'Virtual-1 660x495 mode=0'
    step "adjusted_back_$cycle" 'w.frameGeometry={x:200,y:120,width:w.width,height:w.height};' 'Virtual-0 800x600 mode=0'
done
step smaller 'w.frameGeometry={x:1560,y:100,width:w.width,height:w.height};' 'Virtual-1 660x495 mode=0'
step user_size 'w.frameGeometry={x:1500,y:40,width:1320,height:880};' 'Virtual-1 1320x880 mode=0'
step capped 'w.frameGeometry={x:50,y:35,width:w.width,height:w.height};' 'Virtual-0 1440x960 mode=0'
step uncapped 'w.frameGeometry={x:1530,y:30,width:w.width,height:w.height};' 'Virtual-1 1320x880 mode=0'
SESSION
