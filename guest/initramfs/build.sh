#!/bin/sh
# Builds the guest's initramfs as a plain cpio archive: busybox, one script, and two programs
# of our own. One prints what the CPUID instruction answers inside the guest. The other has
# two threads add to one number with no lock, and prints what is left of it.
#
#   guest/initramfs/build.sh
#
# Writes guest/out/initramfs.cpio. Needs curl and the Rust toolchain of this repository.
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="$repo/guest/out"
root="$out/initramfs-root"

# What runs in the guest is part of the experiment, so busybox is one exact file: this
# version, with this checksum. When Alpine replaces the package, this script stops and says
# so, and the two lines are changed on purpose.
busybox_version="1.37.0-r32"
busybox_sha256="97273277973f6290d6fa1aaf1480d21bef04f5c6ed176517e83ba8ad7129881a"

sha256() {
    if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

busybox_apk="$(sh "$repo/scripts/alpine-package.sh" busybox-static "$busybox_version")"
if [ "$(sha256 "$busybox_apk")" != "$busybox_sha256" ]; then
    echo "guest initramfs: $busybox_apk is not the file this script names (sha256 differs)." >&2
    exit 2
fi

# Our own programs: static Linux binaries, built with the linker inside the Rust toolchain,
# so this works on a Mac too. The `guest` profile strips them and links each as one unit, so
# that its bytes follow the code it runs and not the rest of the repository.
guest_target="x86_64-unknown-linux-musl"
(cd "$repo" && cargo build --quiet --profile guest --locked --target "$guest_target" \
    -p detvm-guest-cpuid -p detvm-guest-race)
cpuid_program="$repo/target/$guest_target/guest/detvm-guest-cpuid"
race_program="$repo/target/$guest_target/guest/detvm-guest-race"

rm -rf "$root"
mkdir -p "$root/bin"
# An .apk is a gzip-compressed tar file.
tar -xzOf "$busybox_apk" bin/busybox.static 2>/dev/null > "$root/bin/busybox"
cp "$cpuid_program" "$root/bin/cpuid"
cp "$race_program" "$root/bin/race"
cp "$here/init" "$root/init"
chmod 755 "$root/init" "$root/bin/busybox" "$root/bin/cpuid" "$root/bin/race"

# The kernel unpacks this archive into memory and runs /init.
sh "$repo/scripts/mkcpio.sh" "$root" > "$out/initramfs.cpio"
rm -rf "$root"
echo "guest initramfs: the cpuid program has sha256 $(sha256 "$cpuid_program")"
echo "guest initramfs: the race program has sha256 $(sha256 "$race_program")"
echo "guest initramfs: $out/initramfs.cpio ($(basename "$busybox_apk" .apk), $(wc -c < "$out/initramfs.cpio" | tr -d ' ') bytes, sha256 $(sha256 "$out/initramfs.cpio"))"
