#!/usr/bin/env python3
"""Reproducible headless run of the title, for measuring frame times.

The game is launched on the Sway headless output (no Punktfunk client is
needed), the account picker and the main menu are walked with synthetic X11
keys, and either the scripted intro cutscene or the first driving stretch is
recorded from the runtime's own ``VICTORY_FRAMETIME_DUMP`` CSV.

Examples::

    ./tools/bench-headless.py --tag baseline --scale 0.85 --drive --dur 45
    ./tools/bench-headless.py --tag cut --cutscene --dur 40
    ./tools/bench-headless.py --tag tuned --drive --dur 45 \
        --extra 'VICTORY_CP_SHARE_ROOTS=1 VICTORY_CP_JOIN_SUBMITS=1'
    ./tools/bench-headless.py --tag built --exe ../target/x86_64-pc-windows-msvc/release/victory.exe --drive

Requires: Sway with Xwayland (the usual headless session), ImageMagick's
``grim``, X11 and XTest development files (``X11/extensions/XTest.h``,
``libXtst``).  ``tools/xtest.c`` is compiled beside this script on first use.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LOCAL = ROOT / "local"
OUT = LOCAL / "benchmarks"
XTEST_SRC = Path(__file__).resolve().parent / "xtest.c"


def first_line(path: Path) -> str:
    try:
        return path.read_text().strip()
    except OSError:
        return ""


def environment() -> dict:
    env = dict(os.environ)
    env["XDG_RUNTIME_DIR"] = env.get("XDG_RUNTIME_DIR", f"/run/user/{os.getuid()}")
    if "SWAYSOCK" not in env:
        socks = sorted(
            Path(env["XDG_RUNTIME_DIR"]).glob("sway-ipc.*.sock"),
            key=lambda p: p.stat().st_mtime,
            reverse=True,
        )
        if socks:
            env["SWAYSOCK"] = str(socks[0])
    env.setdefault("WAYLAND_DISPLAY", "wayland-1")
    if "DISPLAY" not in env:
        env["DISPLAY"] = first_line(Path.home() / ".local/share/victory/headless.display") or ":0"
    return env


ENV = environment()


def run(cmd: str, **kw) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, shell=True, env=ENV, capture_output=True, text=True, **kw)


def xtest_path() -> Path:
    OUT.mkdir(parents=True, exist_ok=True)
    exe = OUT / "xtest"
    if not exe.exists() or XTEST_SRC.stat().st_mtime > exe.stat().st_mtime:
        built = run(f"cc -O2 -o {exe} {XTEST_SRC} -lX11 -lXtst")
        if built.returncode != 0:
            sys.exit(f"cannot build {XTEST_SRC}:\n{built.stderr}")
    return exe


def xtest(*args: str) -> None:
    run(" ".join([str(xtest_path()), *args]))


def game_output() -> str:
    """The Sway output the title's window is on (BENCH_OUTPUT forces one)."""
    forced = ENV.get("BENCH_OUTPUT")
    if forced:
        return forced
    try:
        import json
        tree = json.loads(run("swaymsg -t get_tree").stdout)
    except Exception:
        return "HEADLESS-1"
    found: list[str] = []

    def walk(node: dict, output: str | None = None) -> None:
        output = node.get("output") or output
        if node.get("name") == "VIctory" and output:
            found.append(output)
        for child in node.get("nodes", []) + node.get("floating_nodes", []):
            walk(child, output)

    walk(tree)
    return found[-1] if found else "HEADLESS-1"


