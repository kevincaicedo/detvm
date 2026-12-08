#!/usr/bin/env bash
# Runs detvm against real KVM on a machine that has none, such as a Mac.
#
# QEMU emulates a whole x86-64 computer in software, including AMD's virtualization
# instructions (SVM). A Linux kernel boots inside it, with KVM, and detvm's static Linux
# binaries run there against a real /dev/kvm:
#
#     this machine > QEMU (emulated x86-64) > Linux + KVM > detvm > the guest
#
# The test machine's kernel is Linux with the detvm patch, which lets detvm supply the
# guest's time-stamp counter. So the rig is also where the patch is tried before it goes
# anywhere near a real machine. RIG_KERNEL=stock boots Alpine Linux's kernel instead, with
# stock KVM, to see what detvm does on a host without the patch. RIG_KERNEL=host boots the
# kernel of the machine this script runs on, with the patched KVM modules that
# host/modules/build.sh made for it: the very files that host/modules/load.sh would load,
# tried here first, where a mistake costs nothing.
#
# What this proves: detvm drives the KVM interface correctly, on AMD's side of KVM, and the
# patch does what it says there.
# What it cannot prove: anything about Intel VT-x, hardware counters, timing or speed. For
# those, run scripts/test-kvm.sh on the Linux reference box.
#
# RIG_ACCEL=kvm is for a Linux machine that has KVM itself. The test machine then runs on
# that machine's own CPU and not on an emulated one, with its virtualization passed
# through ("nested"), so on an Intel machine the test machine's KVM is Intel's side of
# KVM. That is the one place where the second part of the patch, which is for Intel only,
# can be tried without loading it into a running kernel. The test machine still has no
# hardware counters.
#
# Needs: qemu-system-x86_64, curl, perl, and the Rust toolchain of this repository. busybox,
# and the stock kernel, come from Alpine Linux and are cached in .cache.
#
# The guest kernel and the rig's kernel must have been built once (guest/kernel/build.sh and
# host/rig-kernel/build.sh, which need Docker). The guest of milestone M6 goes in too when
# guest/redis/build.sh and guest/disk/build.sh have been run.
#
#   RIG_KERNEL=stock       boot Alpine's kernel, whose KVM has no detvm patch
#   RIG_KERNEL=host        boot this machine's own kernel (Ubuntu) with the patched modules
#                          from host/out/modules-<release>/
#   RIG_FLAT_ONLY=1        run only the checks that need no kernel
#   RIG_SCRIPT=<file>      run this shell script in the test machine, in place of the checks.
#                          It finds detvm at /rig/detvm and the guest in /rig/guest.
#   RIG_CMDLINE=<words>    more words for the test machine's kernel command line, such as
#                          rig.only=tests or rig.only=cli
#   RIG_CPU=<model>        the CPU that QEMU emulates (default max). EPYC,+svm is an AMD Zen,
#                          which a Linux guest treats differently from the default
#   RIG_ACCEL=kvm          run the test machine on this machine's CPU, through its KVM, and
#                          not on an emulated one (default tcg: emulated)
#   RIG_TIMEOUT=<seconds>  give up after this long (default 2400)
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
cache="${DETVM_CACHE:-$repo/.cache}/rig"
target="x86_64-unknown-linux-musl"
timeout_seconds="${RIG_TIMEOUT:-2400}"
flat_only="${RIG_FLAT_ONLY:-0}"
rig_kernel="${RIG_KERNEL:-patched}"
cmdline="${RIG_CMDLINE:-}"
accel="${RIG_ACCEL:-tcg}"
case "$accel" in
    tcg)
        cpu="${RIG_CPU:-max}"
        # The emulated CPU is AMD's.
        kvm_module=kvm_amd
        ;;
    kvm)
        [ -r /dev/kvm ] && [ -w /dev/kvm ] \
            || { echo "qemu-rig: RIG_ACCEL=kvm needs /dev/kvm on this machine" >&2; exit 2; }
        cpu="${RIG_CPU:-host}"
        if grep -q -w vmx /proc/cpuinfo; then kvm_module=kvm_intel; else kvm_module=kvm_amd; fi
        ;;
    *)
        echo "qemu-rig: RIG_ACCEL is tcg or kvm, not $accel" >&2
        exit 2
        ;;
