#!/bin/bash
source "$(dirname "$(readlink -f "$0")")/env.sh"
mode=$1; shift
case "$mode" in
  shaders|warm|warm-all|play) ;;
  *) echo "usage: run.sh shaders|warm|warm-all|play [VAR=value...]"; exit 1;;
esac
# Wine's win32u makes its own Vulkan instance while D3D12CreateDevice asks for
# adapters, and without a display connection that init deadlocks: the device is
# never made (the host-device warning every 5 s). A run from a tty after a
# reboot has no DISPLAY; take the headless session's, as tools/victory.sh does.
if [ -z "${DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.display" ]; then
  export DISPLAY=$(cat "$HOME/.local/share/victory/headless.display")
fi
if [ -z "${WAYLAND_DISPLAY:-}" ] && [ -r "$HOME/.local/share/victory/headless.wayland" ]; then
  export WAYLAND_DISPLAY=$(cat "$HOME/.local/share/victory/headless.wayland")
fi
if [ ! -d "${GAME:-}" ]; then echo "no game: write GAME=/path/to/your/dump in $root/run.conf"; exit 1; fi
if [ -z "${EXE:-}" ]; then
  if [ -f "$root/target/x86_64-pc-windows-msvc/release/victory.exe" ]; then
    exe="$root/target/x86_64-pc-windows-msvc/release/victory.exe"
  else
    exe="$root/target/x86_64-pc-windows-msvc/diag/victory.exe"
  fi
else
  exe="$EXE"
