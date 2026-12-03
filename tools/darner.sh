#!/usr/bin/env bash
# The Darner launcher: the same title through the Darner runtime, as a game of
# its own in Punktfunk's library, beside GTA VI (Victory).
#
#   tools/darner.sh start [--foreground] [--res 1440] [--scale 1.0] [--log info]
#   tools/darner.sh stop
#   tools/darner.sh restart [options]
#   tools/darner.sh status
#
# A Punktfunk library launch runs `start --foreground`: the host tracks this
# process and ends it with the session. Wine must have an X display:
# DARNER_FULLSCREEN=1 asks Wine for the Punktfunk gamescope Xwayland on :0;
# without DISPLAY, Wine's CreateWindowExA fails with ERROR_INVALID_WINDOW_HANDLE
# and the title stops at its display-init breakpoint (+0x19f4f58).
set -uo pipefail

root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
runtime=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
DARNER=${DARNER_EXE:-$root/local/darner/darner.exe}
DH=${DARNER_DATA_ROOT:-/home/zezic/Work/GTA/darner-data}
run=$root/local/darner/run
mkdir -p "$run" "$DH/cache" "$DH/data"

[ -f "$root/run.conf" ] && source "$root/run.conf"
GAME=${GAME:?set GAME in run.conf}
# Darner is the Proton Experimental build: GE-Proton11-16 deadlocks in Wine's
# win32u Vulkan init before the title's first frame.
EXP=${DARNER_PROTON:-"$HOME/.local/share/Steam/steamapps/common/Proton - Experimental"}
[ -x "$EXP/files/bin/wine" ] || { echo "no Proton at $EXP (set DARNER_PROTON)" >&2; exit 1; }
export PROTON_DIR="$EXP" WINE_BIN="$EXP/files/bin/wine" WINESERVER_BIN="$EXP/files/bin/wineserver"
export WINE_LIB_DIR="$EXP/files/lib/x86_64-linux-gnu"
export LD_LIBRARY_PATH="$WINE_LIB_DIR${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export WINEPREFIX=${DARNER_PREFIX:-$root/local/prefix}
export WINEDEBUG=${WINEDEBUG:--all}
export WINEFSYNC=${WINEFSYNC:-1}
export GLIBC_TUNABLES=${GLIBC_TUNABLES:-glibc.pthread.rseq=0}
export WINEDLLOVERRIDES='mmdevapi=b;d3d12,d3d12core,dxgi=n;d3dcompiler_47=n,b;winemenubuilder.exe=d'

# The Punktfunk gamescope session on :0 (the streamed screen).
if [ -z "${DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.display" ]; then
    export DISPLAY=$(cat "$HOME/.local/share/victory/headless.display")
fi
export DISPLAY=${DISPLAY:-:0}
if [ -z "${WAYLAND_DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.wayland" ]; then
    export WAYLAND_DISPLAY=$(cat "$HOME/.local/share/victory/headless.wayland")
fi
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1}
if [ -z "${SWAYSOCK:-}" ]; then
    SWAYSOCK=$(ls -t "$runtime"/sway-ipc.*.sock 2>/dev/null | head -n1 || true)
    export SWAYSOCK
fi

# Darner's data, cache and game roots (Windows paths for the title).
win() { printf 'Z:%s' "${1//\//\\}"; }
export DARNER_HOME="$(win "$DH")"
export DARNER_CACHE_DIR="$(win "$DH/cache")"
export DARNER_DATA_DIR="$(win "$DH/data")"
export DARNER_GAME_DIR="$(win "$GAME")"
export DARNER_MENU_FILE="$(win "$DH/darner-settings.txt")"
export VKD3D_SHADER_CACHE_PATH="$DH/vkd3d-cache"
export MESA_SHADER_CACHE_DIR="$DH/mesa-cache"
export DARNER_MENU_PAD=${DARNER_MENU_PAD:-menu}
export DARNER_GAMEPAD_LOG=${DARNER_GAMEPAD_LOG:-1}
export DARNER_UPDATE_CHECK=0
export DARNER_LOG=${DARNER_LOG:-warn}
export VKD3D_DEBUG=${VKD3D_DEBUG:-none}
export DXVK_LOG_LEVEL=${DXVK_LOG_LEVEL:-error}
unset VICTORY_CP_SHARE_ROOTS VICTORY_CP_JOIN_SUBMITS VICTORY_BIND_FILTER VICTORY_BORROW_RECORDING \
      VICTORY_BVH_EAGER VICTORY_HOIST_LOADS VICTORY_LATE_MOST VICTORY_FULLSCREEN VICTORY_RENDER_SCALE \
      VICTORY_OUTPUT VICTORY_FULLSCREEN_RES VICTORY_ONE_PAD VICTORY_PAD_FOCUS VICTORY_NATIVE_INPUT \
      VICTORY_KEYBOARD_EVENTS VICTORY_NATIVE_KEYS VICTORY_MENU_FILE VICTORY_GAME_DIR VICTORY_CACHE_DIR \
      VICTORY_DATA_DIR VICTORY_BENCH_FILE VICTORY_PROFILE VICTORY_FRAMETIME_DUMP 2>/dev/null || true

