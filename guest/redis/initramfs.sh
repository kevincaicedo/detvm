#!/bin/sh
# Builds the initramfs of the guest that runs a test on several nodes: the agent as the
# first program, the channel to the monitor, the Redis server and its client, a small
# program that tries io_uring, a program with a bug planted in it (milestone M8), the toy
# servers and the probes of milestone M9, busybox, and the plans of the tests.
#
#   guest/redis/initramfs.sh
#
# Writes guest/out/redis.cpio, and guest/out/infinity.cpio when guest/infinity/build.sh has
# left a server of InfinityDB in guest/out. Needs the Rust toolchain of this repository, and three files
# that other scripts make once, with Docker: guest/out/dst.ko (guest/kernel/build.sh),
# guest/out/redis-server (guest/redis/build.sh), and for the runs themselves
# guest/out/disk.img (guest/disk/build.sh).
set -eu

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
out="$repo/guest/out"
root="$out/redis-root"

for needed in dst.ko redis-server; do
    if [ ! -f "$out/$needed" ]; then
        echo "guest/out/$needed is missing. guest/kernel/build.sh makes dst.ko, and guest/redis/build.sh makes redis-server (both need Docker)." >&2
        exit 2
    fi
done

# The same busybox as the first initramfs: one exact file.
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

guest_target="x86_64-unknown-linux-musl"
(cd "$repo" && cargo build --quiet --profile guest --locked --target "$guest_target" \
    -p detvm-guest-agent -p detvm-guest-workload -p detvm-guest-uring -p detvm-guest-planted \
    -p detvm-guest-faulty)
built="$repo/target/$guest_target/guest"

rm -rf "$root"
mkdir -p "$root/bin" "$root/lib" "$root/etc/detvm" "$root/data"
tar -xzOf "$busybox_apk" bin/busybox.static 2>/dev/null > "$root/bin/busybox"
cp "$built/agent" "$root/init"
cp "$built/workload" "$root/bin/workload"
cp "$built/uring" "$root/bin/uring"
cp "$built/planted" "$root/bin/planted"
cp "$built/faulty" "$root/bin/faulty"
cp "$out/redis-server" "$root/bin/redis-server"
cp "$out/dst.ko" "$root/lib/dst.ko"
cp "$here/etc/redis.conf" "$root/etc/redis.conf"
cp "$here"/etc/*.plan "$here/etc/file.sh" "$repo"/guest/planted/etc/*.plan \
    "$repo"/guest/faulty/etc/*.plan "$repo"/guest/faulty/etc/*.sh "$root/etc/detvm/"
chmod 755 "$root/init" "$root/bin/busybox" "$root/bin/workload" "$root/bin/uring" \
    "$root/bin/planted" "$root/bin/faulty" "$root/bin/redis-server"
chmod 644 "$root/lib/dst.ko" "$root/etc/redis.conf" "$root"/etc/detvm/*

sh "$repo/scripts/mkcpio.sh" "$root" > "$out/redis.cpio"

# A second archive, with a database that is not this repository's. guest/infinity/build.sh
# leaves InfinityDB's server in guest/out/infinityd. When it is there, the same files and
# that server and its plan go into guest/out/infinity.cpio. redis.cpio does not change.
if [ -f "$out/infinityd" ]; then
    cp "$out/infinityd" "$root/bin/infinityd"
    cp "$repo"/guest/infinity/etc/*.plan "$root/etc/detvm/"
    chmod 755 "$root/bin/infinityd"
    chmod 644 "$root"/etc/detvm/*.plan
    sh "$repo/scripts/mkcpio.sh" "$root" > "$out/infinity.cpio"
fi
rm -rf "$root"
echo "guest initramfs: the agent has sha256 $(sha256 "$built/agent")"
echo "guest initramfs: the workload has sha256 $(sha256 "$built/workload")"
echo "guest initramfs: the planted bug has sha256 $(sha256 "$built/planted")"
echo "guest initramfs: the faulty programs have sha256 $(sha256 "$built/faulty")"
echo "guest initramfs: $out/redis.cpio ($(wc -c < "$out/redis.cpio" | tr -d ' ') bytes, sha256 $(sha256 "$out/redis.cpio"))"
if [ -f "$out/infinity.cpio" ] && [ -f "$out/infinityd" ]; then
    echo "guest initramfs: $out/infinity.cpio ($(wc -c < "$out/infinity.cpio" | tr -d ' ') bytes, sha256 $(sha256 "$out/infinity.cpio"))"
fi
