#!/usr/bin/env bash
# The one launcher: the title with the measured-best switches, and simple verbs.
#
#   tools/victory.sh start [options]     launch (on the newest streamed screen)
#   tools/victory.sh stop                close the title the way its window's X would
#   tools/victory.sh restart [options]   stop, then start
#   tools/victory.sh status              what is running, on which screen, last log
#   tools/victory.sh prepare             make the pipelines once (first install)
#   tools/victory.sh bench [--best]      the reproducible headless benchmark
#
# Options for start/restart:
#   --res 1920x1080        output / window resolution (default 1920x1080)
#   --preset 720p|1080p|1440p|4k      shortcut for --res
#   --scale 1.0            render scale (default 1.0 = native 1080p scene)
#   --scale-preset native|quality|balanced|performance
#   --no-fg                frame generation off (default: on, F7 toggles in game)
#   --no-async             the generator on the game queue instead of async compute
#   --no-pad               no real pad (VICTORY_ONE_PAD=0); a pad is expected by default
#   --output NAME          force a Sway output (default: newest HEADLESS-N>=2, else HEADLESS-1)
#   --foreground           run in this process instead of detaching (a Punktfunk library
#                          launch does: the host tracks the game and ends it with the session)
#   --                        everything after is passed to run.sh unchanged
#
# Everything else (paths, Proton, caches) comes from run.conf / env.sh.
set -uo pipefail

root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
runtime=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
logdir="$root/local/run"
mkdir -p "$logdir"

# The Sway session this title runs in.
if [ -z "${SWAYSOCK:-}" ]; then
    SWAYSOCK=$(ls -t "$runtime"/sway-ipc.*.sock 2>/dev/null | head -n1 || true)
    export SWAYSOCK
fi
if [ -z "${DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.display" ]; then
    export DISPLAY=$(cat "$HOME/.local/share/victory/headless.display")
fi
if [ -z "${WAYLAND_DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.wayland" ]; then
    export WAYLAND_DISPLAY=$(cat "$HOME/.local/share/victory/headless.wayland")
fi

die() { echo "$*" >&2; exit 1; }

# The screen the stream is on: the newest Punktfunk virtual output, else the
# base output (the keep-on-stream service moves the window when one appears).
stream_output() {
    swaymsg -t get_outputs 2>/dev/null | python3 -c '
import json, re, sys
try:
    outs = [o["name"] for o in json.load(sys.stdin)
            if o.get("active") and re.fullmatch(r"HEADLESS-[2-9][0-9]*", o.get("name", ""))]
    print(sorted(outs, key=lambda n: int(n.split("-")[1]))[-1] if outs else "HEADLESS-1")
except Exception:
    print("HEADLESS-1")
'
}

game_window_pid() {
    swaymsg -t get_tree 2>/dev/null | python3 -c '
import json, sys
try:
    tree = json.load(sys.stdin)
except Exception:
    sys.exit(0)
out = []
def walk(n):
    if n.get("name") == "VIctory" and n.get("pid"):
        out.append(n["pid"])
    for c in n.get("nodes", []) + n.get("floating_nodes", []):
        walk(c)
walk(tree)
print(out[0] if out else "")
'
}

title_running() { pgrep -f 'victory\.exe run' >/dev/null 2>&1; }

cmd_status() {
    local pid out log
    pid=$(game_window_pid)
    out=$(stream_output)
    log="$logdir/last.log"
    echo "title:   $([ -n "$pid" ] && echo "running (pid $pid)" || echo "not running")"
    echo "screen:  $out"
    echo "log:     $log"
    if [ -r "$log" ]; then
        echo "last:"
        tail -3 "$log" | sed 's/^/  /'
    fi
}

cmd_stop() {
    local pid pids
    pid=$(game_window_pid)
    if [ -n "$pid" ]; then
        # The window's close request: the title suspends its queues and exits as
        # its own quit would (there is no Quit row in this build's pause menu).
        swaymsg -t command "[pid=$pid] kill" >/dev/null 2>&1 || true
        for _ in $(seq 1 20); do
            title_running || { echo "stopped"; return 0; }
            sleep 0.5
        done
        echo "the window did not close in 10 s; ending the runtime" >&2
    fi
    # No window: a stream's screen may already be gone, and the suspended title
    # with it has no window of ours. End the runtime process itself, so a
    # session-end hook (or an operator stop) does not leave it behind.
    pids=$(pgrep -f 'victory\.exe run' 2>/dev/null || true)
    if [ -z "$pids" ]; then
        echo "the title is not running"
        return 0
    fi
    kill -TERM $pids 2>/dev/null || true
    for _ in $(seq 1 20); do
        pgrep -f 'victory\.exe run' >/dev/null 2>&1 || { echo "stopped"; return 0; }
        sleep 0.5
    done
    kill -KILL $pids 2>/dev/null || true
    echo "stopped (forced)"
}

