#!/usr/bin/env bash
# Keep the running title's window on the Punktfunk streamed output.
#
# Punktfunk creates a virtual output per device (HEADLESS-N, N >= 2) and keeps
# it while "After a device disconnects" says so. A window that was on a screen
# that went away (or that opened before the screen existed) stays on the base
# output (HEADLESS-1), and a reconnecting client sees an empty workspace. This
# moves such a window onto the streamed output and fullscreens it there.
#
# It does nothing when the title already is on the streamed output, when no
# streamed output exists, or when the title is not running. Started by
# systemd --user (victory-keep-on-stream.service); also safe to run by hand.
set -uo pipefail

runtime=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
sleep_for=${KEEP_ON_STREAM_SLEEP:-2}

while :; do
    if [ -z "${SWAYSOCK:-}" ]; then
        SWAYSOCK=$(ls -t "$runtime"/sway-ipc.*.sock 2>/dev/null | head -n1 || true)
        export SWAYSOCK
    fi
    if [ -n "${SWAYSOCK:-}" ] && [ -S "${SWAYSOCK:-/nonexistent}" ]; then
        info=$(swaymsg -t get_outputs 2>/dev/null | python3 -c '
import json, re, sys
try:
    outs = [o["name"] for o in json.load(sys.stdin)
            if o.get("active") and re.fullmatch(r"HEADLESS-[2-9][0-9]*", o.get("name", ""))]
    print(sorted(outs, key=lambda n: int(n.split("-")[1]))[-1] if outs else "")
except Exception:
    print("")
' 2>/dev/null)
        if [ -n "$info" ]; then
            moved=$(swaymsg -t get_tree 2>/dev/null | python3 -c '
import json, sys
stream = sys.argv[1]
try:
    tree = json.load(sys.stdin)
except Exception:
    sys.exit(0)
out = []
def walk(node, output):
    # A window node carries no output of its own: it is the nearest ancestor
    # (workspace/container) that does.
    output = node.get("output") or output
    # An Xwayland window has a title and no app_id; any window titled VIctory counts.
    if node.get("name") == "VIctory" and node.get("pid"):
        out.append((node["pid"], output))
    for child in node.get("nodes", []) + node.get("floating_nodes", []):
        walk(child, output)
walk(tree, None)
for pid, output in out:
    if output != stream:
        print(pid)
' "$info" 2>/dev/null)
            for pid in $moved; do
                swaymsg "[pid=$pid] move to output $info" >/dev/null 2>&1 || continue
                swaymsg "[pid=$pid] fullscreen enable" >/dev/null 2>&1 || true
                swaymsg focus output "$info" >/dev/null 2>&1 || true
                echo "moved the title (pid $pid) to $info"
            done
        fi
    fi
    sleep "$sleep_for"
done
