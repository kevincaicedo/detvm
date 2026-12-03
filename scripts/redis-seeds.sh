#!/bin/sh
# The Redis workload over many seeds: done-when 2, 3 and 4 of milestone M6.
#
#   scripts/redis-seeds.sh path/to/detvm <directory with vmlinux, redis.cpio and disk.img>
#
# For every seed, the guest runs twice: a Redis server on one node with its disk, and on
# another node a seeded client that writes, reads back and checks. The two runs of a seed
# must be identical in everything the twin check compares (every exit, every stop, the state
# hashes, the console, what the guest told the monitor, every packet through the switch,
# the content of the disk, all of memory), and this script looks once more at the two
# things a person can hold in their hands afterwards: the two disk images, byte for byte,
# and the two lists of packets.
#
# The second run goes to another core, and by default the host is kept busy the whole
# time: one busy loop per CPU and two loops that copy memory.
#
# Over the seeds the script counts how many different workloads, latencies and orders of
# packets came out. One seed is one of each, so there should be as many as seeds.
#
#   SEEDS=100          how many seeds (default 100)
#   FIRST=0            the first seed (default 0)
#   OPS=400            commands per connection of the client (default 400, four connections)
#   LOAD=0             leave the host quiet: no busy loops (default 1: the host is loaded)
#   PREEMPT=N          also preempt the guest by seed, every N instructions on average
#   KEEP=DIR           keep every seed's records in DIR/seed-N, to replay them later with
#                      scripts/redis-replay.sh (after a reboot of the host, for one). A
#                      record names the guest's files by path, so the three files are
#                      copied to DIR/guest and the runs are made from those copies: a
#                      later build of the guest then takes nothing away from a record.
#                      Run the replay from the directory this was run from.
#
# Exit status 0 when every seed's two runs are identical, every workload ended with exit
# code 0, and the seeds gave more than one order of packets.
set -u

detvm="${1:?usage: redis-seeds.sh path/to/detvm <guest directory>}"
guest="${2:?usage: redis-seeds.sh path/to/detvm <guest directory>}"
seeds="${SEEDS:-100}"
first_seed="${FIRST:-0}"
ops="${OPS:-400}"
loaded="${LOAD:-1}"
preempt="${PREEMPT:-}"
keep="${KEEP:-}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-redis-seeds.XXXXXX")"

for needed in vmlinux redis.cpio disk.img; do
    [ -f "$guest/$needed" ] || {
        echo "redis-seeds: $guest/$needed is missing. guest/kernel/build.sh, guest/redis/initramfs.sh and guest/disk/build.sh make the three."
        exit 2
    }
done
"$detvm" host | grep -q '^counter: virtual' || {
    echo "redis-seeds: this host's KVM has no detvm patch, so no two runs are the same. Nothing was run."
    exit 2
}
if [ -n "$keep" ]; then
    mkdir -p "$keep/guest" || exit 2
    for needed in vmlinux redis.cpio disk.img; do
        cp "$guest/$needed" "$keep/guest/$needed" || exit 2
    done
    guest="$keep/guest"
fi
# Left unquoted where it is used: no words on a host that stops a guest at an exact count,
# and the clock that exits move on one that cannot count a guest's work at all.
clock=""
"$detvm" host | grep -q '^work: counted' || clock="--clock exits"
if [ -n "$preempt" ]; then
    "$detvm" host | grep -q '^stops: exact' || {
        echo "redis-seeds: PREEMPT needs a host that can stop a guest at an exact count of work."
        exit 2
    }
    preempt="--preempt $preempt"
fi
# Run 1 of each twin goes to the last core detvm would pick, run 2 to the first.
cores="$("$detvm" cores)" || exit 2
first="${cores%% *}"
last="${cores##* }"

load=""
trap 'kill $load 2>/dev/null; wait 2>/dev/null; rm -rf "$work"' EXIT INT TERM
echo "redis-seeds: $seeds seeds from $first_seed, $((4 * ops)) commands each${preempt:+, $preempt}${clock:+, $clock}"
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
    echo "redis-seeds: $count busy loops and 2 memory loops are running, runs go to CPUs $last and $first"
else
    echo "redis-seeds: the host is left quiet (LOAD=0), runs go to CPUs $last and $first"
fi

# sum <file...>: one number for the content, good enough to tell two contents apart.
sum() { cat "$@" | cksum | tr ' ' '-'; }

