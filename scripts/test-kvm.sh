#!/bin/sh
# Everything, on a Linux x86-64 machine with KVM: unit tests, the guests under KVM, and the
# detvm command. This is the run that counts for a milestone.
#
#   scripts/test-kvm.sh
set -eu

cd "$(dirname "$0")/.."

if [ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]; then
    echo "This script needs Linux on x86-64. On another machine use scripts/qemu-rig/run.sh." >&2
    exit 2
fi
if [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; then
    echo "/dev/kvm is missing, or this user may not open it (try: sudo usermod -aG kvm \$USER)." >&2
    exit 2
fi

echo "=== host"
uname -r
grep -m1 'model name' /proc/cpuinfo
# A result belongs to a CPU model and a microcode version (design, section 19).
grep -m1 'microcode' /proc/cpuinfo || true
grep -m1 -o -w -E 'vmx|svm' /proc/cpuinfo

echo "=== tests"
cargo test --workspace --release --locked

echo "=== the detvm command"
cargo build --release --locked -p detvm
if [ ! -f guest/out/vmlinux ]; then
    echo "guest/out/vmlinux is missing. Build it once with guest/kernel/build.sh (needs Docker)." >&2
    exit 2
fi
sh guest/initramfs/build.sh
# Whether KVM here has the detvm patch (host/README.md). Without it the tests above and the
# checks below still run, and leave out everything that needs the monitor's clock in a guest.
patched=0
target/release/detvm host | grep -q '^counter: virtual' && patched=1
sh scripts/cli-checks.sh target/release/detvm guest/out

echo "=== the hostile twin: other cores, and the host under load"
sh scripts/hostile-twin.sh target/release/detvm guest/out

if [ "$patched" -eq 1 ]; then
    echo "=== all checks passed"
else
    echo "=== all checks passed that a host without the detvm patch can run."
    echo "    The checks of time were left out, so this run does not count for a milestone."
    echo "    Load the patched KVM modules first: host/README.md"
fi
