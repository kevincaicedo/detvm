#!/bin/sh
# Swaps this machine's KVM modules for the ones host/modules/build.sh built, which have the
# detvm patch. Needs root.
#
#   sudo host/modules/load.sh           load the patched modules
#   sudo host/modules/load.sh --stock   go back to the modules the kernel came with
#
# Nothing is installed anywhere: the patched modules are loaded from host/out/, and a reboot
# brings the stock ones back.
#
# Every virtual machine on this computer runs on these modules. So none may be running when
# they are swapped, and the script refuses when one is. Loading modules that the kernel's
# maker did not build marks the kernel as "tainted" in its log until the next boot. That has
# no effect on how the machine runs.
set -eu

want=patched
[ "${1:-}" = "--stock" ] && want=stock

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
kernel="$(uname -r)"
dir="$repo/host/out/modules-$kernel"

say() { echo "kvm modules: $*" >&2; }
die() { say "$*"; exit 2; }

[ "$(id -u)" = 0 ] || die "this needs root. Run: sudo $0 ${1:-}"

if grep -q -w vmx /proc/cpuinfo; then
    vendor=intel
elif grep -q -w svm /proc/cpuinfo; then
    vendor=amd
else
    die "this CPU offers no virtualization"
fi
module="kvm_$vendor"
file="kvm-$vendor.ko"

if [ "$want" = patched ]; then
    for name in kvm.ko "$file"; do
        [ -f "$dir/$name" ] \
            || die "$dir/$name is missing. Build first, without root: host/modules/build.sh"
    done
fi

# How many users a loaded module has, or nothing when it is not loaded.
users() { cat "/sys/module/$1/refcnt" 2>/dev/null || true; }

# A running virtual machine holds the CPU maker's module. A program that has /dev/kvm open
# holds `kvm` itself, beyond the one user that the maker's module is.
if [ -n "$(users "$module")" ] && [ "$(users "$module")" != 0 ]; then
    die "KVM is in use: a virtual machine is running (QEMU, Firecracker, a detvm run). Stop it first."
fi
expected=0
[ -n "$(users "$module")" ] && expected=1
if [ -n "$(users kvm)" ] && [ "$(users kvm)" != "$expected" ]; then
    die "a program has /dev/kvm open. Stop it first."
fi

# Options that /etc/modprobe.d gives a module. modprobe applies them by itself, and insmod
# has to be told.
options_for() { modprobe --showconfig 2>/dev/null | sed -n "s/^options $1 //p" | paste -sd' ' -; }

unload() {
    for name in kvm_intel kvm_amd kvm; do
        if [ -d "/sys/module/$name" ]; then
            rmmod "$name" || return 1
        fi
    done
}

stock_back() {
    unload || true
    modprobe "$module" || say "could not load the stock modules either. A reboot restores them."
}

unload || { stock_back; die "could not unload the running modules"; }

if [ "$want" = stock ]; then
    modprobe "$module" || die "could not load the stock modules. A reboot restores them."
    say "the modules this kernel came with are loaded again"
    exit 0
fi

modprobe -q irqbypass || true
# shellcheck disable=SC2046 # The options are separate words on purpose.
if insmod "$dir/kvm.ko" $(options_for kvm) && insmod "$dir/$file" $(options_for "$module"); then
    say "loaded the patched modules from $dir"
else
    say "loading failed. Putting the stock modules back."
    stock_back
    exit 1
fi

# The device file is made again, with its permissions, by udev.
udevadm settle 2>/dev/null || true
[ -c /dev/kvm ] || die "/dev/kvm did not appear"
say "to check: detvm host. To go back: sudo $0 --stock, or reboot."
