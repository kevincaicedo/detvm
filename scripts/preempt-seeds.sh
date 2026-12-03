#!/bin/sh
# Seeded preemption over many seeds: done-when 4 and 5 of milestone M5.
#
#   scripts/preempt-seeds.sh path/to/detvm <directory with vmlinux and initramfs.cpio>
#
# For every seed, Linux boots twice with seeded preemption on and runs a program of two
# threads that both add to one number with no lock. The second boot runs on another core,
# and the host is kept busy the whole time: one busy loop per CPU and two loops that copy
# memory. The two boots of a seed must be identical: every exit, every stop, the state
# hashes, the console and all of memory. What is left of the shared number says where the
# kernel switched between the threads, so it should come out differently for other seeds.
#
#   SEEDS=100          how many seeds (default 100)
#   PREEMPT=100000     the mean gap between two points of preemption, in instructions
#   RACE=300000        how often each thread adds to the number
#   LOAD=0             leave the host quiet: no busy loops (default 1: the host is loaded)
#
# Exit status 0 when every seed's two boots are identical and the seeds gave more than one
# result.
set -u

detvm="${1:?usage: preempt-seeds.sh path/to/detvm <guest directory>}"
guest="${2:?usage: preempt-seeds.sh path/to/detvm <guest directory>}"
seeds="${SEEDS:-100}"
preempt="${PREEMPT:-100000}"
race="${RACE:-300000}"
loaded="${LOAD:-1}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-preempt-seeds.XXXXXX")"

"$detvm" host | grep -q '^stops: exact' || {
    echo "preempt-seeds: this host cannot stop a guest at an exact count of work. Nothing was run."
    exit 2
}
# Run 1 of each twin goes to the last core detvm would pick, run 2 to the first.
cores="$("$detvm" cores)" || exit 2
first="${cores%% *}"
last="${cores##* }"

load=""
trap 'kill $load 2>/dev/null; wait 2>/dev/null; rm -rf "$work"' EXIT INT TERM
echo "preempt-seeds: $seeds seeds, a point of preemption every $preempt instructions on average, each thread adds $race times"
if [ "$loaded" != 0 ]; then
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
    echo "preempt-seeds: $count busy loops and 2 memory loops are running, boots go to CPUs $last and $first"
else
    echo "preempt-seeds: the host is left quiet (LOAD=0), boots go to CPUs $last and $first"
fi

failed=0
stops=0
seed=0
: > "$work/results"
while [ "$seed" -lt "$seeds" ]; do
    "$detvm" twin --kernel "$guest/vmlinux" --initrd "$guest/initramfs.cpio" \
        --append "detvm.race=$race" --preempt "$preempt" --seed "$seed" \
        --cpu "$last,$first" --out "$work/seed" > "$work/output" 2>&1
    status=$?
    result="$(sed -n 's/^DETVM-GUEST: race \([0-9]*\) of.*/\1/p' "$work/seed/run-1.console" 2>/dev/null)"
    points="$(grep -c ' preempt$' "$work/seed/run-1.trace" 2>/dev/null)"
    if [ "$status" -eq 0 ] && [ -n "$result" ] && grep -q '^identical: 2 runs' "$work/output"; then
        print="$(sed -n 's/^identical: 2 runs.*fingerprint \([0-9a-f]*\).*/\1/p' "$work/output")"
        echo "seed $seed: identical on CPUs $last and $first, ${points:-0} points of preemption, the race left $result, fingerprint $print"
        echo "$result" >> "$work/results"
        stops=$((stops + ${points:-0}))
    else
        echo "seed $seed: FAILED (exit status $status)"
        tail -n 12 "$work/output"
        failed=1
    fi
    seed=$((seed + 1))
done

different="$(sort -u "$work/results" | wc -l | tr -d ' ')"
echo "preempt-seeds: $(wc -l < "$work/results" | tr -d ' ') of $seeds seeds gave two identical boots, with $stops points of preemption in all"
echo "preempt-seeds: the race ended in $different different ways over the seeds (least $(sort -n "$work/results" | head -n 1), most $(sort -n "$work/results" | tail -n 1), of $((2 * race)))"
echo "preempt-seeds: tasks wanting a CPU at the end, of all tasks: $(cut -d' ' -f4 /proc/loadavg)"
if [ "$failed" -eq 0 ] && [ "$different" -gt 1 ]; then
    echo "=== preempt-seeds: every seed's boots are identical, and the seeds reach different interleavings"
    exit 0
fi
[ "$different" -le 1 ] && echo "preempt-seeds: every seed ended the race the same way: the seed does not reach the interleaving"
echo "=== preempt-seeds: FAILED"
exit 1
