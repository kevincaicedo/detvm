#!/bin/sh
# Experiments E5 and E4 under a database, and the speed: done-when 6 of milestone M6.
#
#   scripts/e5.sh path/to/detvm <directory with vmlinux, redis.cpio and disk.img>
#
# The guest is the one of the Redis test: a server on one node with its disk, and a seeded
# client on another. Each seed is run three times:
#
#   1. As it is. This gives the speed (how many seconds of the guest's time pass in one of
#      ours) and experiment E4: how often the guest reads the time-stamp counter, each read
#      being an exit to the monitor.
#   2. With KVM keeping note of the pages the guest writes to, counted every EVERY_MS
#      milliseconds of the guest's time. This is experiment E5: how many pages a snapshot
#      taken that often would have to copy.
#   3. With what is due to the guest handed over at its next exit, and not at an exact
#      count of work. No stop is needed then, so this shows what the stops cost.
#
# Leave the host quiet while it runs: the numbers are times.
#
#   RUNS=5         how many seeds (default 5)
#   OPS=2000       commands per connection of the client (default 2000, four connections)
#   EVERY_MS=100   how long one stretch of E5 is, in milliseconds of the guest's time
#
# Exit status 0 when every run ended with exit code 0. The numbers are for a person.
set -u

detvm="${1:?usage: e5.sh path/to/detvm <guest directory>}"
guest="${2:?usage: e5.sh path/to/detvm <guest directory>}"
runs="${RUNS:-5}"
ops="${OPS:-2000}"
every="${EVERY_MS:-100}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-e5.XXXXXX")"
trap 'rm -rf "$work"' EXIT INT TERM

for needed in vmlinux redis.cpio disk.img; do
    [ -f "$guest/$needed" ] || { echo "e5: $guest/$needed is missing."; exit 2; }
done
"$detvm" host > "$work/host" 2>&1
grep -q '^counter: virtual' "$work/host" || {
    echo "e5: this host's KVM has no detvm patch: the guest would read the host's counter with no exit. Nothing was run."
    exit 2
}
exact=0
grep -q '^stops: exact' "$work/host" && exact=1
clock=""
grep -q '^work: counted' "$work/host" || clock="--clock exits"

echo "e5: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ //'), microcode $(grep -m1 microcode /proc/cpuinfo | cut -d: -f2 | tr -d ' '), kernel $(uname -r)"
echo "e5: $runs seeds, $((4 * ops)) commands each, pages counted every $every ms of the guest's time"

# boot <seed> <more words...>: one run, with detvm's own lines in $work/err.
boot() {
    seed="$1"
    shift
    # shellcheck disable=SC2086 # $clock is no words or two, on purpose.
    "$detvm" boot --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" \
        --disk "$guest/disk.img" --net 2 --entropy --append "detvm.ops=$ops" \
        --seed "$seed" $clock "$@" > "$work/out" 2> "$work/err"
}
# kind <name>: how many exits of that kind the last run had.
kind() { sed -n "s/^detvm: exits and injected interrupts by kind: .*[ ,]$1 \([0-9]*\).*/\1/p" "$work/err" | head -n 1; }
guest_seconds() { sed -n 's/^detvm: the guest.s clock reads \([0-9.]*\) s\..*/\1/p' "$work/err"; }
real_seconds() { sed -n 's/^detvm: .* The run took \([0-9.]*\) s of real time.*/\1/p' "$work/err"; }
good() { grep -q 'the guest ended the run with exit code 0 ' "$work/err" && grep -q ': 0 wrong replies' "$work/out"; }