die() { echo "$*" >&2; exit 1; }
title_running() { pgrep -f '[d]arner\.exe play' >/dev/null 2>&1; }

close_window() {
    [ -n "${SWAYSOCK:-}" ] || return 1
    local pid
    pid=$(swaymsg -t get_tree 2>/dev/null | python3 -c '
import json,sys
try: t=json.load(sys.stdin)
except Exception: sys.exit(0)
out=[]
def walk(n):
    if (n.get("name") or "").startswith("Americas | Darner") and n.get("pid"): out.append(n["pid"])
    for c in n.get("nodes",[])+n.get("floating_nodes",[]): walk(c)
walk(t); print(out[0] if out else "")
' 2>/dev/null) || return 1
    [ -n "$pid" ] || return 1
    swaymsg -t command "[pid=$pid] kill" >/dev/null 2>&1
}

cmd_stop() {
    if close_window; then
        for _ in $(seq 1 20); do title_running || { echo "stopped"; return 0; }; sleep 0.5; done
    fi
    local pids; pids=$(pgrep -f '[d]arner\.exe play' 2>/dev/null || true)
    [ -n "$pids" ] || { echo "the title is not running"; return 0; }
    kill -TERM $pids 2>/dev/null || true
    for _ in $(seq 1 20); do title_running || { echo "stopped"; return 0; }; sleep 0.5; done
    kill -KILL $pids 2>/dev/null || true
    echo "stopped (forced)"
}

cmd_status() {
    local pids log
    pids=$(pgrep -f '[d]arner\.exe play' 2>/dev/null || true)
    log="$run/last.log"
    echo "title:   $([ -n "$pids" ] && echo "running (pid ${pids//$'\n'/, })" || echo "not running")"
    echo "screen:  ${DISPLAY} (${WAYLAND_DISPLAY})"
    echo "log:     $log"
    [ -r "$log" ] && { echo "last:"; tail -3 "$log" | sed 's/^/  /'; }
}

cmd_start() {
    local foreground=0 res=1440 scale=""
    while [ $# -gt 0 ]; do
        case "$1" in
            --foreground) foreground=1; shift ;;
            --res) res=${2:?--res needs a number}; shift 2 ;;
            --scale) scale=${2:?--scale needs a number}; shift 2 ;;
            --log) export DARNER_LOG=${2:?--log needs a level}; shift 2 ;;
            *) die "unknown option: $1" ;;
        esac
    done
    [ -f "$DARNER" ] || die "no Darner at $DARNER (set DARNER_EXE)"
    title_running && die "the title is already running; use stop/restart"
    [ -n "${SWAYSOCK:-}" ] && swaymsg -t get_outputs >/dev/null 2>&1 && \
        swaymsg focus output "$(swaymsg -t get_outputs 2>/dev/null | python3 -c '
import json,re,sys
try: o=[x["name"] for x in json.load(sys.stdin) if x.get("active") and re.fullmatch(r"HEADLESS-[2-9][0-9]*",x.get("name",""))]
except Exception: o=[]
print(sorted(o,key=lambda n:int(n.split("-")[1]))[-1] if o else "HEADLESS-1")')" >/dev/null 2>&1 || true

    local stamp log; stamp=$(date +%Y%m%d-%H%M%S); log="$run/darner-$stamp.log"; ln -sfn "$log" "$run/last.log"
    local args=(play "$(win "$GAME/game_scarlett_master.exe")" --res "$res" --dlss off --no-framegen-ready --set DARNER_FULLSCREEN=1)
    [ -n "$scale" ] && args+=(--scale "$scale")
    echo "screen:  $DISPLAY (2560x1440 Punktfunk gamescope)"
    echo "title:   Darner $res, frame generation off, fullscreen"
    echo "log:     $log"
    if [ "$foreground" = 1 ]; then
        exec "$root/tools/play-wine.sh" "$DARNER" "${args[@]}"
    fi
    setsid nohup "$root/tools/play-wine.sh" "$DARNER" "${args[@]}" >"$log" 2>&1 </dev/null &
    echo "started"
}

verb=${1:-status}; [ $# -gt 0 ] && shift
case "$verb" in
    start) cmd_start "$@" ;;
    stop) cmd_stop ;;
    restart) cmd_stop; cmd_start "$@" ;;
    status) cmd_status ;;
    -h|--help|help) sed -n '2,18p' "$0" ;;
    *) die "unknown verb: $verb (start, stop, restart, status)" ;;
esac
