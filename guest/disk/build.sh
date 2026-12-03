#!/bin/sh
# Makes the disk a node of a test starts with, in a container, and writes it to guest/out/:
# an empty ext4 file system with a journal, the same bytes on every build.
#
#   guest/disk/build.sh
#
# Needs Docker. A run never changes this file: what it writes stays in memory, and
# `detvm boot --disk-out DIR` writes the disk as it is at the end to a new file.
set -eu

DISK_MIB="${DISK_MIB:-64}"

here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../out"
mkdir -p "$out"

docker build \
    --build-arg "DISK_MIB=$DISK_MIB" \
    --build-arg "BUILD_ID=${BUILD_ID:-0}" \
    --output "type=local,dest=$out/disk-$DISK_MIB" \
    "$here"

cp "$out/disk-$DISK_MIB/disk.img" "$out/disk.img"
if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/disk.img")"; else sum="$(shasum -a 256 "$out/disk.img")"; fi
echo "guest disk: $out/disk.img (ext4, $DISK_MIB MiB, sha256 ${sum%% *})"
