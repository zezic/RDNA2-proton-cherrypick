#!/usr/bin/env bash
# Copy the title's save files to a timestamped backup directory.
#
# Usage:
#   tools/backup-saves.sh [label]
#
# The copy is made with -a, so the manifest files stay consistent. Safe to run
# while the game is open, but a checkpoint that is being written right then can
# come out torn; run it after a save/quit for the cleanest copy.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/local/data/7952987A/saves"
label=${1:-saves}
dest="/home/zezic/Work/GTA/save-backups/${label}-$(date +%Y%m%d-%H%M%S)"

if [ ! -d "$src" ]; then
    echo "no saves at $src" >&2
    exit 1
fi

mkdir -p "$(dirname "$dest")"
cp -a "$src" "$dest"
echo "backed up $(find "$dest" -type f | wc -l) files to $dest"
