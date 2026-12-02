#!/usr/bin/env bash
# Runs detvm against real KVM on a machine that has none, such as a Mac.
#
# QEMU emulates a whole x86-64 computer in software, including AMD's virtualization
# instructions (SVM). A stock Linux kernel boots inside it, loads its KVM modules, and
# detvm's static Linux binaries run there against a real /dev/kvm:
#
#     this machine > QEMU (emulated x86-64) > Linux + KVM > detvm > the guest
#
# What this proves: detvm drives the KVM interface correctly, on AMD's side of KVM.
# What it cannot prove: anything about Intel VT-x, hardware counters, timing or speed. For
# those, run scripts/test-kvm.sh on the Linux reference box.
#
# Needs: qemu-system-x86_64, curl, perl, and the Rust toolchain of this repository. The test
# machine's kernel and busybox come from Alpine Linux and are cached in .cache.
#
# The guest kernel must have been built once (guest/kernel/build.sh, which needs Docker).
#
#   RIG_FLAT_ONLY=1        run only the checks that need no kernel
#   RIG_SCRIPT=<file>      run this shell script in the test machine, in place of the checks.
#                          It finds detvm at /rig/detvm and the guest in /rig/guest.
#   RIG_CMDLINE=<words>    more words for the test machine's kernel command line, such as
#                          rig.only=tests or rig.only=cli
#   RIG_CPU=<model>        the CPU that QEMU emulates (default max). EPYC,+svm is an AMD Zen,
#                          which a Linux guest treats differently from the default
#   RIG_TIMEOUT=<seconds>  give up after this long (default 900)
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
cache="${DETVM_CACHE:-$repo/.cache}/rig"
target="x86_64-unknown-linux-musl"
timeout_seconds="${RIG_TIMEOUT:-900}"
flat_only="${RIG_FLAT_ONLY:-0}"
cmdline="${RIG_CMDLINE:-}"
cpu="${RIG_CPU:-max}"

for tool in qemu-system-x86_64 curl perl cargo; do
    command -v "$tool" >/dev/null || { echo "qemu-rig: missing tool: $tool" >&2; exit 2; }
done
if [ "$flat_only" != 1 ] && [ ! -f "$repo/guest/out/vmlinux" ]; then
    echo "qemu-rig: guest/out/vmlinux is missing. Build it once with guest/kernel/build.sh" >&2
    echo "          (needs Docker), or set RIG_FLAT_ONLY=1 to skip the Linux boot." >&2
    exit 2
fi

mkdir -p "$cache"
kernel_apk="$(sh "$repo/scripts/alpine-package.sh" linux-virt)"
busybox_apk="$(sh "$repo/scripts/alpine-package.sh" busybox-static)"

# Unpack the kernel and the modules KVM needs. An .apk is a gzip-compressed tar file.
kernel_dir="$cache/$(basename "$kernel_apk" .apk)"
if [ ! -f "$kernel_dir/vmlinuz" ]; then
    rm -rf "$kernel_dir.part"
    mkdir -p "$kernel_dir.part/unpacked"
    # The modules sit in a directory named after the kernel version. The names are looked up
    # in the archive's listing first: the tar of a Mac accepts a pattern as a file name, and
    # GNU tar does not.
    members="$(tar -tzf "$kernel_apk" 2>/dev/null | grep -E \
        '^(boot/vmlinuz-virt|lib/modules/[^/]+/kernel/(virt/lib/irqbypass|arch/x86/kvm/kvm(-amd|-intel)?)\.ko\.gz)$' \
        || true)"
    [ "$(grep -c . <<< "$members")" -eq 5 ] \
        || { echo "qemu-rig: the kernel package lacks the kernel or a KVM module" >&2; exit 2; }
    # shellcheck disable=SC2086 # One word per file name, and none of them has a space.
    tar -xzf "$kernel_apk" -C "$kernel_dir.part/unpacked" $members 2>/dev/null
    cp "$kernel_dir.part/unpacked/boot/vmlinuz-virt" "$kernel_dir.part/vmlinuz"
    find "$kernel_dir.part/unpacked/lib/modules" -name '*.ko.gz' | while read -r module; do
        gzip -dc "$module" > "$kernel_dir.part/$(basename "$module" .gz)"
    done
    rm -rf "$kernel_dir.part/unpacked"
    mv "$kernel_dir.part" "$kernel_dir"
fi

# Build detvm and the KVM tests as static Linux programs.
echo "qemu-rig: building for $target" >&2
cd "$repo"
cargo build --release --locked --target "$target" -p detvm
test_binaries="$(
    cargo test --release --locked --target "$target" -p detvm-kvm --no-run 2>&1 \
        | sed -n 's|^ *Executable tests/\(.*\)\.rs (\(.*\))$|\1 \2|p'
)"
[ -n "$test_binaries" ] || { echo "qemu-rig: could not find the test binaries" >&2; exit 2; }

# The test machine's whole file system: an archive the kernel unpacks into memory at boot.
root="$cache/root"
rm -rf "$root"
mkdir -p "$root/bin" "$root/lib/modules" "$root/rig/tests"
cp "$here/init" "$root/init"
tar -xzOf "$busybox_apk" bin/busybox.static 2>/dev/null > "$root/bin/busybox"
cp "$kernel_dir"/*.ko "$root/lib/modules/"
cp "target/$target/release/detvm" "$root/rig/detvm"
cp "$repo/scripts/cli-checks.sh" "$root/rig/cli-checks.sh"
while read -r name path; do
    cp "$path" "$root/rig/tests/$name"
done <<< "$test_binaries"
if [ "$flat_only" != 1 ]; then
    sh "$repo/guest/initramfs/build.sh" >&2
    mkdir -p "$root/rig/guest"
    cp "$repo/guest/out/vmlinux" "$repo/guest/out/initramfs.cpio" "$root/rig/guest/"
fi
if [ -n "${RIG_SCRIPT:-}" ]; then
    cp "$RIG_SCRIPT" "$root/rig/script.sh"
    cmdline="$cmdline rig.only=script"
fi
chmod 755 "$root/init" "$root/bin/busybox" "$root/rig/detvm" "$root/rig/tests"/*
sh "$repo/scripts/mkcpio.sh" "$root" | gzip > "$cache/initramfs.gz"
rm -rf "$root"

# Boot it. The default CPU, `max`, is every feature the emulator has, SVM included. The serial
# port is the console, and comes out on this terminal. perl's alarm stands in for `timeout`, which a Mac
# does not have.
echo "qemu-rig: booting the test machine (cpu: $cpu)" >&2
log="$cache/last-run.log"
set +e
perl -e 'alarm shift; exec @ARGV' "$timeout_seconds" \
    qemu-system-x86_64 \
        -machine q35 -accel tcg -cpu "$cpu" -smp 1 -m 2048 \
        -nodefaults -display none -monitor none -serial stdio -no-reboot \
        -kernel "$kernel_dir/vmlinuz" \
        -initrd "$cache/initramfs.gz" \
        -append "console=ttyS0 panic=-1 loglevel=4 $cmdline" \
    </dev/null | tee "$log"
set -e

# The log is a console's output: it can hold bytes that make grep take it for a binary file
# (-a reads it as text all the same), and its lines end with a carriage return.
result="$(grep -a '^RIG-RESULT: PASS' "$log" | tr -d '\r' || true)"
if [ -n "$result" ]; then
    echo "qemu-rig: ${result#RIG-RESULT: } (log: $log)" >&2
else
    echo "qemu-rig: FAIL (log: $log)" >&2
    exit 1
fi
