#!/bin/sh
# Experiment E1: is the count of a guest's work exact on this CPU?
#
#   scripts/e1.sh path/to/detvm
#
# A guest whose work is known from its listing, to the instruction, runs round after round.
# After each round the monitor reads two counters, instructions and conditional branches,
# and compares both with the listing. One wrong round in any step fails the experiment.
#
# The steps, each a condition the milestone names:
#
#   1. quiet        every fast core runs a guest, and nothing else is asked of the host
#   2. disturbed    a counter interrupt on the guest's own core every 50,000 cycles, a second
#                   thread on that core that wakes 2,000 times a second, and the guest's
#                   memory taken away every third round
#   3. loaded       a busy loop on every CPU of the machine and two loops that copy memory,
#                   while guests run on half the fast cores
#   4. small cores  where the machine has them. Reported, and not part of the verdict:
#                   detvm puts no guest there
#   5. the leak     the counters also run in the host. This step must come out NOT exact
#
#   E1_ROUNDS=100000   rounds per core in steps 1 to 3 (default 2,000: a few minutes in all)
#   E1_SPINS=1000000   loops in a round (default 1,000,000: fifteen million instructions)
#
# The numbers of 2026-12-02 on the reference box, from runs of 50,000 and 100,000 rounds a
# core, are in docs/m4-guest-work-counter.md. Run this again after a reboot, a new microcode or a new
# kernel: a result belongs to all three.
set -u

detvm="${1:?usage: e1.sh path/to/detvm}"
rounds="${E1_ROUNDS:-2000}"
spins="${E1_SPINS:-1000000}"
size="--spins $spins --length 1048576 --pages 512"
failed=0

echo "=== host"
"$detvm" host || exit 2
cores="$("$detvm" cores)" || exit 2

# step <name> <expected status> <arguments of detvm count...>
step() {
    name="$1"
    expected="$2"
    shift 2
    echo "=== $name"
    "$detvm" count "$@"
    status=$?
    if [ "$status" -eq "$expected" ]; then
        echo "ok: $name"
    else
        echo "FAILED: $name (exit status $status, expected $expected)"
        failed=1
    fi
}

# Every core detvm would put a guest on, and every second one of them.
all=""
half=""
n=0
for core in $cores; do
    n=$((n + 1))
    all="$all${all:+,}$core"
    [ $((n % 2)) -eq 1 ] && half="$half${half:+,}$core"
done

# $size is left unquoted where it is used: it is several words.
step "1. quiet, a guest on each of CPUs $all" 0 --cpu "$all" --rounds "$rounds" $size

step "2. disturbed on the guest's own core, CPUs $half" 0 --cpu "$half" --rounds "$rounds" $size \
    --storm 50000 --neighbour 2000 --forget-every 3

# Half the fast cores get a guest. The load goes wherever the host's scheduler puts it: on
# the guests' cores, on the other thread of each, and everywhere else.
load=""
trap 'kill $load 2>/dev/null; wait 2>/dev/null' EXIT INT TERM
count="$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 2)"
i=0
while [ "$i" -lt "$count" ]; do
    sh -c 'while :; do :; done' &
    load="$load $!"
    i=$((i + 1))
done
for _ in 1 2; do
    sh -c 'while :; do dd if=/dev/zero of=/dev/null bs=1M count=4096 2>/dev/null; done' &
    load="$load $!"
done
echo "load: $count busy loops and 2 memory loops are running"
step "3. loaded: the host busy on every CPU, guests on CPUs $half" 0 --cpu "$half" --rounds "$rounds" $size
kill $load 2>/dev/null
wait 2>/dev/null
load=""

small="$(head -n 1 /sys/devices/cpu_atom/cpus 2>/dev/null | sed 's/[-,].*//')"
if [ -n "$small" ]; then
    echo "=== 4. a small core (CPU $small), reported only"
    "$detvm" count --cpu "$small" --rounds 2000 --spins 100000 --length 1048576 --pages 512 \
        --storm 50000 --neighbour 2000 --forget-every 3 --keep 2
    echo "note: a small core's result does not decide the verdict. detvm runs no guest there."
else
    echo "=== 4. this machine has one kind of core"
fi

step "5. planted leak: the counters run in the host too" 1 --rounds 20 --leak host-work --keep 2

if [ "$failed" -eq 0 ]; then
    echo "=== E1: exact in every step, and the planted leak was seen"
else
    echo "=== E1: FAILED"
fi
exit "$failed"
