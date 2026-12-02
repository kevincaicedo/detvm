#!/bin/sh
# Builds the guest's initramfs: busybox and one script, as a plain cpio archive.
#
#   guest/initramfs/build.sh
#
# Writes guest/out/initramfs.cpio. Needs curl.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="$repo/guest/out"
root="$out/initramfs-root"

busybox_apk="$(sh "$repo/scripts/alpine-package.sh" busybox-static)"

rm -rf "$root"
mkdir -p "$root/bin"
# An .apk is a gzip-compressed tar file.
tar -xzOf "$busybox_apk" bin/busybox.static 2>/dev/null > "$root/bin/busybox"
cp "$here/init" "$root/init"
chmod 755 "$root/init" "$root/bin/busybox"

# The kernel unpacks this archive into memory and runs /init.
sh "$repo/scripts/mkcpio.sh" "$root" > "$out/initramfs.cpio"
rm -rf "$root"
if command -v sha256sum >/dev/null; then sum="$(sha256sum "$out/initramfs.cpio")"; else sum="$(shasum -a 256 "$out/initramfs.cpio")"; fi
echo "guest initramfs: $out/initramfs.cpio ($(basename "$busybox_apk" .apk), $(wc -c < "$out/initramfs.cpio" | tr -d ' ') bytes, sha256 ${sum%% *})"
