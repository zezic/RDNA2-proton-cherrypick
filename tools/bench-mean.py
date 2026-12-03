#!/usr/bin/env python3
"""The mean, tail and counters of one or more bench runs.

Reads ``local/benchmarks/<tag>.start`` and ``<tag>-frametime.csv`` (the
files ``tools/bench-headless.py`` writes) and prints a Markdown row per tag
over the seconds after the start the run recorded.

Usage:
  tools/bench-mean.py [--seconds 40] [--draws] tag [tag ...]

``--seconds`` is the recording length (``--dur`` of the bench); ``--draws``
prints the per-frame draw count and the fps at the run's own draw count
(fps * mean_draws / 1000, the draw-normalized figure) instead of the plain
mean, for a scene whose geometry drifted.
"""

from __future__ import annotations

import argparse
import csv
import statistics
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BENCH = ROOT / "local" / "benchmarks"


def mean_of(values: list[float]) -> float | None:
    return statistics.mean(values) if values else None


def row(tag: str, seconds: int) -> dict[str, float] | None:
    try:
        start = int((BENCH / f"{tag}.start").read_text())
        lines = (BENCH / f"{tag}-frametime.csv").read_text().splitlines()
    except OSError:
        return None
    frames = [r for r in csv.DictReader(line for line in lines if not line.startswith("#"))]
    window = [
        r
        for r in frames
        if start <= int(r["t_ms"]) <= start + seconds * 1000
    ]
    if not window:
        return None
    times = [float(r["ms_per_frame"]) for r in window]
    out = {
        "n": float(len(times)),
        "fps": 1000.0 / statistics.mean(times),
        "ms": statistics.mean(times),
        "p90": sorted(times)[int(len(times) * 0.9)],
        "max": max(times),
    }
    for key in ("cpu_prepare_ms", "gpu_wait_ms", "gpu_ms", "copy_ms", "draws"):
        values = [
            float(r[key]) for r in window if r.get(key) not in (None, "")
        ]
        out[key] = statistics.mean(values) if values else 0.0
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--seconds", type=int, default=40)
    parser.add_argument("--draws", action="store_true")
    parser.add_argument("tags", nargs="+")
    args = parser.parse_args()

    if args.draws:
        print("| tag | fps | ms | p90 | max | draws | fps/draw | prep ms | gpu_wait ms |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    else:
        print("| tag | frames | fps | ms | p90 | max | draws | prep ms | gpu_wait ms |")
        print("|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for tag in args.tags:
        out = row(tag, args.seconds)
        if out is None:
            print(f"| `{tag}` | — | — | — | — | — | — | — | — |")
            continue
        if args.draws:
            per_draw = out["fps"] * out["draws"] / 1000.0
            print(
                f"| `{tag}` | {out['fps']:.2f} | {out['ms']:.2f} | {out['p90']:.1f} |"
                f" {out['max']:.1f} | {out['draws']:.0f} | {per_draw:.5f} |"
                f" {out['cpu_prepare_ms']:.2f} | {out['gpu_wait_ms']:.2f} |"
            )
        else:
            print(
                f"| `{tag}` | {out['n']:.0f} | {out['fps']:.2f} | {out['ms']:.2f} |"
                f" {out['p90']:.1f} | {out['max']:.1f} | {out['draws']:.0f} |"
                f" {out['cpu_prepare_ms']:.2f} | {out['gpu_wait_ms']:.2f} |"
            )
    return 0


if __name__ == "__main__":
    sys.exit(main())