cmd_start() {
    local res=1920x1080 scale=1.0 fg=1 async=1 one_pad=1 output="" foreground=0
    local extra=()
    while [ $# -gt 0 ]; do
        case "$1" in
            --res) res=${2:?--res needs WxH}; shift 2 ;;
            --preset)
                case "${2:-}" in
                    720p) res=1280x720 ;;
                    1080p) res=1920x1080 ;;
                    1440p) res=2560x1440 ;;
                    4k) res=3840x2160 ;;
                    *) die "--preset: 720p, 1080p, 1440p or 4k" ;;
                esac
                shift 2 ;;
            --scale) scale=${2:?--scale needs a number}; shift 2 ;;
            --scale-preset)
                case "${2:-}" in
                    native) scale=1.0 ;;
                    quality) scale=0.85 ;;
                    balanced) scale=0.75 ;;
                    performance) scale=0.67 ;;
                    *) die "--scale-preset: native, quality, balanced or performance" ;;
                esac
                shift 2 ;;
            --no-fg) fg=0; shift ;;
            --no-async) async=0; shift ;;
            --pad) one_pad=1; shift ;;
            --no-pad) one_pad=0; shift ;;
            --output) output=${2:?--output needs a name}; shift 2 ;;
            --foreground) foreground=1; shift ;;
            --) shift; extra=("$@"); break ;;
            -h|--help) sed -n '2,30p' "$0"; return 0 ;;
            *) die "unknown option: $1 (try --help)" ;;
        esac
    done

    [ -n "$SWAYSOCK" ] || die "no Sway session (is the headless session running?)"
    title_running && die "the title is already running; use stop/restart"
    [ -n "$output" ] || output=$(stream_output)

    # Put keyboard focus on the streamed output so the new window opens there.
    swaymsg focus output "$output" >/dev/null 2>&1 || true

    local stamp log
    stamp=$(date +%Y%m%d-%H%M%S)
    log="$logdir/victory-$stamp.log"
    ln -sfn "$log" "$logdir/last.log"

    local env_args=(FFX_FG="$fg")
    local args=(
        play
        "VICTORY_OUTPUT=$res"
        "VICTORY_FULLSCREEN=1"
        "VICTORY_FULLSCREEN_RES=$res"
        "VICTORY_RENDER_SCALE=$scale"
        VICTORY_CP_SHARE_ROOTS=1
        VICTORY_CP_JOIN_SUBMITS=1
        VICTORY_BIND_FILTER=1
        VICTORY_BORROW_RECORDING=1
        VICTORY_BVH_EAGER=1
        VICTORY_HOIST_LOADS=1
        VICTORY_LATE_MOST=512
    )
    [ "$fg" = 1 ] && [ "$async" = 1 ] && args+=(VICTORY_FG_ASYNC=1)
    # Frame generation's guard is on; the headroom gate stays off (the GPU
    # cannot hold 30 fps base in the heavy scenes, and the user wants FG on).
    [ "$fg" = 1 ] && args+=(VICTORY_FG_MIN_BASE_FPS=0)
    [ "$one_pad" = 1 ] && args+=(VICTORY_ONE_PAD=1)
    [ "$foreground" = 1 ] && args+=(VICTORY_NO_SYSTEMD=1)

    echo "screen:  $output"
    echo "mode:    ${res} @ render scale ${scale}, frame generation $([ "$fg" = 1 ] && echo on || echo off)"
    echo "log:     $log"
    if [ "$foreground" = 1 ]; then
        # A Punktfunk library launch: stay the host's child, so the host sees the
        # game run and end (the launch command must not detach).
        echo "running in the foreground; the host tracks this process"
        exec env "${env_args[@]}" "$root/run.sh" "${args[@]}" "${extra[@]}"
    fi
    setsid nohup env "${env_args[@]}" "$root/run.sh" "${args[@]}" "${extra[@]}" >"$log" 2>&1 </dev/null &
    echo "started"
}

cmd_prepare() {
    exec "$root/tools/prepare-pipelines.sh"
}

cmd_bench() {
    exec python3 "$root/tools/bench-headless.py" "$@"
}

verb=${1:-status}
[ $# -gt 0 ] && shift
case "$verb" in
    start) cmd_start "$@" ;;
    stop) cmd_stop ;;
    restart) cmd_stop && cmd_start "$@" ;;
    status) cmd_status ;;
    prepare) cmd_prepare ;;
    bench) cmd_bench "$@" ;;
    -h|--help|help) sed -n '2,32p' "$0" ;;
    *) die "unknown verb: $verb (start, stop, restart, status, prepare, bench)" ;;
esac
