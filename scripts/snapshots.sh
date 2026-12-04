#!/bin/sh
# Snapshots under the Redis workload: the "done when" lines of milestone M7.
#
#   scripts/snapshots.sh path/to/detvm <directory with vmlinux, redis.cpio and disk.img>
#
# Four parts, in this order. The first two run on a quiet host, because they measure or
# need no company. For the last two the host is kept busy: one busy loop per CPU and two
# loops that copy memory, as in redis-seeds.sh.
#
# 1. What a snapshot costs. The workload runs with a snapshot every 100 ms of the guest's
#    time, with each size of guest memory in MEMORY. The number of pages a snapshot copies
#    and a restore writes back must stay what the guest wrote, and the time must follow
#    the pages: the largest memory may not take twice as long as the smallest. (Line 3 of
#    the milestone. The numbers to hold against experiment E5 are printed.)
#
# 2. The planted leaks. Three ways to put a snapshot back with something missing: the
#    timer chip, the CPU's general registers, the pages only a device wrote. Each must
#    turn the check of part 3 red. (Line 6.)
#
# 3. Rewind. For every seed the guest runs once untouched, and once with a snapshot every
#    EVERY_MS of its time. At each snapshot the guest runs ahead, the snapshot is put
#    back, and the guest runs the same stretch again: the same exits, the same count of
#    work at each, the same state hashes, both times. And the run with all the snapshots
#    and restores in it must be the untouched run, hash for hash. Where the host can stop
#    a guest at an exact count of work, every seed runs a second time preempted by its
#    seed. (Lines 1, 2 and 5: a stop after a restore that lands anywhere but on its count
#    is a different trace.)
#
# 4. Branches. One snapshot, taken when the guest says its set-up is complete, and
#    BRANCHES machines started from it at once, each on a core of its own with seeds of
#    its own. Then each again, alone, on another core: it must be the branch it was among
#    the others. One more branch keeps the first machine's seeds and must be the first
#    machine. (Line 4.)
#
#   SEEDS=3            how many seeds for part 3 (default 3: six runs, some 1,600 rounds. The
#                      milestone's run was SEEDS=20. Three is the least worth running:
#                      the third seed's preempted run is the one that found a hole, a
#                      line of the trace that a snapshot had moved by three bytes)
#   FIRST=0            the first seed (default 0)
#   EVERY_MS=5         the guest's time between two snapshots in part 3 (default 5, which
#                      is some 170 rounds a run and 380 for a preempted one. 0 is a
#                      snapshot at every other burst boundary)
#   BRANCHES=8         how many branches at once in part 4 (default 8)
#   MEMORY="128 1024 3072"   the sizes of guest memory for part 1, in MiB
#   OPS=400            commands per connection of the client (default 400, four connections)
#   LOAD=0             leave the host quiet in parts 3 and 4 (default 1: the host is loaded)
#
# Exit status 0 when every part passed.
set -u

detvm="${1:?usage: snapshots.sh path/to/detvm <guest directory>}"
guest="${2:?usage: snapshots.sh path/to/detvm <guest directory>}"
seeds="${SEEDS:-3}"
first_seed="${FIRST:-0}"
every="${EVERY_MS:-5}"
branches="${BRANCHES:-8}"
memory="${MEMORY:-128 1024 3072}"
ops="${OPS:-400}"
loaded="${LOAD:-1}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-snapshots.XXXXXX")"
load=""
trap 'kill $load 2>/dev/null; wait 2>/dev/null; rm -rf "$work"' EXIT INT TERM

for needed in vmlinux redis.cpio disk.img; do
    [ -f "$guest/$needed" ] || {
        echo "snapshots: $guest/$needed is missing. guest/kernel/build.sh, guest/redis/initramfs.sh and guest/disk/build.sh make the three."
        exit 2
    }
done
"$detvm" host | grep -q '^counter: virtual' || {
    echo "snapshots: this host's KVM has no detvm patch, so no two runs are the same. Nothing was run."
    exit 2
}
# Left unquoted where it is used: no words on a host that counts a guest's work, and the
# clock that exits move on one that cannot.
clock=""
"$detvm" host | grep -q '^work: counted' || clock="--clock exits"
exact=0
"$detvm" host | grep -q '^stops: exact' && exact=1
cores="$("$detvm" cores)" || exit 2
offered="$(echo "$cores" | wc -w | tr -d ' ')"
# Left unquoted where it is used: the words every run of this guest is given.
redis="--kernel $guest/vmlinux --initrd $guest/redis.cpio --disk $guest/disk.img --net 2 --entropy --append detvm.ops=$ops"
failed=0