fi
if [ ! -f "$exe" ] || [ ! -f "$VK_DRIVER_FILES" ]; then echo "not built yet: run $root/setup.sh"; exit 1; fi
for dev in /sys/bus/pci/devices/*; do
  if [ "$(cat "$dev/vendor")" = 0x1002 ] && [[ $(cat "$dev/class") = 0x03* ]]; then
    echo on | sudo -n tee "$dev/power/control" >/dev/null 2>&1
  fi
done
for k in $(env | grep -o '^VICTORY_[A-Z0-9_]*'); do unset "$k"; done
# Ray tracing on by default, unless the F1 menu saved a choice for it (the
# settings file is applied by the runtime at start; run.conf and the command
# line still override both). Without this check the environment default below
# would always win over a saved row.
if ! grep -q '^VICTORY_BVH_BUILDER=' "$state/victory-settings.txt" 2>/dev/null; then
  export VICTORY_BVH_BUILDER=1
fi
mkdir -p "$state/cache" "$state/data" "$state/run" "$state/mesa-cache" "$state/vkd3d-cache"
export WINEDLLOVERRIDES='mmdevapi=b;d3d12,d3d12core,dxgi=n;d3dcompiler_47=n,b;winemenubuilder.exe=d'
export VICTORY_GAME_DIR=$(win "$GAME") VICTORY_CACHE_DIR=$(win "$state/cache") VICTORY_DATA_DIR=$(win "$state/data")
# The F1 settings menu saves here; read at every start (switches set here or on the command line win).
export VICTORY_MENU_FILE=$(win "$state/victory-settings.txt")
export VICTORY_DXC=$(win "$root/deps/dxc") VICTORY_DXIL=$(win "$root/deps/dxc/dxil.dll")
if [ -f "$root/deps/fsr4/amd_fidelityfx_upscaler_dx12.dll" ]; then
  export VICTORY_FIDELITYFX_DIR=$(win "$root/deps/fsr4") FSR4_UPGRADE=1
fi
# FG=1 (in the environment): lsfg-vk's frame generation, with a profile for victory.exe in
# ~/.config/lsfg-vk/conf.toml (Lossless Scaling's Vulkan layer; the runtime has none of its own here).
[ "${FG:-0}" = 1 ] || export DISABLE_LSFGVK=1
unset VICTORY_FIDELITYFX_FRAMEGEN VICTORY_FFX_FG VICTORY_FFX_FG_DIR MLFG_UPGRADE FSR_FG_WATERMARK || true
# FFX_FG=1 (in the environment): the runtime's own FSR 3 frame generation from the title's depth
# and motion vectors; the title's upscale is then FidelityFX 2.4's on the host (FSR 3 on RDNA 2).
# FFX_DIR names the folder with the three DLLs. F7 pauses it.
if [ "${FFX_FG:-0}" = 1 ]; then
  ffx=${FFX_DIR:-$root/deps/ffx}
  if [ -f "$ffx/amd_fidelityfx_framegeneration_dx12.dll" ]; then
    export VICTORY_FIDELITYFX_DIR=$(win "$ffx") VICTORY_FIDELITYFX_FRAMEGEN=1
  else
    echo "FFX_FG=1: no amd_fidelityfx_framegeneration_dx12.dll in $ffx"; exit 1
  fi
fi
export RADV_PERFTEST="${RADV_PERFTEST:+$RADV_PERFTEST,}nosam"
# The keyboard and mouse below take the one pad the title knows, focused on the game window.
export VICTORY_ONE_PAD=0 VICTORY_PAD_FOCUS=1
# EARLY_EXTRA=1: also start the pipelines on VIctory-BigCheese's early list at their creation.
if [ "${EARLY_EXTRA:-0}" = 1 ]; then
  export VICTORY_EARLY_EXTRA=$(win "$root/config/early-pipelines.bigcheese.txt")
fi
# Re-apply user overrides from run.conf (so VICTORY_* settings in run.conf stick),
# then apply explicit CLI VAR=value arguments on top.
if [ -f "$root/run.conf" ]; then
  set -a
  source "$root/run.conf"
  set +a
fi
for kv in "$@"; do case "$kv" in *=*) export "$kv";; esac; done
# In-place title memory follows ray tracing: the title may write BVH pages
# only while the builder runs. With builder off, the README's RT-off pair is
# builder=0 and in-place=0; an explicit in-place variable still wins.
if [ -z "${VICTORY_BVH_IN_PLACE:-}" ]; then
  builder=${VICTORY_BVH_BUILDER:-$(sed -n 's/^VICTORY_BVH_BUILDER=//p' "$state/victory-settings.txt" 2>/dev/null | tr -d '\r' | tail -n1)}
  if [ "$builder" = 0 ]; then export VICTORY_BVH_IN_PLACE=0; else export VICTORY_BVH_IN_PLACE=1; fi
fi
if [ "${MUTE:-0}" = 1 ]; then source "$root/tools/mute.sh"; mute; fi
# Keyboard and mouse (Vertex's native controls): the title's own PC controls in GTA V's PC layout,
# with modifier combinations (Ctrl+E), the mouse moving the map's cursor as far as it went, WASD
# panning the map. Keys in local/native-keys.txt (made from config/native-keys.default.txt; read
# again within a second when it changes; F4 in the game edits it). A click in the window takes the
# mouse, Left Alt or a Windows key gives it back; VICTORY_MOUSE_SENSITIVITY=<x> sets its speed.
# KBM=0: the stand-in pad instead (keys in local/data/keys.txt). INPUT=legendary: legendary's
# native controls as they were (keys in local/native-keys.legendary.txt). INPUT=coasting:
# Coasting's earlier input (mouse taken on focus, F2 toggles).
if [ "${KBM:-1}" = 1 ]; then
  keys=native-keys default=native-keys.default
  [ "${INPUT:-}" = legendary ] && keys=native-keys.legendary default=native-keys.legendary
  # A file still the old default (legendary's, before Vertex's WASD map pan) is made again from
  # the new one; a file the player changed is kept.
  if [ "$keys" = native-keys ] && [ -f "$state/native-keys.txt" ] &&
    [ "$(sha256sum < "$state/native-keys.txt" | cut -d' ' -f1)" = 8a5ff9371392d16cf33abc5c0764f4342e9f89205cb463e5684f9bdf91324117 ]; then
    rm "$state/native-keys.txt"
  fi
  if [ ! -f "$state/$keys.txt" ] && [ -f "$root/config/$default.txt" ]; then
    cp "$root/config/$default.txt" "$state/$keys.txt"
  fi
  export VICTORY_KEYBOARD_EVENTS=${VICTORY_KEYBOARD_EVENTS:-1} VICTORY_NATIVE_INPUT=${VICTORY_NATIVE_INPUT:-1}
  [ -f "$state/$keys.txt" ] && export VICTORY_NATIVE_KEYS=${VICTORY_NATIVE_KEYS:-$(win "$state/$keys.txt")}
fi
case "${INPUT:-}" in coasting|legendary) export VICTORY_INPUT=$INPUT;; esac
if [ "${VICTORY_NATIVE_COMPUTE:-}" = 1 ] && [ -z "${VICTORY_NATIVE_COMPUTE_ONLY:-}" ]; then
  export VICTORY_NATIVE_COMPUTE_ONLY=$(win "$root/config/native-compute.txt")
fi
# NATIVE=1: the 3D scene at 1920x1080 itself (Series X, the title's own upscaler at scale 1.0).
# RX 6700 XT + Ryzen 5 5600 with records on: ~20 fps, every texture shown, GPU ~95 % busy.
if [ "${NATIVE:-0}" = 1 ]; then
  export VICTORY_OUTPUT=${VICTORY_OUTPUT:-1920x1080} VICTORY_RENDER_SCALE=${VICTORY_RENDER_SCALE:-1.0}
fi
# LEAVE_OUT=1 skips the decal heap's defrag (02384a60fda6f2d0) and heat haze (731a39171b568298);
# LEAVE_OUT=all also the water's tiled light (5dc3b25986622949, 6f225b641c5b0708; open water loses
# its turquoise). GPU work only; measured on legendary on this PC: 14.86 -> 16.41 (1), 16.55 (all).
case "${LEAVE_OUT:-0}" in
  1) L=02384a60fda6f2d0,731a39171b568298 ;;
  all) L=02384a60fda6f2d0,731a39171b568298,5dc3b25986622949,6f225b641c5b0708 ;;
  *) L= ;;
esac
[ -n "$L" ] && export VICTORY_SKIP_PIPELINES="${VICTORY_SKIP_PIPELINES:+$VICTORY_SKIP_PIPELINES,}$L"
avail=$(awk '/MemAvailable/{print int($2/1024)}' /proc/meminfo)
kept=$(sudo -n cat /sys/kernel/debug/ttm/page_pool 2>/dev/null | awk '/^total/{for(i=1;i<NF;i++) if($(i+1)=="of"){print int($i/256); exit}}')
avail=$((avail+${kept:-0}))
cap=$((avail-${KEEP_FREE:-8192}))
if (( cap < 2048 )); then
  if [ "$mode" != play ]; then echo "not enough free memory: $avail MiB available"; exit 1; fi
  cap=2048
fi
if [ ! -f /proc/self/fd/1 ]; then
  log=$state/run/$mode-$(date +%Y%m%d-%H%M%S).log
  ln -sfn "$log" "$state/run/last.log"
  exec > >(tee "$log") 2>&1
fi
echo "Runtime: ${PROTON_DIR:-$WINE_BIN} | Binary: $exe"
cd "$root"
case "$mode" in
  shaders) args=(shaders "$(win "$GAME/shaders.rpf")");;
  warm) args=(warm --used); if [ -n "${WARM_ARGS:-}" ]; then read -r -a warm_extra <<<"$WARM_ARGS"; args+=("${warm_extra[@]}"); fi;;
  warm-all) args=(warm); if [ -n "${WARM_ARGS:-}" ]; then read -r -a warm_extra <<<"$WARM_ARGS"; args+=("${warm_extra[@]}"); fi;;
  play) args=(run "$(win "$GAME/game_scarlett_master.exe")" --execute --console "${CONSOLE:-series-x}");;
esac
if [ "${VICTORY_NO_SYSTEMD:-0}" = 1 ]; then
  # A Punktfunk library launch runs as the host's own child, so the host can
  # see the game window and end the title with the session: no systemd-run
  # scope between them (a scope would put the game outside its process tree).
  exec unshare -rnm --propagation private "$root/tools/play-wine.sh" "$exe" "${args[@]}"
fi
exec systemd-run --user --scope --collect -q --unit "um-$mode-$$" -p "MemoryMax=${cap}M" -p MemorySwapMax=2G -- \
  unshare -rnm --propagation private "$root/tools/play-wine.sh" "$exe" "${args[@]}"