failed=0
passed=0
seed="$first_seed"
end=$((first_seed + seeds))
: > "$work/workloads"
: > "$work/orders"
: > "$work/latencies"
: > "$work/prints"
: > "$work/numbers"
while [ "$seed" -lt "$end" ]; do
    if [ -n "$keep" ]; then out="$keep/seed-$seed"; else out="$work/seed"; fi
    rm -rf "$out"
    # shellcheck disable=SC2086 # $preempt and $clock are no words or two, on purpose.
    "$detvm" twin --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" \
        --disk "$guest/disk.img" --net 2 --entropy --append "detvm.ops=$ops" \
        --seed "$seed" $preempt $clock --cpu "$last,$first" \
        --out "$out" --disk-out "$work/disks" > "$work/output" 2>&1
    status=$?
    result="$(grep '^DETVM-WORKLOAD: ' "$out/run-1.console" 2>/dev/null | tr -d '\r')"
    ended="$(sed -n 's/^stop: //p' "$out/run-1.record" 2>/dev/null)"
    if [ "$status" -eq 0 ] && grep -q '^identical: 2 runs' "$work/output" \
        && echo "$result" | grep -q ": 0 wrong replies" \
        && grep -q 'the guest ended the run with exit code 0 ' "$work/output" \
        && cmp -s "$work/disks/run-1.disk-0.img" "$work/disks/run-2.disk-0.img" \
        && cmp -s "$out/run-1.journals" "$out/run-2.journals"; then
        print="$(sed -n 's/^identical: 2 runs.*fingerprint \([0-9a-f]*\).*/\1/p' "$work/output")"
        frames="$(grep -c ' sends ' "$out/run-1.journals")"
        sed -n 's/^t=[0-9]* port [0-9]* sends .* frame \([0-9a-f]*\) to port \([0-9]*\) as packet.*/\1 \2/p' \
            "$out/run-1.journals" > "$work/order"
        sed -n 's/^t=\([0-9]*\) port .* due t=\([0-9]*\)$/\1 \2/p' "$out/run-1.journals" \
            | while read -r sent due; do echo $((due - sent)); done > "$work/latency"
        stops="$(grep -c ' stop$' "$out/run-1.trace")"
        exits="$(sed -n 's/^exits: //p' "$out/run-1.record")"
        clock_ns="$(sed -n 's/^clock at end ns: //p' "$out/run-1.record")"
        echo "seed $seed: identical on CPUs $last and $first, same disk and same $frames packets, ${result#DETVM-WORKLOAD: seed * connections, }, fingerprint $print"
        echo "$result" | sed 's/.*seed \([0-9]*\),.*hash \([0-9a-f]*\).*/\1 \2/' >> "$work/workloads"
        sum "$work/order" >> "$work/orders"
        sum "$work/latency" >> "$work/latencies"
        echo "$print" >> "$work/prints"
        echo "$frames ${stops:-0} ${exits:-0} ${clock_ns:-0}" >> "$work/numbers"
        passed=$((passed + 1))
    else
        echo "seed $seed: FAILED (exit status $status${ended:+, the guest: $ended})"
        tail -n 14 "$work/output"
        failed=1
    fi
    seed=$((seed + 1))
done

different() { sort -u "$1" | wc -l | tr -d ' '; }
total() { awk -v column="$1" '{ sum += $column } END { print sum + 0 }' "$work/numbers"; }
echo "redis-seeds: $passed of $seeds seeds gave two identical runs: fingerprint, disk image and list of packets"
echo "redis-seeds: over the seeds, $(different "$work/workloads") different workloads, $(different "$work/latencies") different rows of latencies, $(different "$work/orders") different orders of packets, $(different "$work/prints") different fingerprints"
echo "redis-seeds: in all (first run of each seed) $(total 1) packets, $(total 2) stops at an exact count of work, $(total 3) exits, $(total 4) ns of the guest's time"
echo "redis-seeds: tasks wanting a CPU at the end, of all tasks: $(cut -d' ' -f4 /proc/loadavg)"
[ -n "$keep" ] && echo "redis-seeds: the records are in $keep, with the guest they were made from in $keep/guest. scripts/redis-replay.sh runs them again."
if [ "$failed" -eq 0 ] && [ "$(different "$work/orders")" -gt 1 ]; then
    echo "=== redis-seeds: every seed's runs are identical, and the seeds give different latencies and orders of packets"
    exit 0
fi
[ "$(different "$work/orders")" -le 1 ] && echo "redis-seeds: every seed gave the same order of packets: the seed does not reach the network"
echo "=== redis-seeds: FAILED"
exit 1
