# Performance and stability notes (RDNA 2, headless 1080p)

This branch (`optimizations`) was profiled on the same machine as the
Punktfunk handoff: Ryzen 7 5700G, RX 6800 XT 16 GB, Fedora 42, patched Mesa
26.3.1 (RADV), GE-Proton11-15, headless Sway `HEADLESS-1` at 1920×1080. No
Punktfunk client was connected; the title renders straight to the headless
output. The stream encoder is therefore not part of these figures.

## Reproducing a run

`tools/bench-headless.py` starts the title, walks the account picker and the
main menu with synthetic X11 keys, skips the intro cutscene (or records it
on purpose), and copies the runtime's frametime CSV into
`local/benchmarks/<tag>-frametime.csv`.

```sh
# The first drive, with the accelerator held for 45 s after a 20 s settle.
./tools/bench-headless.py --tag baseline --scale 0.85 --drive --dur 45

# The scripted intro cutscene: identical shots in every run.
./tools/bench-headless.py --tag cut --cutscene --dur 40

# A build under test (the script otherwise uses target/.../release/victory.exe).
./tools/bench-headless.py --tag tuned --drive --dur 45 \
    --exe target/x86_64-pc-windows-msvc/release/victory.exe \
    --extra 'VICTORY_CP_SHARE_ROOTS=1 VICTORY_CP_JOIN_SUBMITS=1 VICTORY_BIND_FILTER=1'
```

The script expects the usual headless Sway session (`SWAYSOCK` is autodetected),
`grim`, and the X11/XTest headers (`tools/xtest.c` is compiled on first use).
`local/cache/frametime.csv` is the runtime dump; the per-second `frame_ms_max`
column is the frame that stalled in that second.

### First install: capture the pipelines the title only creates in the world

Issue #65: a fresh cache prepares 2,743 of the title's 94,215 pipelines; the
other 1,822 it uses are made at first use, behind nearly all first-play
hitches. The prepare mode now waits through the menu and into gameplay
(`VICTORY_PREPARE_QUIET`), so those pipelines are recorded too:

```sh
./tools/bench-headless.py --tag prepare --prepare --dur 120
./run.sh play ...          # warm --used makes the recorded ones before the game opens
```

On a fresh cache this created **95,006** pipelines; the next play loaded
**94,206 known pipelines and logged 0 first-use misses**.

## What limits the title

- **The card, not the CPU, in steady gameplay.** A diagnostics timeline of the
  boat intro showed 27.5 ms a frame *on the card*, 15.1 submissions a frame,
  and only 1.5 ms of CPU submission. At 0.85 scale (1632×918 → 1080p) the
  interior/boat scenes are ~26–32 fps. The GPU is ~96–99 % busy at 2415 MHz,
  ~168 W; the card is not power-limited, the workload is geometry/RT/effect
  heavy.
- **Lowering the render scale has a modest return.** 0.5 (960×540 → 1080p)
  raised the same first drive from ~29 to ~35 fps, not ~60: a large part of
  the GPU work is independent of the scene resolution (geometry, ray tracing,
  shadows, post). A 60 fps target is not reachable on this title at 1080p by
  render scale alone.
- **The big freezes were streaming stalls, not average frame time.** The worst
  frames in a 40 s cutscene were 150–425 ms. The diagnostics timeline pinned
  three causes:
  1. a write fault of the title waiting ~30 ms on a title mapping that held
     the guards lock while clearing a block-at-a-time bookkeeping range (a run
     of pages can cover hundreds of MB);
  2. the copy queue that uploads first textures ahead of the lists sitting
     behind the graphics queue for up to 70 ms, with a list waiting for it;
  3. a detiled texture page moved by the page mover while the host was
     reading it, making the refresh/copy and the next frame wait for each
     other.

## What changed here

`89c779c` (on this branch):

- `watch.rs`: `Bits::clear_range` clears whole words, and the title mapping /
  freeing / kernel-write paths use it for `absent`, `held`, `protected`,
  `clean`, `aliased`, `foreign` and the published/protected sets. A large
  mapping no longer holds the guards lock for tens of ms.
- `texture/ahead.rs`: the ahead-upload copy queue is created with
  `Priority: 100` so its small first-frame uploads are not stuck behind a
  busy graphics queue.
