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

echo "=== building the detvm command and the guest"
cargo build --release --locked -p detvm
if [ ! -f guest/out/vmlinux ]; then
    echo "guest/out/vmlinux is missing. Build it once with guest/kernel/build.sh (needs Docker)." >&2
    exit 2
fi
sh guest/initramfs/build.sh
# The second guest, of milestone M6: the agent, a Redis server and its client, and the disk
# a node starts with. Three of its files are made in a container, once.
for needed in dst.ko redis-server disk.img; do
    if [ ! -f "guest/out/$needed" ]; then
        echo "guest/out/$needed is missing. guest/kernel/build.sh makes dst.ko, guest/redis/build.sh" >&2
        echo "redis-server and guest/disk/build.sh disk.img (all need Docker)." >&2
        exit 2
    fi
done
sh guest/redis/initramfs.sh
# Whether KVM here has the detvm patch (host/README.md). Without it the tests above and the
# checks below still run, and leave out everything that needs the monitor's clock in a guest.
patched=0
target/release/detvm host | grep -q '^counter: virtual' && patched=1
# Whether this machine can count a guest's work: a real CPU with hardware counters. Without
# them every guest runs on the clock that exits move, and the checks of W are left out.
counted=0
target/release/detvm host | grep -q '^work: counted' && counted=1
# Whether it can stop a guest at an exact count of that work: the second part of the patch,
# on a machine that counts. Without it the checks of milestone M5 are left out.
exact=0
target/release/detvm host | grep -q '^stops: exact' && exact=1

echo "=== the host's settings"
# For the record of the run. What the host is set to does not decide whether the checks pass.
sh scripts/host-check.sh target/release/detvm || true

echo "=== the detvm command"
sh scripts/cli-checks.sh target/release/detvm guest/out

echo "=== the hostile twin: other cores, and the host under load"
sh scripts/hostile-twin.sh target/release/detvm guest/out

if [ "$exact" -eq 1 ]; then
    echo "=== seeded preemption: twenty seeds, two boots each, the host under load"
    # The milestone's hundred seeds are this script with its default, SEEDS=100.
    SEEDS=20 sh scripts/preempt-seeds.sh target/release/detvm guest/out
fi

if [ "$patched" -eq 1 ]; then
    echo "=== the Redis workload: ten seeds, two runs each, the host under load"
    # The milestone's hundred seeds are this script with its default, SEEDS=100.
    SEEDS=10 sh scripts/redis-seeds.sh target/release/detvm guest/out
fi

if [ "$patched" -eq 1 ]; then
    echo "=== snapshots under the Redis workload: cost, planted leaks, rewind and branches"
    # Three seeds, each also preempted, and eight branches. The third seed is kept in: its
    # preempted run is the one that found a hole. The milestone's run was SEEDS=20.
    SEEDS=3 sh scripts/snapshots.sh target/release/detvm guest/out
fi

if [ "$patched" -eq 1 ] && [ "$exact" -eq 1 ]; then
    echo "=== campaigns on a planted race: how rare it is, one seed is one campaign, the search, the recipes"
    # Three campaign seeds, and a thousand runs to say how rare the race is. The milestone's
    # run is this script with its defaults: twenty seeds and ten thousand runs.
    CAMPAIGNS=3 RUNS=1000 BOOT_RUNS=100 sh scripts/explore.sh target/release/detvm guest/out
fi

if [ "$patched" -eq 1 ] && [ "$exact" -eq 1 ]; then
    echo "=== faults: every kind, one schedule is one run, the power cut and the unsynced write, torn writes"
    # In short. The milestone's run is this script with its defaults: a hundred runs of the
    # schedule with every kind of fault, twenty replays, and ten thousand runs of the server
    # that syncs first. InfinityDB is a guest only where guest/infinity/build.sh was run.
    SAME=16 SAME_CAMPAIGNS=1 SAME_RUNS=40 REPLAYS=4 SEEDS=300 TORN_SEEDS=12 INFINITY_RUNS=100 \
        sh scripts/faults.sh target/release/detvm guest/out
fi

if [ "$patched" -eq 1 ] && [ "$exact" -eq 1 ]; then
    echo "=== all checks passed"
elif [ "$patched" -eq 1 ] && [ "$counted" -eq 1 ]; then
    echo "=== all checks passed that a host can run which cannot stop a guest at an exact count"
    echo "    of its work. Guests got what was due to them at their next exit, and the checks of"
    echo "    the precise stop were left out, so this run does not count for a milestone from M5"
    echo "    on. Build and load the patched KVM modules again: host/README.md"
elif [ "$patched" -eq 1 ]; then
    echo "=== all checks passed that a host without hardware counters can run."
    echo "    Guests ran on the clock that exits move, and the checks of the guest's work were"
    echo "    left out, so this run does not count for a milestone from M4 on."
else
    echo "=== all checks passed that a host without the detvm patch can run."
    echo "    The checks of time were left out, so this run does not count for a milestone."
    echo "    Load the patched KVM modules first: host/README.md"
fi
