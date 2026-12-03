#!/bin/sh
# Experiment E2: does a stop land at the count of work it was asked for, and how late does
# the counter's interrupt arrive?
#
#   scripts/e2.sh path/to/detvm [directory with vmlinux and initramfs.cpio]
#
# A guest that goes round a loop for ever is stopped at counts of work that a seed draws.
# At every stop the guest's registers are compared with the ones the loop's listing gives
# for that count. One stop that is an instruction off fails the experiment. On the way the
# monitor notes how many instructions past its mark the counter's interrupt left the guest
# each time: the skid. The margin detvm allows for must be larger than the largest.
#
# The steps:
#
#   1. quiet       every loop, a guest on each fast core, nothing else asked of the host
#   2. loaded      a busy loop on every CPU of the machine and two loops that copy memory,
#                  while guests run on half the fast cores
#   3. a kernel    with a guest directory: Linux boots and runs a program of two threads,
#                  with seeded preemption. No listing says where a kernel should be, so
#                  this step adds its skids to the record, and the twin check (not this
#                  script) says whether its stops were exact
#   4. the leak    the guest is left where the interrupt found it. Must come out NOT exact
#   5. no margin   the interrupt is asked for 8 before the count. Must come out as a miss
#                  that the monitor itself reports
#
#   E2_STOPS=100000   stops per loop and core in steps 1 and 2 (default 2,000: a few
#                     minutes in all). The loop whose one instruction takes 64 rounds gets
#                     a tenth: each of its stops takes 64 times the single steps.
#
# With E2_STOPS=100000 steps 1 and 2 make eight and a half million stops, step 3 boots Linux
# 200 times, and the whole takes an hour and a quarter. The numbers of 2026-12-03 on the
# reference box are in docs/m5-precise-stop.md. Run this again after a reboot, a new
# microcode or a new kernel: a result belongs to all three.
set -u

detvm="${1:?usage: e2.sh path/to/detvm [guest directory]}"
guest="${2:-}"
stops="${E2_STOPS:-2000}"
failed=0

echo "=== host"
"$detvm" host || exit 2
"$detvm" host | grep -q '^stops: exact' || {
    echo "=== E2: this host cannot stop a guest at an exact count of work. Nothing was measured."
    exit 2
}
cores="$("$detvm" cores)" || exit 2

# step <name> <expected status> <arguments of detvm stops...>
step() {
    name="$1"
    expected="$2"
    shift 2
    echo "=== $name"
    echo "started $(date '+%Y-%m-%d %H:%M:%S')"
    "$detvm" stops "$@"
    status=$?
    if [ "$status" -eq "$expected" ]; then
        echo "ok: $name"
    else
        echo "FAILED: $name (exit status $status, expected $expected)"
        failed=1
    fi
}

# every <cores> <more arguments>: all the loops, each with its number of stops.
every() {
    on="$1"
    shift
    for loop in spin-incs spin-nops spin-pairs spin-div spin-calls spin-sti spin-jumps; do
        step "$label, $loop on CPUs $on" 0 "$loop" --cpu "$on" --stops "$stops" "$@"
    done
    few=$((stops / 10))
    [ "$few" -lt 100 ] && few=100
    step "$label, spin-rep on CPUs $on" 0 spin-rep --cpu "$on" --stops "$few" "$@"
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

label="1. quiet"
every "$all" --seed 1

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
label="2. loaded"
every "$half" --seed 2
kill $load 2>/dev/null
wait 2>/dev/null
load=""

if [ -n "$guest" ]; then
    echo "=== 3. a kernel: Linux with a program of two threads, preempted by seed"
    boots=$((stops / 500))
    [ "$boots" -lt 4 ] && boots=4
    [ "$boots" -gt 300 ] && boots=300
    seed=0
    while [ "$seed" -lt "$boots" ]; do
        "$detvm" boot --kernel "$guest/vmlinux" --initrd "$guest/initramfs.cpio" \
            --append detvm.race=1000000 --preempt 30000 --seed "$seed" 2>&1 >/dev/null \
            | grep -E '^detvm: ([0-9]+ stops? at|skid by sixteens|the guest ended)' \
            | sed "s/^detvm: /seed $seed: /"
        seed=$((seed + 1))
    done > "${TMPDIR:-/tmp}/detvm-e2-kernel.$$"
    cat "${TMPDIR:-/tmp}/detvm-e2-kernel.$$"
    halted="$(grep -c 'the guest ended: halted' "${TMPDIR:-/tmp}/detvm-e2-kernel.$$")"
    # The sum over all boots, and the largest skid of any.
    awk -v boots="$boots" '
        / stops? at an exact count/ {
            stops += $3
            for (i = 1; i < NF; i++) if ($i == "times," || $i == "once,") { late = $(i + 3) + 0; if (late > most) most = late }
        }
        /skid by sixteens:/ {
            for (i = 6; i < NF; i += 2) { count = $(i + 1); gsub(",", "", count); groups[$i] += count }
        }
        END {
            printf "a kernel: %d boots, %d stops in all, the interrupt of the counter at most %d late\n", boots, stops, most
            printf "a kernel: skid by sixteens:"
            last = 0
            for (g in groups) { split(g, ends, "-"); order[ends[1] / 16] = g; if (ends[1] / 16 > last) last = ends[1] / 16 }
            for (i = 0; i <= last; i++) if (i in order) printf " %s %d,", order[i], groups[order[i]]
            printf "\n"
        }' "${TMPDIR:-/tmp}/detvm-e2-kernel.$$"
    rm -f "${TMPDIR:-/tmp}/detvm-e2-kernel.$$"
    if [ "$halted" -eq "$boots" ]; then
        echo "ok: 3. a kernel: $boots boots ran to their end, and no stop was missed"
    else
        echo "FAILED: 3. a kernel: only $halted of $boots boots ran to their end"
        failed=1
    fi
fi

step "4. planted leak: the guest is left where the interrupt found it" 1 \
    spin-nops --stops 200 --leak no-step --keep 2
step "5. no margin: the interrupt is asked for 8 before the count" 1 \
    spin-nops --stops 200 --margin 8

if [ "$failed" -eq 0 ]; then
    echo "=== E2: every stop landed on its count, and the planted leak and the missing margin were seen"
else
    echo "=== E2: FAILED"
fi
exit "$failed"
