# RDNA2-proton-cherrypick

[VIctory-xmem](https://github.com/lobomfz/VIctory-xmem) made to run on an
RDNA 2 card (RX 6000) under Proton, with fixes and features gathered from the
other VIctory forks. Every change is a small commit with its origin named in
the message, and the original author kept.

No game files in here. Bring your own dump.

## What is different from VIctory-xmem

- **RDNA 2 support went upstream.** xmem before `baf0468` did not get into
  the game on an RX 6700 XT. The two fixes from this fork were merged in
  [lobomfz/VIctory-xmem#17](https://github.com/lobomfz/VIctory-xmem/pull/17),
  and lobomfz made both better, so this fork now uses his version:
  - `victory warm` records each pipeline the driver refuses by name and
    skips it after two refused runs, until the driver or translator changes.
  - A stand-in descriptor is always made again, on every card, instead of
    copied out of the shader-visible heap. The first version of this fix
    was worked out with zocram4cc in
    [Coasting PR #1](https://codeberg.org/erry/coasting/pulls/1).
- **Five upstream defaults are off here,** because on the RX 6700 XT they
  cost frames, crashed or broke the picture:
  - `VICTORY_LOW_MEMORY` cost about 5 fps (20.4 → 15.8).
  - `VICTORY_NULL_BUFFER_ZEROS` and `VICTORY_NULL_ROOTS` lost the device in
    8 of 9 runs, against none in 5 with them off.
  - `VICTORY_BVH_HARDWARE` (the ray-tracing node test by the card's own
    instruction) stays off: on, it measured no faster here. Ray tracing
    still runs, with the node test in code. Its start-up probe runs in a
    process of its own: on the title's device it left RDNA 2's scene black.
  - `VICTORY_PAGES_SEEN` (from [#40](https://github.com/lobomfz/VIctory-xmem/pull/40))
    cost about 3 fps (21.2 → 18.0 on Series X): about a third of the pages
    it moved to VRAM came back down when the CPU touched them.
  - Set any of them to `1` to turn it back on.
- **About 100 fixes ported** from Coasting, Vertex, legendary, BigCheese,
  VIctory-NVIDIA, dfm, kcdev and klbf-lab. They cover fences, descriptor
  records, slot reuse, copies and readbacks, physical pages, tiles, texture
  sweeps, pipeline workers and HLE calls.
- **New features, all optional:**
  - FSR 3 frame generation in the runtime
  - the F1 settings menu
  - any output size and aspect ratio
  - at 1080p, the HUD and menus at their console size, on a 3840x2160
    interface plane over the scene (`VICTORY_UI_PLANE=0`: off)
  - native keyboard and mouse with the in-game F4 Controls menu
  - frame pacing, a per-frame CSV and a debug HUD

## How it runs here

| | |
|---|---|
| CPU / GPU / RAM | Ryzen 5 5600, RX 6700 XT 12 GB, 31 GB |
| System | CachyOS, kernel 7.3 |
| Runtime | Proton-CachyOS 11.0 (slr), Mesa 26.3.1 with xmem's RADV patch |
| Output | 1920×1080 |

Series X at 1920×1080, frame generation off. Each figure is the mean
of the game's frame-rate samples from 20 to 55 s after the world loads,
all on 2026-11-30.

| Build | FPS | Runs |
|---|---|---|
| **This fork, ray tracing on** (run.sh default, `322722ad`) | **21.2** | 2 |
| **This fork, ray tracing off** | **24.7** | 1 |
| With #40's seen pages on (`VICTORY_PAGES_SEEN=1`, `52c14e6c`) | 18.0 | 3 |
| Before #40 (`d8f8706e`) | 20.7 | 2 |

- **Ray tracing off:** `VICTORY_BVH_BUILDER=0 VICTORY_BVH_IN_PLACE=0`.
- The same build moves 1–2 fps from run to run with the scene; the runs
  above drew 6.5k to 8.4k draws per frame.

No run lost the device. The GPU was 86–92 % busy with the seen pages off.
On a 12 GB card, keep other GPU programs closed.

### Earlier runs

Series X at 1080p (the game's scale), mean of two runs, before lobomfz's
hardware ray tracing (`90338ca`), the face fix (#29) and #17's merge.

| Build | FPS |
|---|---|
| VIctory-xmem `109cdb5`, before #17 | does not reach the game |
| RDNA 2 fixes only (#17 as first sent) | 19.9 |
| This fork, ray tracing on | 20.6 |
| This fork, ray tracing off | 22.4 |
| This fork, ray tracing on + CP | 20.9 |
| This fork, ray tracing off + CP | 23.0 |

- **CP:** `VICTORY_CP_SHARE_ROOTS=1 VICTORY_CP_JOIN_SUBMITS=1`, with vkd3d's
  device generated commands off
  (`VKD3D_DISABLE_EXTENSIONS=VK_EXT_device_generated_commands`), as Coasting
  runs. In this fork they change less than the run-to-run spread.
- **Stock:** pipeline preparation stops with 29 pipelines the driver refuses
  ("rerun play to resume"), so the game never opens.

## Run

```sh
./setup.sh
echo 'GAME=/path/to/your/dump' > run.conf
./run.sh shaders
./run.sh play
```

`setup.sh` fetches and builds Mesa, vkd3d-proton, a wineserver for your Wine,
the Windows SDK and VIctory itself, and names any tool it misses. `env.sh`
picks Proton-CachyOS, GE-Proton or Proton Experimental if one is installed.
Set `PROTON=/path` in `run.conf` to choose one yourself, or
`USE_SYSTEM_WINE=1` to use the system Wine.

The first `play` prepares every pipeline from your dump before the game opens.
It takes several minutes and about 6 GiB of cache, and resumes if you
interrupt it. Saves, caches, logs and your keys stay in `local/`.

### Launcher options

Put these after the mode or in `run.conf`. The ones marked *env* are read
before `run.conf`, so they go in front of the command:
`FFX_FG=1 ./run.sh play`.

| Option | Effect |
|---|---|
| `NATIVE=1` | 1920×1080 output, render scale 1.0 (the scene at native 1080p) |
| `CONSOLE=series-s` | Series S profile |
| `VICTORY_OUTPUT=2560x1440` | Render size |
| `VICTORY_FULLSCREEN=1` | Borderless full screen |
| `VICTORY_BVH_BUILDER=0` | No ray tracing: about +0.5 to +1.8 fps |
| `VICTORY_BVH_HARDWARE=1` | Ray tracing with the card's own node test; works on RDNA 2, about as fast as the default here |
| `VICTORY_PAGES=0` | Title memory stays where it starts, RAM or card |
| `VICTORY_EARLY_DEPTH=0` | The early depth test only for the cell-window prepass, as before |
| `VICTORY_MESH_ONE_DIM=0`, `VICTORY_WAIT_MASK=0`, `VICTORY_THIN_URGENT=0` | Turn off the indirect mesh, masked wait and list-order fixes |
| `VICTORY_FG_FENCE_WAIT=1` | Frame generation's threads wait on fences instead of spinning |
| `VICTORY_UI_PLANE=0` | At 1080p, the HUD drawn for 1080 lines (twice as large) instead of on its 4K plane |
| `KBM=0` | The stand-in pad instead of native keyboard and mouse |
| `INPUT=legendary` / `INPUT=coasting` | Earlier input modes, kept for comparison |
| `LEAVE_OUT=1` / `all` | Skip decal defrag and heat haze (`all`: water lighting too); about +1.5 fps |
| `FFX_FG=1` *(env)* | FSR 3 frame generation in the runtime; DLLs in `deps/ffx` or `FFX_DIR` |
| `FG=1` *(env)* | Lets the lsfg-vk layer run (it needs its own profile for `victory.exe`) |
| `EARLY_EXTRA=1` *(env)* | Also start BigCheese's early pipeline list at creation |
| `MUTE=1` | No sound |
| `KEEP_FREE=<MiB>` | RAM kept free for the system (default 8192) |

### In the game

| Key / pad | What |
|---|---|
| F1 | Settings menu: graphics, performance, shadows/LOD, lighting/RT. Saved in `local/victory-settings.txt` |
| F4 | Controls menu: rebind keys. Saved in `local/native-keys.txt` |
| F7 | Pause FSR 3 frame generation (with `FFX_FG=1`) |
| LB+RB+Back | Hide / show the statistics panel (a TV's client cannot send F3) |
| LB+RB+Start | Open / close the Performance page of the F1 menu |
| LB+RB+D-pad Up/Down | Previous / next performance preset (saved at once) |
| LB+RB+Y | Pause / resume frame generation (the pad's F7) |
| In the F1 menu: D-pad, A, B | Move, apply, back (no keyboard needed) |
| Click / Left Alt | Take the mouse / give it back |

Rows tagged **LIVE** change the running game immediately. The preset says
**MIXED** (its runtime rows now, its LOD/shadow rows next start). Everything
else saves at once and applies at the next start.

### Runtime switches added here

They are all off unless noted. Put them in `run.conf` or after the mode.

| Switch | Effect |
|---|---|
| `VICTORY_FPS=<n>` | Pace light frames to *n* fps |
| `VICTORY_FRAME_INTERVAL_MS=<ms>` | Our raw frame clock: every frame at that interval (50: 20 fps, for a stable 40 with frame generation) |
| `VICTORY_FFX_SHARPEN=<0.0..1.0\|off>` | FSR sharpness in place of the title's own (higher is sharper; `off` turns its sharpening pass off) |
| `VICTORY_FSR_4K=quality\|balanced\|performance` | Series X FSR 4 at the 3840x2160 frontend; see the 4K FSR entry |
| `VICTORY_OUTPUT_SIZE`, `VICTORY_ASPECT`, `VICTORY_HUD_LINES` | Any output size and aspect on Series X |
| `VICTORY_LOD_BIAS=<levels>` | Extra texture LOD bias for upscaled output |
| `VICTORY_FIDELITYFX_HOST=1` | The PC upscaler serves the title's own FidelityFX profile |
| `VICTORY_SKIP_MOVIES=open\|end\|fast` | Skip the Bink movies |
| `VICTORY_MOUSE_SENSITIVITY=<x>` | Mouse speed |
| `VICTORY_FRAMETIME_DUMP=<file>` | CSV row per frame-rate summary |
| `VICTORY_DEBUG_HUD=1` | Desktop HUD with the frame figures |
| `VICTORY_DSTORAGE_CACHE_MB=<MB>` | Keep decoded DirectStorage results |
| `VICTORY_LOD_SCALE=0.05..1.0` | World LOD distance: `scale*950+50` m (title 1.0 = 1,000 m; 0.35 = 382 m) |
| `VICTORY_SMALL_CULL=<0.25..128>` | Small-object cull threshold; higher culls sooner |
| `VICTORY_VEHICLE_LOD_BIAS=<−2..4>` | Distant vehicle LOD bias; higher picks simpler models sooner |
| `VICTORY_LOW_SHADOWS=512│768│1024│1280│1536│2048` | Shadow-map resolution (lower is cheaper and shimmers more) |
| `VICTORY_SHADOW_CASCADES=1..3` | Active shadow cascades (the title uses 4) |
| `VICTORY_SHADOW_DIST=low` | No long extended/cascade shadows |
| `VICTORY_GRASS_SHADOWS=0` | No grass shadow casters |
| `VICTORY_SHADOW_EXTRAS=0` | No alpha-tinted or particle shadow casters |
| `VICTORY_LOW_VOLUMETRIC=1` | 128 px / 7-mip volumetric map |
| `VICTORY_VOLUMETRIC_QUALITY=0..3` | Volumetric raymarch and lighting quality |
| `VICTORY_TREE_TESS=0`, `VICTORY_TREE_QUALITY=0..3`, `VICTORY_FOLIAGE_TIER=low` | Tree/foliage geometry and distance |
| `VICTORY_TESS_LOW=1`, `VICTORY_ITER_TIER=0` | Tessellation quality and subsystem iterations |
| `VICTORY_WORLD_DIST_SCALE=0.05..1.0` | Scales world LOD0/1/2 squared distances (riskiest site) |
| `VICTORY_FRAMES_MOST=1..4` | Presents in the submit line (2 records the next frame while this one presents) |
| `VICTORY_SWEEP_EVERY_MS`, `VICTORY_SWEEP_PRESSED_MS` | Sweep interval when there is room (15000) and when the card is full (1500) |
| `VICTORY_KEEP_SHOWN=2` | A slot keeps a same-size texture while its replacement is made (measured fps win) |
| `VICTORY_WIDE_COPY=1`, `VICTORY_WIDE_WORKERS=<n>`, `VICTORY_WIDE_CHUNK=<n>` | How large copies and refreshes spread over threads |
| `VICTORY_SEND_SPARE_MB=<n>` | Spare send-buffer room |
| `VICTORY_SHRINK_KEPT=1` | Give back room only a burst needed |
| `VICTORY_LIST_RESETS_MOST=<n>` | Host lists reset *n* times (8 when the PC's shared GPU memory is over 80 %) are let go instead of pooled; for AMD's Windows driver |
| `VICTORY_HOST_EARLY=1` | Make the host GPU before the title starts |
| `VICTORY_HOIST_LOADS=1` | Hoist loop-invariant loads in shaders that write no memory |
| `VICTORY_BIND_FILTER=1` | Skip root arguments the host list already holds |
| `VICTORY_CP_SHARE_ROOTS=1`, `VICTORY_CP_JOIN_SUBMITS=1` | Share identical root signatures; send a joined submission in one call (vkd3d only) |
| `VICTORY_RT_MISS=1` | Skip the ray-tracing skinning passes while ray tracing is off, for testing |
| `VICTORY_SCC_EXACT=1`, `VICTORY_D16_BITS=1`, `VICTORY_E5_ALPHA_ONE=1` | Shader accuracy fixes, for testing |
| `VICTORY_LAUNCH_GUARD=0` | Send zero-group launches to the driver (guard on by default) |
| `VICTORY_PIPELINE_WATCH=0` | Do not replace pipeline workers that end (watch on by default under Wine) |
| `VICTORY_TITLE_WATCHDOG=1` | Keep the title's own hang handler (it stores to address 0) |
| `VICTORY_MENU=0` | Leave the F1 menu out |
| `VICTORY_QUAD_GUARD=1` | Guard pixel quad reads for glass that flashes colored blocks. Changes the shader cache key |
| `VICTORY_POOL_MOVE=1` | Recreate active textures outside pool blocks being emptied. `VICTORY_POOL_MOVE_MB` caps the work per second (128 MiB by default) |

With `VICTORY_PAGES_SEEN=1`, the page mover also moves GPU-read pages the
CPU has never touched to VRAM, after hot pages. It replaces the old
`VICTORY_PHYS_SPLIT_MB` option and is off here (see above).

The page mover defaults to a 400 ms interval and a 32 MiB cap per pass
(`VICTORY_PAGE_PASS_MS`, `VICTORY_PAGE_MOVE_MB`). The texture pool uses
`VICTORY_TEXTURE_ROOM_CAP_PERCENT` (92) and `VICTORY_TEXTURE_ROOM_PERCENT` (86).
`VICTORY_VRAM_BUDGET_MB` overrides the driver budget. Raising it above the
reported budget requires protecting the title's memory with `dmem.low`.

Starting `victory.exe` without the script? Put switches in the `[env]` table
of `victory.toml` (see `victory.example.toml`).

## Patches

`patches/` holds what changes in Mesa, vkd3d-proton and Wine
(`<name>.<submodule>.patch`: in a submodule of it). Edit under
`deps/<name>`, rebuild with `./setup.sh <name>`, save with
`tools/patch.sh <name>`.

Rebuild Mesa with `./setup.sh mesa` to pick up RADV page-pool budget
accounting and NIR descriptor-heap image coherency. Running `./setup.sh vkd3d`
also updates the DLLs in an existing Wine prefix.

## Credits

Ports from lobomfz/VIctory-xmem:

- [#44](https://github.com/lobomfz/VIctory-xmem/pull/44) by k-qno1: page
  migration, RADV budget accounting and tighter texture allocation.
- [#26](https://github.com/lobomfz/VIctory-xmem/pull/26) by R0dbar: FidelityFX
  scale validation, build and setup fixes, and shader cache repair.
- [#27](https://github.com/lobomfz/VIctory-xmem/pull/27),
  [#34](https://github.com/lobomfz/VIctory-xmem/pull/34) and
  [#35](https://github.com/lobomfz/VIctory-xmem/pull/35) by SemmerSky:
  checkout paths with spaces, `MUTE=1` as a launch argument and vkd3d
  installation into the prefix.
- [#28](https://github.com/lobomfz/VIctory-xmem/pull/28) by ramc1312
  and [#31](https://github.com/lobomfz/VIctory-xmem/pull/31) by LOCKhart07:
  optional quad guard and texture pool compaction.
- [#40](https://github.com/lobomfz/VIctory-xmem/pull/40) by grykom and
  lobomfz: page residency for GPU-read pages the CPU has never touched.
- [#38](https://github.com/lobomfz/VIctory-xmem/pull/38) by HeroOfOlympus and
  [#43](https://github.com/lobomfz/VIctory-xmem/pull/43) by auz466: BVH64
  addressing, hardware RT synchronization and Mesa image coherency.
- [#3](https://github.com/lobomfz/VIctory-xmem/pull/3) by tbarnavon:
  optional host command list recycling limit.


Base: [VIctory-xmem](https://github.com/lobomfz/VIctory-xmem) by lobomfz
(with its contributors, such as Tom1tk's face fix in #29), on
[VIctory](https://github.com/Marvisak/VIctory) by Marvisak and contributors.

Commits here keep their authors: PedroRBC, zocram4cc, EatCodeSleep2, avt0m4t
and AscilCH. The work ported from other forks is credited in each commit
message, with the commit it came from:

- [Coasting](https://codeberg.org/erry/coasting): erry and zocram4cc.
  Descriptor records, the stand-in fix, frame pacing, the FidelityFX host
  profile and the original input.
- [Vertex](https://github.com/proneonn/Vertex) by proneonn: native keyboard
  and mouse, the F4 Controls menu, and many GPU fixes (several carried from
  AnyXboxX pull requests).
- [legendary](https://github.com/maakiopus/Legendary) by maakiopus: the F1 menu,
  output size, the debug HUD and frametime CSV, movie skip, audio DSP, the
  pipeline worker watch, and options from Beqren, edsuuu and foxhound.
- [Dolores](https://git.gtahub.st/Trex/Dolores) by Trex: the settings menu and
  aspect ratio work legendary took.
- [VIctory-BigCheese](https://github.com/computermakemegta6/VIctory-BigCheese):
  FSR 3 frame generation, the early pipeline list, pipeline worker fixes.
- [VIctory-NVIDIA](https://github.com/asdaasdsaddf/VIctory-NVIDIA) (vnv):
  texture, barrier, draw and shadow fixes.
- [dfm](https://github.com/dfmbrollins/victory-linux-nvidia): fence, HLE,
  physical page and memcmp fixes.
- [kcdev1/victory-linux-native](https://github.com/kcdev1/victory-linux-native):
  the launch guard and exact SCC.
- [Vice-Tay](https://github.com/TaynanGT/Vice-Tay): the 4K interface plane at
  1080p, by Maksim Gorbunov, after avatarmanz/VIctory-7900XTX#295.
- [ReVIctory](https://github.com/ReTerryDavis/ReVIctory) by zeex64: indirect mesh
  records run as one-dimensional (no more black shore), masked memory waits,
  submitted lists translated first, early depth wherever asked, DirectStorage
  ordering and wake-ups, GDK header fixes.
- [VKtory](https://github.com/vktory6/VKtory): the XMA pump past empty decode
  steps.
- [Valhalla-xmem](https://github.com/Skrills68/Valhalla-xmem): frame
  generation's threads waiting on fences (`VICTORY_FG_FENCE_WAIT=1`).
- [victory-linux-perf](https://github.com/zocram4cc/victory-linux-perf) by
  zocram4cc and AscilCH: 16 MiB helper stacks, g16 gradients, reference-counted
  APU heap blocks.
- [klbf-lab](https://github.com/PastiiJay/klbf-lab) by PastiiJay: loop
  hoisting, the bind filter, the DirectStorage cache (from kroeeee-eeee).
- [hle-d3d12-amd](https://github.com/LibsMQG/hle-d3d12-amd) (libs),
  [HotScarlett](https://git.ctag-cf.com/hotdaduska/hotscarlett) and jobby's
  Steam Deck harness, for smaller pieces.
- Fixes those forks carried from
  [avatarmanz](https://github.com/avatarmanz/VIctory-7900XTX),
  [fxceless](https://github.com/fxceless/victory-fork),
  [DexNom](https://github.com/DexNom/VIctory) and Pierrot1398.

And everyone VIctory-xmem credits:
[avatarmanz](https://github.com/avatarmanz/VIctory-7900XTX),
[fxceless](https://github.com/fxceless/victory-fork),
[DexNom](https://github.com/DexNom/VIctory),
[Belobug](https://github.com/Belobug/VIctory-Belobug-AMD),
[FQY55kai](https://github.com/FQY55kai/ZJOU-VICTORY),
[myokex](https://github.com/myokex/victory-amd),
[triippywhale](https://github.com/triippywhale/VIctory-7900XTX),
[trustno1-coder](https://github.com/trustno1-coder/VIctory-NVIDIA),
[PastiiJay](https://github.com/PastiiJay/klbf-lab), Geckomacabre and
cxy0072019-sketch.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