failed=0
: > "$work/speeds"
: > "$work/speeds-dirty"
: > "$work/speeds-exits"
: > "$work/reads"
: > "$work/stretches"
seed=0
while [ "$seed" -lt "$runs" ]; do
    # 1. As it is: the speed, and E4.
    if boot "$seed" && good; then
        g="$(guest_seconds)"
        r="$(real_seconds)"
        exits="$(sed -n 's/.*after \([0-9]*\) exits.*/\1/p' "$work/err" | head -n 1)"
        tsc=$(( $(kind rdtsc) + $(kind rdtscp) ))
        stops="$(kind stop)"
        steps="$(sed -n 's/^detvm: [0-9]* stops\{0,1\} at an exact count of work, \([0-9]*\) single steps in all (at most \([0-9]*\) for one stop).*/\1 \2/p' "$work/err")"
        echo "seed $seed: $g s of the guest's time in $r s of ours. $exits exits, $tsc of them reads of the time-stamp counter, ${stops:-0} stops${steps:+ ($(echo "$steps" | cut -d' ' -f1) single steps, at most $(echo "$steps" | cut -d' ' -f2) for one)}"
        echo "$g $r" >> "$work/speeds"
        echo "$tsc $exits ${stops:-0} $g $r" >> "$work/reads"
    else
        echo "seed $seed: FAILED"; tail -n 8 "$work/err"; failed=1
    fi
    # 2. With the pages counted: E5.
    if boot "$seed" --dirty-every-ms "$every" && good; then
        echo "$(guest_seconds) $(real_seconds)" >> "$work/speeds-dirty"
        sed -n 's/^detvm:   every stretch, as time in ns and pages by either: //p' "$work/err" \
            | tr ' ' '\n' | sed 's/:/ /' > "$work/one"
        # The first stretch is the kernel's boot and the server's start, not the workload.
        sed -n '2,$p' "$work/one" >> "$work/stretches"
        echo "seed $seed: pages written to per stretch, the first being the boot: $(cut -d' ' -f2 "$work/one" | tr '\n' ' ')"
        grep -E '^detvm:   by the (guest|monitor)' "$work/err" | sed "s/^detvm:  /seed $seed:  /"
    else
        echo "seed $seed with the pages counted: FAILED"; tail -n 8 "$work/err"; failed=1
    fi
    # 3. With events at exits: what the stops cost.
    if [ "$exact" -eq 1 ]; then
        if boot "$seed" --events exits && good; then
            echo "$(guest_seconds) $(real_seconds)" >> "$work/speeds-exits"
        else
            echo "seed $seed with events at exits: FAILED"; tail -n 8 "$work/err"; failed=1
        fi
    fi
    seed=$((seed + 1))
done

# speed <file>: guest seconds per real second over all runs in the file.
speed() { awk '{ g += $1; r += $2 } END { if (r > 0) printf "%.2f (%.1f s of the guest in %.1f s)", g / r, g, r; else printf "none" }' "$1"; }
echo "=== speed: seconds of the guest's time for one of ours, under the workload"
echo "  as it is:                $(speed "$work/speeds")"
echo "  with the pages counted:  $(speed "$work/speeds-dirty")"
[ "$exact" -eq 1 ] && echo "  with events at exits:    $(speed "$work/speeds-exits")"

echo "=== E4: reads of the time-stamp counter, each an exit to the monitor"
awk '{ tsc += $1; exits += $2; stops += $3; g += $4; r += $5 }
     END { if (g > 0) printf "  %d reads in %.1f s of the guest: %.0f for a second of the guest, %.0f for a second of ours, %.0f%% of all %d exits\n  %d stops at an exact count of work: %.0f for a second of the guest\n", tsc, g, tsc / g, tsc / r, 100 * tsc / exits, exits, stops, stops / g }' "$work/reads"

echo "=== E5: pages of 4 KiB written to in $every ms of the guest's time, under the workload"
sort -n -k2 "$work/stretches" | awk -v every="$every" '
    { pages[NR] = $2; sum += $2; ns += $1 }
    END {
        if (NR == 0) { print "  no stretch was counted"; exit }
        printf "  %d stretches of %.1f ms on average: least %d, half at most %d, nine in ten at most %d, most %d, mean %.0f pages\n",
            NR, ns / NR / 1e6, pages[1], pages[int((NR + 1) / 2)], pages[int(NR * 0.9 + 0.999)], pages[NR], sum / NR
        printf "  the mean is %.2f MiB for a stretch, %.1f MiB for a second of the guest\n",
            sum / NR * 4096 / 1048576, sum / (ns / 1e9) * 4096 / 1048576
    }'

if [ "$failed" -eq 0 ]; then
    echo "=== e5: every run ended with exit code 0"
    exit 0
fi
echo "=== e5: FAILED"
exit 1