# numbers <file> <snapshots|restores>: the five numbers of that summary line of `rewind`:
# how many, the first one's pages and microseconds, and the others' pages and microseconds
# in the middle.
numbers() {
    sed -n "s/^$2: \\([0-9]*\\) [a-z]*[.,].*The first [a-z]* \\([0-9]*\\) pages in \\([0-9]*\\) us\\. The others: \\([0-9]*\\) pages in the middle ([0-9]* to [0-9]*), \\([0-9]*\\) us in the middle.*/\\1 \\2 \\3 \\4 \\5/p" "$1"
}

# ---- 1. What a snapshot costs ---------------------------------------------------------------

echo "=== snapshots: what a snapshot and a restore cost, with the guest's memory at $memory MiB"
echo "    (a snapshot every 100 ms of the guest's time; the host is quiet)"
smallest_take=""
smallest_back=""
largest_take=""
largest_back=""
echo " MiB  snapshots  first: pages     us  boot: pages     us  others: pages     us  restores: pages     us"
for size in $memory; do
    # shellcheck disable=SC2086 # $redis and $clock are several words or none, on purpose.
    "$detvm" rewind $redis --mem-mib "$size" --every-ms 100 $clock > "$work/cost" 2>&1
    status=$?
    if [ "$status" -ne 0 ] || ! grep -q '^identical: the run with ' "$work/cost"; then
        echo "$size MiB: FAILED (exit status $status)"
        tail -n 12 "$work/cost"
        failed=1
        continue
    fi
    # The first snapshot holds what the monitor loaded: the kernel and the first file
    # system. The second holds what the guest wrote in its first 100 ms, which is its boot.
    boot="$(awk '$1 == 2 && $2 ~ /^[0-9.]+$/ { print $3, $4; exit }' "$work/cost")"
    # shellcheck disable=SC2046 # Five numbers, five words.
    set -- $(numbers "$work/cost" snapshots) $(numbers "$work/cost" restores)
    if [ "$#" -ne 10 ]; then
        echo "$size MiB: FAILED (the summary lines of the run are not as expected)"
        grep -E '^(snapshots|restores): ' "$work/cost"
        failed=1
        continue
    fi
    count="$1" first_pages="$2" first_us="$3" take_pages="$4" take_us="$5" back_pages="$9" back_us="${10}"
    printf '%4s %10s %13s %6s %12s %6s %14s %6s %16s %6s\n' "$size" "$count" \
        "$first_pages" "$first_us" "${boot% *}" "${boot#* }" "$take_pages" "$take_us" "$back_pages" "$back_us"
    [ -z "$smallest_take" ] && smallest_take="$take_us" && smallest_back="$back_us"
    largest_take="$take_us"
    largest_back="$back_us"
done
if [ -n "$smallest_take" ] && [ "$largest_take" -le $((2 * smallest_take)) ] \
    && [ "$largest_back" -le $((2 * smallest_back)) ]; then
    echo "ok: the time of a snapshot ($smallest_take us to $largest_take us in the middle) and of a restore ($smallest_back us to $largest_back us) follows the pages the guest wrote, and not the size of its memory"
else
    echo "FAILED: the time of a snapshot ($smallest_take us to $largest_take us) or of a restore ($smallest_back us to $largest_back us) grew with the guest's memory"
    failed=1
fi

# ---- 2. The planted leaks -----------------------------------------------------------------

echo "=== snapshots: the planted leaks"
for leak in snapshot-timer snapshot-registers snapshot-device-pages; do
    # shellcheck disable=SC2086
    "$detvm" rewind $redis --every-ms 10 --leak "$leak" $clock > "$work/leak" 2>&1
    status=$?
    if [ "$status" -eq 1 ] && grep -q '^DIFFERENT: round ' "$work/leak"; then
        echo "ok: --leak $leak was seen: $(grep '^DIFFERENT: round ' "$work/leak" | sed 's/^DIFFERENT: //; s/: the guest did not.*//')"
        grep -m 1 'the pieces that differ are' "$work/leak"
    else
        echo "FAILED: --leak $leak was not seen (exit status $status)"
        tail -n 6 "$work/leak"
        failed=1
    fi