- `um/residency.rs` (+ `texture.rs`): ported `keep_in_ram` from
  `giritsu/VIctory-xmem` `d44116d`. A host read of streamed texture memory
  marks the pages it read and keeps the page mover off them for 20 s
  (`HOST_READ_QUIET`), instead of moving a page the host is about to detile.

Measured on the scripted cutscene (40 s, same camera path):

| build | mean fps | hitches > 80 ms | hitches > 100 ms | worst frame |
|---|---:|---:|---:|---:|
| original | 30.4 | 20 | 13 | 425 ms |
| + range clears / priority / keep_in_ram | 32.9 | 14 | 7 | 228 ms |

On the first drive (45 s, accelerator held), with the new build and the
submission switches below:

| build | mean fps | hitches > 80 ms | hitches > 100 ms | worst frame |
|---|---:|---:|---:|---:|
| original, 0.85 | 26.3 | 14 | 8 | 254 ms |
| new + CP/join/bind filter, 0.85 (run 1) | 25.7 | 7 | 1 | 110 ms |
| new + CP/join/bind filter, 0.85 (run 2) | 26.0 | 5 | 1 | 104 ms |
| new + CP/join/bind filter, 0.5 (run 3) | 30.3 | 5 | 0 | 96 ms |

The draw count moves from run to run as the boat drifts (4.4k to 5.2k), so
the mean fps is not directly comparable; the stall counts are the point.
The first 10 s of the drive at 0.5 was 34.4/32.8 fps against 29.4/28.5 at
0.85, with similar draw counts.

## Recommended launch settings for this machine

Put these in `run.conf` (git-ignored) or after the mode. They do not change
the scene:

```sh
VICTORY_CP_SHARE_ROOTS=1
VICTORY_CP_JOIN_SUBMITS=1
VICTORY_BIND_FILTER=1
```

`--scale 0.5` is the performance setting (960×540 → 1080p, about +6 fps and
much less VRAM pressure); `0.67` (1280×720) is the middle ground. The
runtime's `VICTORY_FRAMETIME_DUMP=1` and `VICTORY_DEBUG_HUD=1` show the same
figures as `tools/bench-headless.py` in a live session.

`VICTORY_DSTORAGE_CACHE_MB=256` can help when the camera turns a lot (the
title asks for the same decoded texture repeatedly), but the cutscene runs
measured here were not improved by it; keep it optional.

## Other RT-on levers tried at 0.5 scale

The scripted cutscene was recorded at 0.5 scale with ray tracing on; the rows
below are grouped by draw count, because the cutscene's shots differ in scene
load.

| setting | mean fps | 1.5k–2.5k draws | 2.5k–4k draws | 4k+ draws |
|---|---:|---:|---:|---:|
| 0.5, UI plane on | 38.3 | 44.1 | 30.3 | 25.0 |
| 0.5, `VICTORY_UI_PLANE=0` | 41.8 | 45.2 | 31.9 | 24.7 |
| Series S profile, 720p→1080p FSR | 24.4 | 25.3 | 21.4 | 16.6 |

- Turning the 4K UI plane off is worth about 2–3 fps at 0.5, but the heavy
  shots stay near 30 fps: the UI is not the main fixed cost.
- The title's own Series S/FidelityFX path is **slower** here (≈24–29 fps),
  not faster, so the console profile is not a route to 60.
- With ray tracing on, the remaining heavy work tracks the draw count/scene
  complexity, not output resolution or UI. A title-side LOD/shadow/RT quality
  cut would be the next thing to try; a GPU pass breakdown (RGP) was not
  available in this session.

## Still open

- 60 fps at 1080p on this title with this card was not reached. It is bounded
  by GPU work that scales poorly with render resolution; a title-side quality
  reduction (fewer ray-traced or shadowed draws) would be needed.
- `VICTORY_WIDE_WORKERS=8 VICTORY_WIDE_CHUNK=4 VICTORY_WAKE_ONE=1` was tried
  on the same cutscene and made the worst frame worse (228 → 460 ms, more
  >100 ms stalls), so those defaults stay. `VICTORY_THIN_URGENT`,
  `VICTORY_PAGE_MOVE_MB` and `VICTORY_CARD_TITLE_MB` were not swept.
- The upstream `PedroRBC` branch has only a README change since `322722a`
  (frame-rate table) at the time of writing; `giritsu`'s `d44116d` is the
  source of `keep_in_ram`.
