#!/usr/bin/env bash
# Restore the title's save files from a backup made with tools/backup-saves.sh
# (or any copy of local/data/7952987A/saves).
#
# The game MUST be closed; a running title holds the slots open and will
# overwrite them again when it saves or exits.
#
# Usage:
#   tools/restore-saves.sh [--yes] [backup-dir]
#
#   backup-dir defaults to the newest directory in
#   /home/zezic/Work/GTA/save-backups and /tmp/opencode/saves-backup-*.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/local/data/7952987A/saves"
yes=0

if [ "${1:-}" = "--yes" ]; then yes=1; shift; fi
src="${1:-}"

if [ -z "$src" ]; then
    src=$(ls -1dt /home/zezic/Work/GTA/save-backups/* /tmp/opencode/saves-backup-* 2>/dev/null \
          | while read -r d; do [ -d "$d" ] && { echo "$d"; break; }; done)
fi
if [ -z "$src" ] || [ ! -d "$src" ]; then
    echo "no backup directory found; pass one explicitly" >&2
    exit 1
fi

if pgrep -fa 'victory\.exe|wine.*victory' >/dev/null; then
    echo "the title is still running; quit it from its pause menu first" >&2
    exit 1
fi

echo "restoring: $src"
echo "into:      $dest"
if [ "$yes" -ne 1 ]; then
    read -r -p "replace the current saves? [y/N] " a
    [ "$a" = y ] || [ "$a" = Y ] || { echo "aborted"; exit 1; }
fi

# Keep the saves that are being replaced, so a wrong pick can be undone.
if [ -d "$dest" ]; then
    keep="$root/local/data/7952987A/saves.replaced-$(date +%Y%m%d-%H%M%S)"
    cp -a "$dest" "$keep"
    echo "current saves kept at $keep"
fi

rm -rf "$dest"
mkdir -p "$(dirname "$dest")"
cp -a "$src" "$dest"
chmod -R u+rwX "$dest"
echo "restored $(find "$dest" -type f | wc -l) files"
