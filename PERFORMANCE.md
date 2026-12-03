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
VICTORY_BORROW_RECORDING=1
VICTORY_BVH_EAGER=1
VICTORY_HOIST_LOADS=1
```

`VICTORY_HOIST_LOADS=1` changes the shader cache key: the first run
rebuilds the pipelines (91,487 here, one-time), then the cutscene's light
shots gain ~3 %. Leave `VICTORY_FRAME_INTERVAL_MS` at its default 10 ms;
60 fps (`VICTORY_FRAME_INTERVAL_MS=16.667`) measured worse (30.8 vs 33.2 fps).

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

## PR soak on `cherry`

The upstream PRs were checked against this tree by patch id. Applied on
`cherry` (all RT-on):

- **#1 `VICTORY_BORROW_RECORDING`** (tbarnavon): the title's own lists give
  their host list back when submitted. On the same cutscene the host lists
  alive fell 2,979 → 2,555 and the run stayed at the same frame rate; it is a
  memory/host-list fix, enabled in `run.conf`.
- **#25 `VICTORY_BVH_EAGER`** (LOCKhart07): placeable RT pages go in place at
  the first walk instead of first touch. The cutscene's >100 ms stalls fell
  12 → 8 and its worst frame 221 → 142 ms in the A/B; enabled.
- **#47 `VICTORY_KEEP_GPU_WRITTEN`** (Unverifiedd): uploads no longer put
  title memory back over levels a GPU copy wrote (the “confetti” glitch).
  On by default; no regression measured.

Already present in this tree (no-op or superseded): #3, #11, #13, #28, #31,
#43, #44, #45. Skipped: #15 (the old 1 GiB cap is gone here), #38 (conflicts
with the RDNA 2 lazy-mapping path), #49 (this card takes the 2^21-view heap),
#53/#42/#63/#58/#60 (HDR/FSFG/FSR-output/UI-size visual paths), #56 (vkd3d
fix not on the default copy path), #26 (audit fixes mostly already in).

The combined gameplay run (`borrow` + `eager`, 45 s drive) was 26.6 fps
against 26.0 for the same build without them, with 2 stalls >80 ms against 5,
1 >100 ms, and the same ~105 ms worst frame. `run.conf` now carries
`VICTORY_BORROW_RECORDING=1` and `VICTORY_BVH_EAGER=1` in addition to the
CP/join/bind-filter switches.

## Deep profiling on `optimizations-deep`

- **`VICTORY_HOIST_LOADS=1` is a small win.** It changes the shader
  translation key, so the first run rebuilt 91,487 pipelines (the old cache
  is untouched; the hoist cache is 5.7 GB). With it warm, the cutscene was
  33.2 fps against 32.7, the 0–2k-draw shots 39.5 against 38.2, and the
  heavy shots unchanged. It is enabled in `run.conf`; a fresh install pays
  the one-time rebuild.
- **Card room is not the lever.** `VICTORY_CARD_TITLE_MB=8000` alone was
  neutral (32.0 vs 32.7 fps); adding `VICTORY_PAGES_SEEN=1` was worse (28.5
  fps, 29 stalls >80 ms). Neither is enabled.
- **Hardware RT is worse here** (`VICTORY_BVH_HARDWARE=1`: 29.7 vs 32.7
  fps). `VICTORY_THIN_URGENT=0` was neutral. Series S/FidelityFX was worse
  (24.4 fps). `VICTORY_FRAME_INTERVAL_MS=16.667` was worse (30.8 vs 33.2),
  and `VICTORY_POOL_MOVE=1` was neutral (32.9 vs 33.2, heavy shots 24.5 vs
  25.2). None of those is enabled.
- The long GPU submissions (8–17 ms, 27–48 lists) mix compute culling with
  **mesh** and **vertex/pixel** passes. The next profiling step is per-list
  GPU timestamps to split the long submission between those passes; the
  current runtime has only per-submission timestamps.

## Handoff 3: graphics toggles, pad menu and off-screen light (2026-12-03)

- **Pad menu.** `host/menu.rs` polls XInput on its 10 ms key thread. The
  `LB+RB` chords work whether the menu is open or not: `+Start` opens/closes
  the Performance page, `+D-pad Up/Down` steps the saved preset, `+Y` pauses
  or resumes frame generation. While the menu is open the pad is taken from
  the title (`gameinput.rs`), and D-pad/A/B move/apply/back in the menu.
  `VICTORY_PANEL` accepts `full`, `compact` and `off` and changes at once.
  Rows tagged `LIVE` change the running game immediately: the panel, frame
  generation, lates/presents in flight, both sweep intervals, keep-shown and
  the ambient level/band. The `PERFORMANCE PRESET` row says `MIXED`: its
  runtime rows change now, its LOD/shadow rows apply at the next start. All
  other rows save immediately and apply next start.
- **LOD/cull and RAGE 9 switches.** `crates/victory-loader/src/detail.rs`
  (ported from VIctory-xmem `df5e808` + `95966c7`, formatting `2a63573`) adds
  `VICTORY_LOD_SCALE`, `VICTORY_SMALL_CULL`, `VICTORY_VEHICLE_LOD_BIAS` and
  the 13 shadow/volumetric/foliage/world-distance switches. Every site is
  byte-compared first; a different title build logs `differs` and is left
  alone. All are off unless set, and may be set from the F1 menu's
  PERFORMANCE and SHADOWS AND LOD pages. `VICTORY_LOD_SCALE` is kept at the
  asked value by a 500 ms thread because the title writes 1.0 back.
- **Presents in flight.** `VICTORY_FRAMES_MOST=2..4` lets the title record
  the next frame while this one is presented (clankerVI `9fd1cd2`). The
  default stays 1 so the measured frame-generation order is unchanged;
  A/B it with the FG order check.
- **Texture recheck.** `draw.rs` now drops a zero write watch before the
  recheck schedule (xmem `114a947`): a texture that changed once is no
  longer fingerprinted every frame from card memory.
- **Sweep interval.** `host.rs sweep_every_ms` sweeps every 15 s while there
  is room (`VICTORY_SWEEP_EVERY_MS`) and every 1.5 s while the card is at
  80 % (`VICTORY_SWEEP_PRESSED_MS`, trustno1 `d0a109c7`/`3c4d13ec`). The
  present path no longer settles the card for a sweep that would return.
- **Keep the last texture.** `VICTORY_KEEP_SHOWN=2` lets a slot keep any
  same-size texture while its replacement is made (foxhound `2f1fb79`).
  Default stays 1.
- **BVH node kinds.** `victory-shader/emit/intersect.rs` no longer fetches a
  node's 64 KiB page for kinds 6/7, which read no node bytes (trustno1
  `371b6fb6`).
- **Off-screen light.** The title's diffuse GI is a screen-probe resolve;
  with the structure builder off, rays all miss and `ambient.rs` fills a
  screen-space estimate, so a light that leaves the screen loses its local
  bounce. `VICTORY_BVH_BUILDER=1` runs the title's ray structures, and
  `VICTORY_BVH_HARDWARE=1` uses the RDNA 2 ray accelerators for the node
  test. The hardware test really turns on here (`on=true`) and measured
  18.7 fps against 18.2 with the inline test in the heavy drive (p90 56.8
  against 64.2 ms). But the resolve stays a screen-probe pass even with the
  rays on, so this removes the intersection cost, not the screen-space
  limitation: a primary light off camera is still not a GI source. Only a
  world-space GI injection would change that; `VICTORY_AMBIENT` only raises
  a uniform screen estimate.
- **Measured A/B (2026-12-03, RX 6800 XT, 0.85 scale, headless drive, 30 s,
  same scripted walk).** Each row is one run; the drive's draw count varies a
  little, so read draws with the frame rate:

  | Run | mean fps | median | 1% low | p90 ms | worst ms | >100 ms | draws |
  |---|---:|---:|---:|---:|---:|---:|---:|
  | baseline | 18.2 | 18.6 | 15.3 | 64.2 | 170 | 20 | 10,968 |
  | `LOD_SCALE=0.35 SMALL_CULL=2.5 VEHICLE_LOD_BIAS=0.5` | 20.2 | 20.4 | 16.5 | 59.9 | 265 | 15 | 7,891 |
  | `KEEP_SHOWN=2` | 19.3 | 19.5 | 16.5 | 60.1 | 177 | 15 | 10,153 |
  | `FRAMES_MOST=2` | 18.8 | 18.8 | 16.7 | 58.9 | 151 | 20 | 10,035 |
  | `BVH_HARDWARE=1` | 18.7 | 18.5 | 15.8 | 56.8 | 176 | 17 | 10,047 |
  | **LOD + KEEP_SHOWN + FRAMES_MOST** | **22.1** | **21.9** | **18.5** | **48.7** | **121** | **9** | **7,200** |

  The combined set is **+21 % mean frame rate, +21 % on the 1 % low, −24 %
  p90 frame time, and less than half the >100 ms seconds**. The LOD preset is
  the largest single win and the only one with an obvious visual trade
  (nearer low-detail models; one 265 ms streaming spike in that run). The
  LOD patch sites report `Done` and the 500 ms hold restores the values the
  title writes back.
- **Shadow flicker.** VKtory has no sunset-specific report, but the same
  shape (a one-frame dropout every ~30 frames, downstream of the target-less
  passes) is measured there on a boat-cutscene face and a static night
  shadow. The xmem switches give workarounds, not a fix: first try
  `VICTORY_GRASS_SHADOWS=0` and `VICTORY_SHADOW_EXTRAS=0` (alpha-tested
  foliage and particles are the classic low-sun instabilities), then
  `VICTORY_LOW_SHADOWS=2048` for the quality direction. Lower resolution,
  fewer cascades and `VICTORY_SHADOW_DIST=low` shorten or destabilize long
  shadows rather than stabilize them.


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

## FSR 3 frame generation (FG3): works through the title's velocity pass

Frame generation now runs on the RX 6800 XT under Proton. Two things were
needed:

- **Device queries for the host upscaler.** `use_host_dir*` serves the
  title's FidelityFX with AMD's PC upscaler, but the console device profile
  answered `CheckFeatureSupport` with `E_NOTIMPL` for shader model 6.6, wave
  lanes and native 16-bit ops, which the upscaler asks for. With
  `enable_host_fidelityfx()` those three are answered (shader model clamped
  at 6.6, lanes = CUs × 64, 16-bit ops on). This alone does **not** make the
  title pick its FidelityFX upscaler: it still reports `[Built in]`, as
  `1fb`/v2 on this build does.
- **The velocity pass gives FG its inputs.** On the Series X profile the
  title draws the world at the render size and lays it on the output frame
  itself, so there is no FidelityFX upscale call carrying depth and motion.
  Ported from VIctory-BigCheese: `crates/victory-gpu/src/framegen/velocity.rs`
  recognises the title's velocity pass by both shaders
  (`4adcfeaa24ae6450`, `9ab96b7a002d6ac8`), reads its constants (inverted
  depth projection, jitter, near/far/fov), its R16G16_FLOAT motion target and
  its depth target, and feeds those to `ffxConfigure`/`ffxDispatch` at the
  next present. `draw.rs` records it for fullscreen draws and copies the
  frame before the HUD draw when that pair (`0602c2384acbb3b2`,
  `a78d088fa55aa495`) is seen.

The UI itself is **not** part of the swap chain here: the 4K interface plane
(`crates/victory-loader/src/resolution/ui_plane.rs`) is a separate present
plane composited after the scene, so the generated frames carry the scene
only and the HUD stays crisp and un-interpolated.

Launch with `FFX_FG=1 ./tools/play-best.sh` (or
`FFX_FG=1 ./relaunch-cherrypick.sh`). `VICTORY_FRAMEGEN_AHEAD=1` is the
default; F7 pauses and resumes. The F3 panel reads **FG3 2X | <base> BASE**
and the FPS line shows the rate including generated frames (measured: 27.5
shown against 13.8 base at night outside the stilt house, and 19.1 real /
~38 shown indoors, where paused was 19.7 — the measured cost of FG is about
3–5 % of base frame rate).

Known limits: at a base of ~14 fps the generated frames hide judder but do
not add input responsiveness; the title and simulation still run at the base
rate. `VICTORY_FIDELITYFX_FRAMEGEN=4` is accepted (it maps to FSR 3 here,
as FSR 4's generator is RX 9000 only). The `VICTORY_FG_TRACE=1` switch logs
every unique fullscreen pipeline once, for re-identifying the velocity/HUD
pairs on another title build.

## Why the FSR 3 frames repeat

**Corrected 2026-12-02 (evening).** The earlier reading — that the repeats are
the SDK's "present the real frame when the interpolated one is late" fallback —
was based on an H.264 portal capture scored by `analyze_frames.py`. That score
cannot separate a held back buffer from a generated frame that resembles an
older one, and the capture path can reorder frames, so the diagnosis was not
sound. What was measured instead:

`VICTORY_FG_MARK=1` draws the present number, scrambled, into every back buffer
as a 6x4 barcode in the top right (and greys the same area of the HUD-less copy
so the proxy's UI extraction always takes the bar from the real frame).
`tools/fg-mark.py` captures that 96x64 region with `grim` at the compositor's
rate and prints every image whose number is lower than one already shown — an
older present's image displayed after a newer one. Two independent capture
paths (grim raw and the Punktfunk portal) agree on every event.

- F7 paused (the proxy presents plain frames): **0** inversions in 20 s.
- FG on (the launcher's defaults): about **one present in 20-30** shows an
  image from an earlier present. The images are genuine (both capture paths
  see them), not encoding artefacts.
- Presenting only generated frames (`VICTORY_FRAMEGEN_ONLY_GENERATED=1`) drops
  them to ~2 in 20 s, so it is mostly the **real frame of the pair** that is
  old, not the interpolated one.
- The guard and drop rule, `VICTORY_FRAMEGEN_AHEAD=0`, `VICTORY_FG_SETTLE=1`,
  `VICTORY_FG_ASYNC=0`, `VICTORY_FG_SYNC0=1` and a constant sync interval make
  no clear difference; `VICTORY_FG_GUARD=0` (never skip) does not either.

One related bug was found and fixed: Wine's Direct3D 12 swap chain
(`dlls/dxgi/swapchain.c`) changes its Vulkan present mode, and recreates its
Vulkan swap chain, whenever the present sync interval changes. The late-frame
guard used to alternate `Present(1)` and `Present(0)` every few presents, and
inversions clustered right after those recreations. The proxy now presents
with one interval while frame generation is on (`Presentation::paced`: the
display's) and immediate while it is paused, so the interval changes only at
menu/world transitions.

The remaining steady-state inversions are open; `FRAMEGEN-HANDOFF.md` lists
what to look at next (the proxy's real-frame composite and Wine's asynchronous
DXGI blit). The switches `VICTORY_FG_GUARD=0`, `VICTORY_FG_TRACE_PRESENTS=1`
and `VICTORY_FG_MARK=1` are diagnostics, off by default; `VICTORY_FG_SETTLE`,
`_SYNC0`, `_ASYNC`, `_HUDLESS`, `_BUFFERS` and `_INPUT_DELAY` remain likewise.

Keep frame generation opt-in (`FFX_FG=1`): it doubles the shown rate and the
HUD stays crisp, at the cost of a rare repeated image.

<!-- History (the old, superseded reading) -->
<!--
The repeats survive every integration switch we tried: buffers 3/4/5,
HUD-less on/off, UI-plane composer on/off, `VICTORY_FRAMEGEN_AHEAD` 0/1,
`VICTORY_FG_SETTLE=1`, `VICTORY_FG_FENCE_WAIT=1`, `VICTORY_FG_SYNC0=1`,
`VICTORY_FG_ASYNC=1`, `VICTORY_FRAMEGEN_ONLY_GENERATED=1`, delayed velocity
inputs, and a corrected `frameTime`. `presentInterpolated()` schedules
interpolated+real; the interpolated frame is only presented when the generator
produced it; the real frame fills its place otherwise. That was read as the
cause; the marker measurement above shows the fallback writes the *current*
real frame, so it cannot produce an older image.
-->
