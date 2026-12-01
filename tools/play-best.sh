#!/usr/bin/env bash
# Launch the title with the settings measured as best on this machine.
#
#   ./tools/play-best.sh                 # 0.85 scale, 1920x1080
#   RENDER_SCALE=0.67 ./tools/play-best.sh
#   ./tools/play-best.sh VICTORY_DEBUG_HUD=1
#
# It is the normal `run.sh play` plus:
#   - CP root sharing / joined submits / bind filter,
#   - host lists borrowed while recording (memory),
#   - BVH pages placed eagerly (RT),
#   - loop-invariant loads hoisted in the translated shaders.
#
# VICTORY_HOIST_LOADS changes the shader cache key. On a fresh local/cache
# the first run rebuilds the pipelines (91k here, several minutes). Run
# tools/prepare-pipelines.sh once after a fresh cache to avoid first-play
# pipeline hitches.
set -euo pipefail

root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
scale=${RENDER_SCALE:-0.85}
out=${OUTPUT:-1920x1080}
console=${CONSOLE:-series-x}
export CONSOLE

# The headless helper writes these; a normal session already has them.
if [ -z "${DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.display" ]; then
    export DISPLAY=$(cat "$HOME/.local/share/victory/headless.display")
fi
if [ -z "${WAYLAND_DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.wayland" ]; then
    export WAYLAND_DISPLAY=$(cat "$HOME/.local/share/victory/headless.wayland")
fi

args=(
    play
    VICTORY_ONE_PAD=1
    VICTORY_FULLSCREEN=1
    "VICTORY_FULLSCREEN_RES=$out"
    "VICTORY_OUTPUT=$out"
    "VICTORY_RENDER_SCALE=$scale"
    VICTORY_CP_SHARE_ROOTS=1
    VICTORY_CP_JOIN_SUBMITS=1
    VICTORY_BIND_FILTER=1
    VICTORY_BORROW_RECORDING=1
    VICTORY_BVH_EAGER=1
    VICTORY_HOIST_LOADS=1
)
exec "$root/run.sh" "${args[@]}" "$@"