esac

for tool in qemu-system-x86_64 curl perl cargo; do
    command -v "$tool" >/dev/null || { echo "qemu-rig: missing tool: $tool" >&2; exit 2; }
done
if [ "$flat_only" != 1 ] && [ ! -f "$repo/guest/out/vmlinux" ]; then
    echo "qemu-rig: guest/out/vmlinux is missing. Build it once with guest/kernel/build.sh" >&2
    echo "          (needs Docker), or set RIG_FLAT_ONLY=1 to skip the Linux boot." >&2
    exit 2
fi

mkdir -p "$cache"
busybox_apk="$(sh "$repo/scripts/alpine-package.sh" busybox-static)"

case "$rig_kernel" in
    patched)
        # Linux with the detvm patch and KVM built in: one file, and no modules to load.
        kernel_image="$repo/host/out/rig-bzImage"
        kernel_dir=""
        if [ ! -f "$kernel_image" ]; then
            echo "qemu-rig: host/out/rig-bzImage is missing. Build it once with" >&2
            echo "          host/rig-kernel/build.sh (needs Docker), or set RIG_KERNEL=stock" >&2
            echo "          to boot a kernel whose KVM has no detvm patch." >&2
            exit 2
        fi
        ;;
    stock)
        kernel_apk="$(sh "$repo/scripts/alpine-package.sh" linux-virt)"
        kernel_dir="$cache/$(basename "$kernel_apk" .apk)"
        kernel_image="$kernel_dir/vmlinuz"
        ;;
    host)
        # This machine's kernel, from its package: the installed image in /boot is for root
        # only. And the modules that KVM is made of here, in the order they load, with the
        # patched ones in place of the kernel's own.
        release="$(uname -r)"
        patched_modules="$repo/host/out/modules-$release"
        host_cache="${DETVM_CACHE:-$repo/.cache}/host/$release"
        kernel_dir=""
        kernel_image="$host_cache/vmlinuz"
        for tool in apt-get dpkg-deb zstd modprobe; do
            command -v "$tool" >/dev/null \
                || { echo "qemu-rig: RIG_KERNEL=host needs $tool (it knows Ubuntu only)" >&2; exit 2; }
        done
        if [ ! -f "$patched_modules/kvm.ko" ]; then
            echo "qemu-rig: $patched_modules/kvm.ko is missing. Build the modules first:" >&2
            echo "          host/modules/build.sh" >&2
            exit 2
        fi
        if [ ! -f "$kernel_image" ]; then
            mkdir -p "$host_cache/image"
            (cd "$host_cache/image" && apt-get download "linux-image-$release" >&2)
            dpkg-deb --fsys-tarfile "$host_cache/image"/linux-image-*.deb \
                | tar -xO "./boot/vmlinuz-$release" > "$kernel_image.part"
            mv "$kernel_image.part" "$kernel_image"
        fi
        ;;
    *)
        echo "qemu-rig: RIG_KERNEL is patched, stock or host, not $rig_kernel" >&2
        exit 2
        ;;
esac

# Unpack the stock kernel and the modules KVM needs. An .apk is a gzip-compressed tar file.
if [ -n "$kernel_dir" ] && [ ! -f "$kernel_dir/vmlinuz" ]; then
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

# Build detvm and the KVM tests as static Linux programs. The tests are those of the
# crates that have tests under KVM: detvm-kvm, since M7 detvm-snap, and since M8
# detvm-explore. Of detvm-explore only `commands` goes in. Its other file, `search`, runs
# campaigns on machines made of arithmetic with eight busy threads: no KVM in it, and many
# minutes of it on the test machine's one emulated CPU. `cargo test` runs it anywhere.
echo "qemu-rig: building for $target" >&2
cd "$repo"
cargo build --release --locked --target "$target" -p detvm
# Without colour: the names are read from cargo's own lines, and a host that asks cargo for
# colour (CARGO_TERM_COLOR=always, as the CI workflow does) would put codes in front of them.
test_binaries="$(
    cargo test --color never --release --locked --target "$target" -p detvm-kvm -p detvm-snap -p detvm-explore --no-run 2>&1 \
        | sed -n 's|^ *Executable tests/\(.*\)\.rs (\(.*\))$|\1 \2|p' | { grep -v '^search ' || true; }
)"
[ -n "$test_binaries" ] || { echo "qemu-rig: could not find the test binaries" >&2; exit 2; }