def shot(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    run(f"grim -o {game_output()} {path}")
    try:
        ok = path.stat().st_size > 0
    except OSError:
        ok = False
    if not ok:
        # A Punktfunk gamescope session has the title as the focused X window
        # and no Sway output of its own: grab that window instead.
        out = run("xprop -root GAMESCOPE_FOCUSED_WINDOW").stdout
        m = re.search(r"=\s*(\d+)", out)
        if m:
            run(f"import -display {ENV.get('DISPLAY', ':0')} -window 0x{int(m.group(1)):x} {path}")
    return path


def rgp_capture(trigger: Path, before: set[Path], timeout: int = 120) -> Path | None:
    """Touches the RADV trigger and waits for the new .rgp file."""
    trigger.parent.mkdir(parents=True, exist_ok=True)
    trigger.touch()
    print(f"RGP: trigger {trigger} touched; waiting for the trace", flush=True)
    end = time.time() + timeout
    while time.time() < end:
        new = [p for p in trigger.parent.glob("*.rgp") if p not in before]
        if new:
            newest = max(new, key=lambda p: p.stat().st_mtime)
            print(f"RGP: capture {newest}", flush=True)
            return newest
        time.sleep(2)
    print("RGP: no .rgp file appeared", flush=True)
    return None


def minimap(path: Path) -> bool:
    """Whether the lower-left corner shows the in-game minimap."""
    try:
        import numpy as np
        from PIL import Image
    except ImportError:
        return False
    try:
        im = np.asarray(Image.open(path).convert("RGB")).astype(float)
    except OSError:
        return False
    crop = im[900:1040, 30:335]
    mean = crop.mean(axis=(0, 1))
    # Map water: blue dominant, clearly brighter in blue than red. The
    # Punktfunk gamescope capture is a little less saturated than the Sway
    # one was (21-22 in blue over red on gameplay, 14 on the map).
    return bool(mean[2] > 100 and mean[2] - mean[0] > 15 and mean[2] > mean[1])


def last_stats(log: Path) -> dict:
    try:
        with open(log, "rb") as f:
            f.seek(0, 2)
            size = f.tell()
            f.seek(max(0, size - 4_000_000))
            data = f.read().decode("utf-8", "replace")
    except OSError:
        return {}
    rows = [line for line in data.splitlines() if "stats: frame fps=" in line]
    if not rows:
        return {}
    out: dict[str, float] = {}
    for key, value in re.findall(r"(\w+)=([0-9.]+)", rows[-1]):
        try:
            out[key] = float(value)
        except ValueError:
            pass
    return out


def stop_game(wait: int = 25) -> None:
    for unit in run("systemctl --user list-units 'um-*' --all --no-legend").stdout.split("\n"):
        if unit.strip():
            run(f"systemctl --user stop {unit.split()[0]}")
    for _ in range(wait):
        if run("pgrep -f '[v]ictory.*\\.exe run'").returncode != 0:
            break
        time.sleep(1)
    run("pkill -f '[v]ictory.*\\.exe run'")
    # A title that does not take the term (Wine can hold it) must not keep
    # the next run from starting.
    time.sleep(2)
    run("pkill -KILL -f '[v]ictory.*\\.exe run'")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--tag", required=True, help="name of this run's files")
    ap.add_argument("--scale", default="0.85", help="render scale (0.5 to 1.0)")
    ap.add_argument("--output", default="1920x1080", help="output size (1920x1080 or 2560x1440)")
    ap.add_argument("--dur", type=int, default=40, help="seconds to record")
    ap.add_argument("--settle", type=int, default=5, help="seconds after the scene begins")
    ap.add_argument("--drive", action="store_true", help="hold the accelerator while recording")
    ap.add_argument("--pulse", action="store_true", help="alternate the accelerator on/off")
    ap.add_argument("--cutscene", action="store_true", help="record the scripted intro cutscene")
    ap.add_argument("--prepare", action="store_true", help="record all title pipelines through the world, then exit")
    ap.add_argument("--prepare-quiet", type=int, default=120, help="seconds of no new pipelines before a prepare run ends")
    ap.add_argument("--best", action="store_true", help="add the tuned switches measured on this machine")
    ap.add_argument("--extra", default="", help="more VAR=value arguments")
    ap.add_argument("--exe", default="", help="victory.exe to run (default: the built one)")
    ap.add_argument("--wait-gameplay", type=int, default=360)
    ap.add_argument("--wait-start", type=int, default=180, help="seconds to wait for the account picker/menu (a cold warm can take much longer)")
    ap.add_argument("--no-stop", action="store_true")
    ap.add_argument("--strict-map", action="store_true", help="fail if the minimap is never recognised")
    ap.add_argument("--rgp", action="store_true", help="capture one RADV/RGP trace at the heavy scene")
    args = ap.parse_args()

    OUT.mkdir(parents=True, exist_ok=True)
    log = OUT / f"{args.tag}.log"
    csv = LOCAL / "cache" / "frametime.csv"
    if csv.exists():
        csv.unlink()
    if not args.no_stop:
        stop_game()

    env = dict(ENV)
    rgp_trigger = Path("/tmp/victory-rgp-trigger")
    rgp_before: set[Path] = set()
    if args.rgp:
        rgp_before = set(Path("/tmp").glob("*.rgp"))
        if rgp_trigger.exists():
            rgp_trigger.unlink()
        env["MESA_VK_TRACE"] = "rgp"
        env["MESA_VK_TRACE_TRIGGER"] = str(rgp_trigger)
        env.setdefault("RADV_THREAD_TRACE_BUFFER_SIZE", str(64 << 20))
    if args.exe:
        env["EXE"] = str(Path(args.exe).resolve())
    extra = args.extra
    if args.best:
        extra += (
            " VICTORY_CP_SHARE_ROOTS=1 VICTORY_CP_JOIN_SUBMITS=1"
            " VICTORY_BIND_FILTER=1 VICTORY_BORROW_RECORDING=1"
            " VICTORY_BVH_EAGER=1 VICTORY_HOIST_LOADS=1"
        )
    if args.prepare:
        extra += f" VICTORY_PREPARE=1 VICTORY_PREPARE_QUIET={args.prepare_quiet}"
    cmd = (
        f"cd {ROOT} && ./run.sh play VICTORY_ONE_PAD=1 VICTORY_FULLSCREEN=1 "
        f"VICTORY_FULLSCREEN_RES={args.output} VICTORY_OUTPUT={args.output} "
        f"VICTORY_RENDER_SCALE={args.scale} VICTORY_FRAMETIME_DUMP=1 "
        f"VICTORY_DEBUG_HUD=1 {extra} > {log} 2>&1"
    )
    print(f"launch: tag={args.tag} scale={args.scale} output={args.output} exe={env.get('EXE', 'built')}", flush=True)
    proc = subprocess.Popen(["bash", "-lc", cmd], env=env, start_new_session=True)

    t0 = time.time()
    # 1. The title reaches its account picker or menu at 100 fps and few draws.
    while time.time() - t0 < args.wait_start:
        s = last_stats(log)
        # The account picker runs at the title's 60 Hz in the Punktfunk
        # session (100 fps on the old Sway output); accept either, and the
        # 4-draw picker as well as the 8-49-draw main menu.
        if s.get("fps", 0) > 50 and s.get("draws", 999) < 50:
            break
        time.sleep(2)
    time.sleep(4)
    # Space is the title's INPUT_CONTEXT_A/FRONTEND_ACCEPT; Enter is accepted
    # by the frontend but not by the account picker's player tile.
    xtest("key", "Down", "80", "sleep", "200", "key", "space", "80")
    time.sleep(25)
    xtest("key", "space", "80")
    time.sleep(6)

    # 2. Wait for the cutscene or the first heavy scene.
    cut = None
    while time.time() - t0 < args.wait_gameplay:
        if last_stats(log).get("draws", 0) > 300:
            cut = time.time()
            break
        time.sleep(3)
    if not cut:
        shot(OUT / f"{args.tag}-fail.png")
        print("no cutscene or game after", args.wait_gameplay, "s", flush=True)
        if not args.no_stop:
            stop_game()
        return 2

    if args.cutscene:
        print("recording the intro cutscene", flush=True)
        if args.rgp:
            rgp_capture(rgp_trigger, rgp_before)
            if not args.no_stop:
                stop_game()
            return 0
    else:
        # Hold space in bursts to skip the intro cutscene, until the minimap.
        print("skipping the cutscene", flush=True)
        for i in range(30):
            if minimap(shot(OUT / f"{args.tag}-s{i}.png")):
                break
            # The map heuristic is water-specific; a dry area is still the
            # world. Twelve bursts of Space have skipped the intro even where
            # the LOD is high and the fade-in takes longer than four.
            if i >= 12 and last_stats(log).get("draws", 0) > 300:
                break
            xtest("keydown", "space", "sleep", "1800", "keyup", "space")
            time.sleep(4)
        else:
            shot(OUT / f"{args.tag}-fail.png")
            print("the minimap was never seen; recording the current scene", flush=True)
            if args.strict_map:
                if not args.no_stop:
                    stop_game()
                return 2

    if args.rgp:
        rgp_capture(rgp_trigger, rgp_before)
        if not args.no_stop:
            stop_game()
        return 0

    if args.prepare:
        print("preparing: playing to create the title's pipelines", flush=True)
        xtest("keydown", "w")
        time.sleep(max(120, args.dur))
        xtest("keyup", "w")
        print("waiting for the prepare run to end...", flush=True)
        try:
            proc.wait(timeout=args.prepare_quiet + 300)
        except subprocess.TimeoutExpired:
            print("the prepare run did not end; stopping it", flush=True)
            stop_game()
        print("prepare run ended; warm the cache before the next play", flush=True)
        return 0

    shot(OUT / f"{args.tag}-play0.png")
    time.sleep(args.settle)
    start_ms = int(time.time() * 1000)
    (OUT / f"{args.tag}.start").write_text(str(start_ms))

    moving = False
    if args.drive:
        xtest("keydown", "w")
        moving = True
    end = time.time() + args.dur
    i = 0
    while time.time() < end:
        time.sleep(5)
        i += 1
        if args.pulse:
            moving = not moving
            xtest("keydown" if moving else "keyup", "w")
        shot(OUT / f"{args.tag}-p{i}.png")
        s = last_stats(log)
        print(
            f"  {args.tag} t={int(time.time() - t0)}s "
            f"fps={s.get('fps', 0):.1f} draws={s.get('draws', 0):.0f}",
            flush=True,
        )
    if moving:
        xtest("keyup", "w")
    shot(OUT / f"{args.tag}-end.png")

    if csv.exists():
        dest = OUT / f"{args.tag}-frametime.csv"
        shutil.copyfile(csv, dest)
        print(f"csv -> {dest}", flush=True)
    else:
        print("no frametime csv: was VICTORY_FRAMETIME_DUMP=1 passed?", flush=True)
    if proc.poll() is None:
        print(f"game still running (pid {proc.pid}); stop it when done", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
