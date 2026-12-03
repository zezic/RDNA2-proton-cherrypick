#!/usr/bin/env python3
"""Measure the order in which presents reach the display.

`VICTORY_FG_MARK=1` draws the present number (scrambled) into every back buffer
as a 6x4 barcode of 16 px patches, top right, and greys the same area of the
HUD-less copy so frame generation's UI extraction always takes the bar from the
real frame (crates/victory-gpu/src/mark.rs). This tool captures just that
96x64 region with `grim` at the compositor's own rate and decodes it, printing
every image whose number is lower than one already shown: an older present's
image put on screen after a newer one.

    tools/fg-mark.py                     capture 20 s from the streamed output
    tools/fg-mark.py --seconds 30
    tools/fg-mark.py --output HEADLESS-44
    tools/fg-mark.py --decode shot.ppm   decode a capture made earlier
    tools/fg-mark.py --capture-only shot.ppm --seconds 20

The region is in output coordinates: the marker is at (1816, 8) on a 1920x1080
output, and grim's -g is in the whole layout, so the output's x offset is
added. Requires Sway (wlr-screencopy), grim and the title running with
VICTORY_FG_MARK=1.
"""
import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

import numpy as np

MULTIPLIER = 0x3779B1
INVERSE = 0x8B2F51
MASK = (1 << 24) - 1
COLUMNS, ROWS, PATCH = 6, 4, 16
WIDTH, HEIGHT = PATCH * COLUMNS, PATCH * ROWS
MARGIN = 8


def sway_outputs():
    try:
        sway = subprocess.run(["swaymsg", "-t", "get_outputs"], capture_output=True, text=True, timeout=5)
        return json.loads(sway.stdout)
    except (OSError, ValueError, subprocess.SubprocessError):
        return []


def streamed_output(rows):
    import re

    names = [o["name"] for o in rows
             if o.get("active", True) and re.fullmatch(r"HEADLESS-[2-9][0-9]*", o.get("name", ""))]
    return sorted(names, key=lambda n: int(n.split("-")[1]))[-1] if names else "HEADLESS-1"


def region(rows, name):
    for o in rows:
        if o["name"] == name:
            rect = o["rect"]
            # grim -g reads layout coordinates; the output may not be at 0,0.
            x = rect["x"] + rect["width"] - WIDTH - MARGIN
            return f"{x},{rect['y'] + MARGIN} {WIDTH}x{HEIGHT}"
    raise SystemExit(f"no output named {name} (see swaymsg -t get_outputs)")


def capture(path, seconds, output):
    rows = sway_outputs()
    if not rows:
        raise SystemExit("no Sway session (SWAYSOCK?); nothing to capture")
    name = output or streamed_output(rows)
    where = region(rows, name)
    print(f"capturing {where} on {name} for {seconds} s", flush=True)
    import time

    grabbed = 0
    with open(path, "wb") as out:
        start = time.monotonic()
        while time.monotonic() - start < seconds:
            grabbed += subprocess.run(
                ["grim", "-g", where, "-t", "ppm", "-"], stdout=out, stderr=subprocess.DEVNULL
            ).returncode == 0
    print(f"{grabbed} grabs in {seconds} s -> {path}")
    return path


def frames(path):
    data = Path(path).read_bytes()
    at = 0
    while True:
        start = data.find(b"P6\n", at)
        if start < 0:
            return
        fields, pos = [], start + 3
        while len(fields) < 3:
            end = data.find(b"\n", pos)
            if end < 0:
                return
            fields.extend(data[pos:end].split())
            pos = end + 1
        w, h, maxval = (int(x) for x in fields[:3])
        if maxval != 255:
            raise SystemExit(f"{path}: unsupported maxval {maxval}")
        size = w * h * 3
        if pos + size > len(data):
            return
        yield w, h, data[pos:pos + size]
        at = pos + size


def split(tagged):
    """A decoded pattern is `(present << 2) | back buffer index`."""
    return tagged >> 2, tagged & 3


def decode(w, h, raw):
    img = np.frombuffer(raw, dtype=np.uint8).reshape(h, w, 3)[:, :, 1]
    value = 0
    for i in range(COLUMNS * ROWS):
        col, row = i % COLUMNS, i // COLUMNS
        cx = int((col * PATCH + PATCH // 2) * w / WIDTH)
        cy = int((row * PATCH + PATCH // 2) * h / HEIGHT)
        mean = img[cy - 3:cy + 4, cx - 3:cx + 4].mean()
        if mean > 96:
            value |= 1 << i
    return (value * INVERSE) & MASK


def report(path):
    numbers = [split(decode(w, h, raw)) for w, h, raw in frames(path)]
    if not numbers:
        raise SystemExit(f"{path}: no frames")
    runs = []
    for n in numbers:
        if runs and runs[-1][0] == n:
            runs[-1][1] += 1
        else:
            runs.append([n, 1])
    back = [(runs[i - 1][0], runs[i][0], runs[i][1]) for i in range(1, len(runs)) if runs[i][0][0] < runs[i - 1][0][0]]
    show = lambda n: f"{n[0]}@{n[1]}"
    print(f"{path}: {len(numbers)} grabs, {len(runs)} images shown")
    print(f"  run lengths: median {int(np.median([k for _, k in runs]))}, max {max(k for _, k in runs)}")
    print(f"  step backs (an older present shown after a newer one): {len(back)}")
    for was, now, held in back[:40]:
        print(f"    {show(was)} -> {show(now)} (held {held} grabs)")
    return len(back)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--seconds", type=float, default=20.0)
    p.add_argument("--output", help="Sway output name (default: newest HEADLESS-N, N>=2)")
    p.add_argument("--patch", type=int, default=16, help="barcode patch size in captured pixels (16 at 1920x1080; 8 when the stream is half the title's output)")
    p.add_argument("--margin", type=int, default=8, help="barcode margin in captured pixels (8 at 1920x1080; 4 when the stream is half)")
    p.add_argument("--capture-only", metavar="FILE", help="write the capture and do not decode it")
    p.add_argument("--decode", metavar="FILE", help="decode an existing capture")
    args = p.parse_args()

    global PATCH, WIDTH, HEIGHT, MARGIN
    PATCH = args.patch
    MARGIN = args.margin
    WIDTH = PATCH * COLUMNS
    HEIGHT = PATCH * ROWS

    if args.decode:
        report(args.decode)
        return
    path = args.capture_only or "/tmp/opencode/fg-mark.ppm"
    os.makedirs(os.path.dirname(path), exist_ok=True)
    capture(path, args.seconds, args.output)
    if not args.capture_only:
        report(path)


if __name__ == "__main__":
    main()