# The test machine's whole file system: an archive the kernel unpacks into memory at boot.
root="$cache/root"
rm -rf "$root"
mkdir -p "$root/bin" "$root/lib/modules" "$root/rig/tests"
cp "$here/init" "$root/init"
tar -xzOf "$busybox_apk" bin/busybox.static 2>/dev/null > "$root/bin/busybox"
if [ -n "$kernel_dir" ]; then
    cp "$kernel_dir"/*.ko "$root/lib/modules/"
fi
if [ "$rig_kernel" = host ]; then
    # The modules that KVM needs for the test machine's CPU. modprobe lists them in loading
    # order. `order` tells the test machine's init what to load.
    modprobe --show-depends -S "$release" "$kvm_module" | sed -n 's/^insmod \([^ ]*\).*/\1/p' \
        | while read -r module; do
            name="$(basename "$module" .zst)"
            if [ -f "$patched_modules/$name" ]; then
                cp "$patched_modules/$name" "$root/lib/modules/$name"
            else
                zstd -dcq "$module" > "$root/lib/modules/$name"
            fi
            echo "$name" >> "$root/lib/modules/order"
        done
    grep -q -x "$(echo "$kvm_module" | tr _ -).ko" "$root/lib/modules/order" \
        || { echo "qemu-rig: could not work out which modules $kvm_module needs" >&2; exit 2; }
fi
cp "target/$target/release/detvm" "$root/rig/detvm"
cp "$repo/scripts/cli-checks.sh" "$root/rig/cli-checks.sh"
while read -r name path; do
    cp "$path" "$root/rig/tests/$name"
done <<< "$test_binaries"
if [ "$flat_only" != 1 ]; then
    sh "$repo/guest/initramfs/build.sh" >&2
    mkdir -p "$root/rig/guest"
    cp "$repo/guest/out/vmlinux" "$repo/guest/out/initramfs.cpio" "$root/rig/guest/"
    # The second guest, of milestone M6, when its two files made in a container are there:
    # the Redis server, and the disk a node starts with. Without them the checks leave that
    # part out and say so.
    if [ -f "$repo/guest/out/redis-server" ] && [ -f "$repo/guest/out/dst.ko" ] \
        && [ -f "$repo/guest/out/disk.img" ]; then
        sh "$repo/guest/redis/initramfs.sh" >&2
        cp "$repo/guest/out/redis.cpio" "$repo/guest/out/disk.img" "$root/rig/guest/"
    else
        echo "qemu-rig: guest/out/redis-server, dst.ko or disk.img is missing, so the checks of" >&2
        echo "          milestone M6 that need the second guest are left out." >&2
    fi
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
# On this machine's own CPU the test machine stays on one core, a fast one, as every guest
# of detvm's does. A CPU with two kinds of core keeps the vector registers' "in use" marks
# differently on each kind (milestone M2). A test machine that the host moves from one kind
# to the other in the middle of a check then sees two states for one guest, and the check
# fails for a reason that is this machine's. Tried in M7: moved between a fast core and a
# small one fifty times a second, eleven tests fail in that one piece of state; moved
# between two fast cores, none does.
pin=()
if [ "$accel" = kvm ] && command -v taskset > /dev/null 2>&1; then
    core="$("target/$target/release/detvm" cores 2> /dev/null | awk '{ print $NF; exit }')"
    if [ -n "$core" ]; then
        pin=(taskset -c "$core")
        echo "qemu-rig: the test machine is kept on CPU $core" >&2
    fi
fi

echo "qemu-rig: booting the test machine (cpu: $cpu, accel: $accel, kernel: $rig_kernel)" >&2
log="$cache/last-run.log"
set +e
perl -e 'alarm shift; exec @ARGV' "$timeout_seconds" \
    ${pin[@]+"${pin[@]}"} \
    qemu-system-x86_64 \
        -machine q35 -accel "$accel" -cpu "$cpu" -smp 1 -m 2048 \
        -nodefaults -display none -monitor none -serial stdio -no-reboot \
        -kernel "$kernel_image" \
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