done

# ---- The host, busy from here on -------------------------------------------------------------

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
    busy="$count busy loops and 2 memory loops are running"
else
    busy="the host is left quiet (LOAD=0)"
fi

# ---- 3. Rewind ------------------------------------------------------------------------------

echo "=== snapshots: rewind, $seeds seeds from $first_seed, a snapshot every $every ms of the guest's time; $busy"
rounds=0
stopped=0
passed=0
runs=0
seed="$first_seed"
end=$((first_seed + seeds))
while [ "$seed" -lt "$end" ]; do
    for preempt in "" "--preempt 100000"; do
        [ -n "$preempt" ] && [ "$exact" -eq 0 ] && continue
        runs=$((runs + 1))
        # shellcheck disable=SC2086
        "$detvm" rewind $redis --seed "$seed" --every-ms "$every" $preempt $clock > "$work/rewind" 2>&1
        status=$?
        made="$(numbers "$work/rewind" restores | cut -d' ' -f1)"
        if [ "$status" -eq 0 ] && grep -q '^identical: the run with ' "$work/rewind" \
            && grep -q 'the run with snapshots on CPU [0-9]*: the guest ended the run with exit code 0 ' "$work/rewind"; then
            after="$(sed -n 's/^stops: after \([0-9]*\) of the .*/\1/p' "$work/rewind")"
            echo "seed $seed${preempt:+, preempted}: $(sed -n 's/^identical: //p' "$work/rewind")"
            echo "    $(grep '^snapshots: ' "$work/rewind")"
            echo "    $(grep '^restores: ' "$work/rewind")"
            grep '^stops: ' "$work/rewind" | sed 's/^/    /'
            grep '^clean points: ' "$work/rewind" | sed 's/^/    /'
            rounds=$((rounds + ${made:-0}))
            stopped=$((stopped + ${after:-0}))
            passed=$((passed + 1))
        else
            echo "seed $seed${preempt:+, preempted}: FAILED (exit status $status)"
            grep -A 12 '^DIFFERENT' "$work/rewind" || tail -n 12 "$work/rewind"
            failed=1
        fi
    done
    seed=$((seed + 1))
done
echo "snapshots: $passed of $runs runs with snapshots in them are the runs without. In all $rounds snapshots were put back and the stretch after each came out the same twice; after $stopped of them the guest was stopped at an exact count of its work, on the count it had been stopped at before."
if [ "$rounds" -lt 100 ]; then
    echo "FAILED: $rounds rounds are fewer than the milestone's hundred. Give more SEEDS or a smaller EVERY_MS."
    failed=1
fi

# ---- 4. Branches ----------------------------------------------------------------------------

echo "=== snapshots: $branches branches from one snapshot at once, on the $offered CPUs on offer ($cores); $busy"
# shellcheck disable=SC2086
"$detvm" branch $redis --branches "$branches" $clock > "$work/branch" 2>&1
status=$?
grep -v '^detvm: ' "$work/branch"
if [ "$status" -eq 0 ] \
    && grep -q "^branch with the first machine's seeds, on CPU [0-9]*: the first machine from the snapshot on" "$work/branch" \
    && grep -q "^at once: $branches branches on [0-9]* CPUs in [0-9]* ms, $branches different runs" "$work/branch" \
    && grep -q "^identical: each of the $branches branches, run again alone" "$work/branch" \
    && [ "$(grep -c 'the guest ended the run with exit code 0 ' "$work/branch")" -ge "$branches" ]; then
    echo "ok: $branches branches, $branches different runs, each the same again alone, and every one ran the workload to its end"
else
    echo "FAILED: the branches (exit status $status)"
    grep '^detvm: ' "$work/branch" | tail -n 6
    failed=1
fi
if [ "$offered" -lt "$branches" ]; then
    echo "note: $offered CPUs are on offer here for $branches branches, so some branches shared one. The"
    echo "      milestone's line is about one core for each."
fi
echo "snapshots: tasks wanting a CPU at the end, of all tasks: $(cut -d' ' -f4 /proc/loadavg)"

if [ "$failed" -eq 0 ]; then
    echo "=== snapshots: every restore gave the same run again, every leak was seen, and every branch is itself"
    exit 0
fi
echo "=== snapshots: FAILED"
exit 1
