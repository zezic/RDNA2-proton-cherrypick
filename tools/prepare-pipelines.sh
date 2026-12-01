#!/usr/bin/env bash
# First install: record the pipelines the title creates only in the world.
#
# Issue #65: a fresh cache prepares 2,743 of the title's 94,215 pipelines;
# 1,822 more are made at first use in the world, behind nearly all first-play
# hitches. This runs a VICTORY_PREPARE=1 session through the menu and into
# gameplay (VICTORY_PREPARE_QUIET), then leaves the cache ready for the next
# real play. The next play's warm step makes the recorded ones before opening.
#
#   ./tools/prepare-pipelines.sh
#   RENDER_SCALE=0.67 ./tools/prepare-pipelines.sh
#
# It uses the headless Sway session and the same input walk as
# tools/bench-headless.py. No Punktfunk client is needed.
set -euo pipefail

root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
scale=${RENDER_SCALE:-0.85}
dur=${DUR:-120}

exec "$root/tools/bench-headless.py" \
    --tag prepare \
    --prepare \
    --best \
    --scale "$scale" \
    --dur "$dur" \
    --wait-gameplay 900 \
    "$@"
