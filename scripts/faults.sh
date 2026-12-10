#!/bin/sh
# Faults on real machines: the "done when" lines of milestone M9.
#
#   scripts/faults.sh path/to/detvm <directory with vmlinux, redis.cpio and disk.img>
#
# The guest is the one of guest/redis/initramfs.sh, with the plans of guest/faulty: a toy
# database whose server comes with and without a bug, and probes that say on the console
# what they saw of the network, of a disk, of the clock.
#
# Six parts, one for each line of the milestone.
#
# 1. Every kind of fault shows. For each of the fourteen kinds: a run with nothing
#    broken and a run with that one fault in its schedule. The probe inside the guest
#    must say what the fault did, and must not say it in the run without. (Line 1.)
#
# 2. The same seed and schedule are the same run. One schedule with every kind of fault
#    in it, on a machine with three nodes, SAME times: on every core at once, as many
#    runs on each as that takes. Every run must be the first one: every exit, every
#    state hash, the console, the disks, all of memory. (Line 2.) Then the planted leak:
#    with every fault begun a little late, by the host's clock, two runs must differ.
#    Then campaigns that draw their faults: for each of SAME_CAMPAIGNS campaign seeds, a
#    campaign of SAME_RUNS runs on every core and the same campaign on one core. The two
#    reports must be the same file.
#
# 3. The power cut finds the bug. A campaign against the toy server that acknowledges a
#    write before it is durable, each run with one power cut that its fourth seed draws:
#    a run must fail within BUG_RUNS runs, because an acknowledged write is gone. Its
#    recipe is replayed from the boot REPLAYS times, on one core after another: every
#    replay must be the run. Then the planted fault: the recipe with another fourth seed
#    is another run, and its replay must say so. (Line 3.)
#
# 4. The server without the bug loses nothing: the same campaign against the server
#    that makes a write durable first, SEEDS runs, none of which may fail. (Line 4.)
#
# 5. A torn write. A probe writes one block of a bare disk over and over, each time
#    whole, and the power is cut. TORN_SEEDS runs with different seeds: in at least one
#    the guest must find the block torn after the boot, the first sectors of one write
#    on top of another, and the monitor's journal must name the same write torn after
#    the same number of sectors. In no run may the block hold anything else. (Line 5.)
#
# 6. InfinityDB, when guest/infinity/build.sh has put it in the guest directory: its
#    server with a durable namespace that syncs before it acknowledges, and a client
#    that reads back every acknowledged write whenever it finds the server again.
#    INFINITY_RUNS runs, each with power cuts and kills that its fourth seed draws. What
#    comes of it is printed, whatever it is: a run that fails is a finding about the
#    database and not a failure of this script. What the script does insist on is that
#    a run with a kill and a power cut repeats, and that the recipe of a failing run
#    replays as that run. (Line 6.) Then the check that the client's check can fail: the
#    same campaign with power cuts against a namespace that syncs once a second, which
#    by the database's own word may lose its last second, must find an acknowledged
#    write that is gone within BUG_RUNS runs.
#
#   SAME=100            runs of the schedule with every kind, in part 2 (default 100)
#   SAME_CAMPAIGNS=3    campaign seeds for part 2 (default 3)
#   SAME_RUNS=100       runs of each of those campaigns (default 100)
#   BUG_RUNS=200        the most runs of the campaign of part 3 (default 200)
#   REPLAYS=20          replays of the failing run's recipe (default 20, the milestone's)
#   SEEDS=10000         runs of part 4 (default 10000, the milestone's)
#   TORN_SEEDS=40       runs of part 5 (default 40)
#   INFINITY_RUNS=2000  runs of part 6 (default 2000)
#
# Exit status 0 when every part passed.
set -u

detvm="${1:?usage: faults.sh path/to/detvm <guest directory>}"
guest="${2:?usage: faults.sh path/to/detvm <guest directory>}"
same="${SAME:-100}"
same_campaigns="${SAME_CAMPAIGNS:-3}"
same_runs="${SAME_RUNS:-100}"
bug_runs="${BUG_RUNS:-200}"
replays="${REPLAYS:-20}"
seeds="${SEEDS:-10000}"
torn_seeds="${TORN_SEEDS:-40}"
infinity_runs="${INFINITY_RUNS:-2000}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-faults.XXXXXX")"
trap 'rm -rf "$work"' EXIT INT TERM

for needed in vmlinux redis.cpio disk.img; do
    [ -f "$guest/$needed" ] || {
        echo "faults: $guest/$needed is missing. guest/kernel/build.sh, guest/redis/initramfs.sh and guest/disk/build.sh make the three."
        exit 2
    }
done
"$detvm" host | grep -q '^stops: exact' || {
    echo "faults: this host cannot stop a guest at an exact count of its work, so a fault cannot happen at the same instruction in every run. Nothing was run."
    exit 2
}
cores="$("$detvm" cores)" || exit 2
offered="$(echo "$cores" | wc -w | tr -d ' ')"
first_core="${cores%% *}"
failed=0

# boot <name> <words for the guest's agent> <options>...: one run, with the guest's
# console in $work/<name>.out and what detvm said for people in $work/<name>.err.
boot() {
    name="$1"
    words="$2"
    shift 2
    "$detvm" boot --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" --append "$words" "$@" \
        > "$work/$name.out" 2> "$work/$name.err"
}

# said <name> <program>: the line a program of guest/faulty wrote in that run.
said() { grep -a "^FAULTY: $2:" "$work/$1.out" | tail -1; }
# number <name> <program> <pattern with one group>: one number of that line, or -1.
number() {
    found="$(said "$1" "$2" | sed -n "s/$3/\1/p")"
    echo "${found:--1}"
}
# shown <kind> <0 when it held> <what was seen>
shown() {
    if [ "$2" -eq 0 ]; then
        echo "ok: $1: $3"
    else
        echo "FAILED: $1: $3"
        failed=1
    fi
}
# The console of a run has this text.
console() { grep -a -q "$2" "$work/$1.out"; }

# ---- 1. Every kind of fault shows --------------------------------------------------------
echo "=== faults: every kind of fault shows from the inside of the guest: a run with nothing broken, and a run with the one fault"

# The network: numbered datagrams to another node and back.
sent='^FAULTY: net: \([0-9]*\) datagrams sent.*'
answered='.* \([0-9]*\) answered, .*'
twice='.* \([0-9]*\) answered twice.*'
disorder='.* \([0-9]*\) answers out of order.*'
slowest='.*slowest answer after \([0-9]*\) us.*'
net() {
    name="$1"
    shift
    boot "$name" "detvm.plan=net" --net 2 "$@"
}
net net-none || failed=1
base_sent="$(number net-none net "$sent")"
base_slowest="$(number net-none net "$slowest")"
[ "$base_sent" -gt 0 ] && [ "$(number net-none net "$answered")" -eq "$base_sent" ] \
    && [ "$(number net-none net "$twice")" -eq 0 ] && [ "$(number net-none net "$disorder")" -eq 0 ]
shown "nothing broken" $? "$(said net-none net | cut -c9-)"

net net-drop --fault "at 150ms net drop 30% for 200ms" || failed=1
got="$(number net-drop net "$answered")"
[ "$got" -ge 0 ] && [ "$got" -lt "$base_sent" ] && grep -q 'copies lost' "$work/net-drop.err"
shown net-drop $? "$got of $base_sent datagrams were answered"

net net-duplicate --fault "at 150ms net duplicate 30% for 200ms" || failed=1
got="$(number net-duplicate net "$twice")"
[ "$got" -gt 0 ]
shown net-duplicate $? "$got datagrams were answered twice"

net net-reorder --fault "at 150ms net reorder 30% for 200ms" || failed=1
got="$(number net-reorder net "$disorder")"
[ "$got" -gt 0 ]
shown net-reorder $? "$got answers came after the answer to a later datagram"

net net-delay --fault "at 150ms net delay 5ms for 200ms" || failed=1
got="$(number net-delay net "$slowest")"
[ "$base_slowest" -ge 0 ] && [ "$base_slowest" -lt 5000 ] && [ "$got" -ge 10000 ]
shown net-delay $? "the slowest answer took $got us, and $base_slowest us with nothing broken: 5 ms more each way"

net net-partition --fault "at 150ms net partition 0 for 100ms" || failed=1
got="$(number net-partition net "$answered")"
[ "$got" -ge 0 ] && [ "$got" -lt "$base_sent" ]
shown net-partition $? "$got of $base_sent datagrams were answered"

# A disk: writes, reads and flushes on the bare second disk.
write_failed='.*writes of which \([0-9]*\) failed.*'
read_failed='.*reads of which \([0-9]*\) failed.*'
slowest_write='.*slowest write \([0-9]*\) us.*'
disk() {
    name="$1"
    shift
    boot "$name" "detvm.plan=disk" --net 1 --disk "$guest/disk.img" --disk blank:8 "$@"
}
disk disk-none || failed=1
base_slowest="$(number disk-none disk "$slowest_write")"
[ "$(number disk-none disk "$write_failed")" -eq 0 ] && [ "$(number disk-none disk "$read_failed")" -eq 0 ]
shown "nothing broken" $? "$(said disk-none disk | cut -c9-)"

disk disk-errors --fault "at 150ms disk 1 errors 20% for 200ms" || failed=1
writes="$(number disk-errors disk "$write_failed")"
reads="$(number disk-errors disk "$read_failed")"
[ "$writes" -gt 0 ] && [ "$reads" -gt 0 ]
shown disk-errors $? "$writes writes and $reads reads failed"

disk disk-slow --fault "at 150ms disk 1 slow 20 for 100ms" || failed=1
got="$(number disk-slow disk "$slowest_write")"
[ "$base_slowest" -gt 0 ] && [ "$got" -ge $((base_slowest * 5)) ]
shown disk-slow $? "the slowest write took $got us, and $base_slowest us with nothing broken"

disk disk-full --fault "at 150ms disk 1 full for 100ms" || failed=1
writes="$(number disk-full disk "$write_failed")"
reads="$(number disk-full disk "$read_failed")"
[ "$writes" -gt 0 ] && [ "$reads" -eq 0 ]
shown disk-full $? "$writes writes failed, and no read"

# The clock: one computation timed again and again.
middle='.* \([0-9]*\) us in the middle.*'
most='.*and \([0-9]*\) us at most.*'
moved='.*The clock moved \([0-9]*\) ms.*'
clock() {
    name="$1"
    shift
    boot "$name" "detvm.plan=clock" --net 1 "$@"
}
clock clock-none || failed=1
base_middle="$(number clock-none clock "$middle")"
base_most="$(number clock-none clock "$most")"
[ "$base_middle" -gt 0 ] && [ "$base_most" -lt $((base_middle * 4)) ]
shown "nothing broken" $? "$(said clock-none clock | cut -c9-)"

clock clock-rate --fault "at 150ms clock rate 8/1 for 50ms" || failed=1
got="$(number clock-rate clock "$most")"
[ "$got" -ge $((base_middle * 6)) ] && [ "$(number clock-rate clock "$middle")" -eq "$base_middle" ]
shown clock-rate $? "the same computation took $got us by the guest's clock while the clock ran 8 times as fast, and $base_middle us otherwise"

clock clock-jump --fault "at 150ms clock jump 10s" || failed=1
got="$(number clock-jump clock "$moved")"
[ "$got" -ge 10000 ] && [ "$(number clock-none clock "$moved")" -lt 1000 ]
shown clock-jump $? "the guest's clock moved $got ms while the probe ran for 300"

# The toy database: its server is node 0.
connections='.*over \([0-9]*\) connection.*'
in_boot='.*in boot \([0-9]*\)\..*'
slowest_answer='.*came after \([0-9]*\) us.*'
toy() {
    name="$1"
    shift
    boot "$name" "detvm.plan=toy" --net 2 --disk "$guest/disk.img" "$@"
}
toy toy-none || failed=1
base_slowest="$(number toy-none client "$slowest_answer")"
[ "$(number toy-none client "$connections")" -eq 1 ] && [ "$(number toy-none client "$in_boot")" -eq 0 ]
shown "nothing broken" $? "$(said toy-none client | cut -c9-)"

toy kill --fault "at 150ms kill 0" || failed=1
got="$(number kill client "$connections")"
console kill "node server was killed on the monitor's order, and started again" && [ "$got" -ge 2 ] \
    && ! console toy-none "was killed"
shown kill $? "the agent killed the server and started it again, and the client needed $got connections"

toy pause --fault "at 150ms pause 0 for 80ms" || failed=1
got="$(number pause client "$slowest_answer")"
console pause "node server is paused" && console pause "node server goes on" && [ "$got" -ge 60000 ] \
    && [ "$base_slowest" -lt 30000 ]
shown pause $? "the slowest answer took $got us, and $base_slowest us with nothing broken"

toy power-cut --fault "at 200ms power cut" || failed=1
got="$(number power-cut client "$in_boot")"
console power-cut "the machine has lost its power 1 time" && [ "$got" -eq 1 ] \
    && grep -q 'writes were not durable' "$work/power-cut.err"
shown power-cut $? "the kernel booted a second time, and the client ended in boot $got"

# Memory: a node that holds 24 MiB, and a limit of 8.
boot memory-none "detvm.plan=memory" --net 2 || failed=1
boot memory "detvm.plan=memory" --net 2 --fault "at 200ms memory 0 8M" || failed=1
console memory "node hog ended early, with exit code 137: the kernel ended it" \
    && console memory "Memory cgroup out of memory" && ! console memory-none "ended early"
shown memory $? "the kernel ended the node that held 24 MiB when its limit became 8"

# ---- 2. The same seed and schedule are the same run --------------------------------------
cat > "$work/all.faults" <<'EOF'
# Every kind of fault, in one run. The clock's jump of a second comes at 160 ms, so what
# follows it is a second later.
at 80ms net delay 2ms for 30ms
at 90ms net drop 20% for 40ms
at 100ms net duplicate 20% for 40ms
at 110ms net reorder 20% for 40ms
at 120ms disk 1 slow 10 for 40ms
at 125ms disk 1 errors 20% for 40ms
at 130ms pause 0 for 20ms
at 150ms clock rate 2/1 for 30ms
at 160ms clock jump 1s
at 1170ms net partition 1 for 30ms
at 1180ms disk 1 full for 30ms
at 1190ms memory 1 8M
at 1200ms kill 0
at 2450ms power cut
EOF
per=$(((same + offered - 1) / offered))
[ "$per" -ge 2 ] || per=2
echo "=== faults: one schedule with every kind of fault: $per runs on each of the $offered CPUs on offer ($(echo $cores)), all at once"
# all <options>...: the machine of all.plan, three nodes and two disks, with the schedule.
all() {
    "$detvm" twin --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" --net 3 \
        --disk "$guest/disk.img" --disk blank:8 --append "detvm.plan=all" --preempt 2500000 \
        --faults "$work/all.faults" "$@"
}
pids=""
for cpu in $cores; do
    all --runs "$per" --cpu "$cpu" > "$work/same-$cpu.out" 2> "$work/same-$cpu.err" &
    pids="$pids $!"
done
for pid in $pids; do
    wait "$pid" || failed=1
done
prints="$(for cpu in $cores; do sed -n 's/^identical: [0-9]* runs.*fingerprint \([0-9a-f]*\)$/\1/p' "$work/same-$cpu.out"; done)"
if [ "$(echo "$prints" | grep -c .)" -eq "$offered" ] && [ "$(echo "$prints" | sort -u | grep -c .)" -eq 1 ]; then
    planted="$(grep -c '^at ' "$work/all.faults")"
    hashes="$(sed -n 's/^identical: .* \([0-9]*\) state hashes each.*/\1/p' "$work/same-$first_core.out")"
    echo "faults: $((per * offered)) of $((per * offered)) runs with $planted faults of every kind are the same run: $hashes state hashes each, fingerprint $(echo "$prints" | sort -u)"
else
    echo "FAILED: the runs with every kind of fault are not one run:"
    for cpu in $cores; do tail -3 "$work/same-$cpu.out" | cut -c1-300; done
    failed=1
fi

echo "=== faults: the planted leak: every fault begins a little late, by the host's clock"
all --runs 2 --leak fault-host-time > "$work/leak.out" 2> "$work/leak.err"
if [ $? -eq 1 ] && grep -q '^DIFFERENT' "$work/leak.out"; then
    echo "ok: $(grep '^DIFFERENT' "$work/leak.out" | cut -c1-200)"
else
    echo "FAILED: two runs whose faults begin by the host's clock were taken for the same run"
    failed=1
fi

echo "=== faults: one seed is one campaign, with faults drawn for every run: $same_campaigns campaigns of $same_runs runs, on the $offered CPUs on offer and on CPU $first_core alone"
# explore <name> <initrd> <words> <options>...: one campaign, with its report in
# $work/<name>, what it printed in $work/<name>.out and what it said in $work/<name>.err.
explore() {
    name="$1"
    initrd="$2"
    words="$3"
    shift 3
    rm -rf "${work:?}/$name"
    "$detvm" explore --kernel "$guest/vmlinux" --initrd "$guest/$initrd" --append "$words" \
        --out "$work/$name" "$@" > "$work/$name.out" 2> "$work/$name.err"
}
ran() { sed -n '1s/^\([0-9]*\) runs in .*/\1/p' "$work/$1.out"; }
failures() { sed -n '1s/.* \([0-9]*\) runs failed\.$/\1/p' "$work/$1.out"; }
speed() { sed -n 's/^detvm: \([0-9]* runs in .* for one of ours\)\..*/\1/p' "$work/$1.err"; }
drawn() {
    name="$1"
    shift
    explore "$name" redis.cpio "detvm.plan=all" --net 3 --disk "$guest/disk.img" --disk blank:8 \
        --preempt 2500000 --fault-kinds all --faults-most 4 --fault-window-ms 400 \
        --fault-nodes 2 --most-runs "$same_runs" --keep-going --budget-ms 8000 "$@"
}
same_ok=0
seed=1
while [ "$seed" -le "$same_campaigns" ]; do
    drawn "many-$seed" --campaign-seed "$seed"
    many=$?
    drawn "one-$seed" --campaign-seed "$seed" --cpu "$first_core"
    one=$?
    if [ "$many" -le 4 ] && [ "$many" -ne 1 ] && [ "$many" -ne 2 ] && [ "$many" -eq "$one" ] \
        && cmp -s "$work/many-$seed/campaign.report" "$work/one-$seed/campaign.report"; then
        same_ok=$((same_ok + 1))
    else
        echo "FAILED: campaign seed $seed: the campaign on $offered cores (exit status $many) is not the campaign on one (exit status $one)"
        diff "$work/many-$seed/campaign.report" "$work/one-$seed/campaign.report" 2>&1 | head -6 | cut -c1-200
        failed=1
    fi
    seed=$((seed + 1))
done
echo "faults: $same_ok of $same_campaigns campaigns with drawn faults are the same campaign on $offered cores and on one. The last: $(ran "many-$same_campaigns") runs, $(failures "many-$same_campaigns") of which failed, $(grep -c ' showed something new' "$work/many-$same_campaigns/campaign.report") nodes"

# ---- 3. The power cut finds the bug ------------------------------------------------------
echo "=== faults: the toy server that acknowledges a write before it is durable: a campaign of at most $bug_runs runs, each with one power cut"
toy_campaign() {
    name="$1"
    words="$2"
    shift 2
    explore "$name" redis.cpio "detvm.plan=toy $words" --net 2 --disk "$guest/disk.img" \
        --search seeds --fault-kinds power-cut --faults-most 1 --fault-window-ms 350 \
        --budget-ms 5000 "$@"
}
toy_campaign bug "detvm.sync=after" --most-runs "$bug_runs"
status=$?
# The recipe of the first run that failed: by the run's number, which is not the order of
# the files' names (run-10 comes before run-4).
recipe="$(ls "$work"/bug/run-*.recipe 2>/dev/null | sed 's/.*run-\([0-9]*\)\.recipe$/\1 &/' | sort -n | head -n 1 | cut -d' ' -f2-)"
if [ "$status" -eq 4 ] && [ -n "$recipe" ] && grep -q 'FAILED: an assertion did not hold: every write the server acknowledged is in its file' "$work/bug.out"; then
    echo "faults: the campaign found the bug in its run $(sed -n 's/^campaign run: //p' "$recipe"), and in $(failures bug) of its $(ran bug) runs in all: $(sed -n 's/^verdict: //p' "$recipe")"
    replayed=0
    index=0
    while [ "$index" -lt "$replays" ]; do
        # One core after another.
        cpu="$(echo $cores | cut -d' ' -f$((index % offered + 1)))"
        if "$detvm" replay "$recipe" --cpu "$cpu" --out "$work/replay" > "$work/replay.out" 2> "$work/replay.err" \
            && grep -q '^identical' "$work/replay.out" \
            && grep -a -q '^FAULTY: the server acknowledged write' "$work/replay/replay.console"; then
            replayed=$((replayed + 1))
        else
            echo "FAILED: replay $((index + 1)) on CPU $cpu: $(tail -1 "$work/replay.out" | cut -c1-300)"
            failed=1
        fi
        index=$((index + 1))
    done
    echo "faults: $replayed of $replays replays of the recipe, from the boot, are the run. In each the client says: $(grep -a '^FAULTY: the server acknowledged write' "$work/replay/replay.console" | tr -d '\r' | cut -c9-). And the monitor: $(sed -n 's/^detvm:   t=\([0-9]*\) power cut.*/the power went at \1 ns/p' "$work/replay.err"), $(sed -n 's/^detvm:   t=[0-9]* \(disk 0: .*\)/\1/p' "$work/replay.err")"

    # The planted fault: another fourth seed draws another power cut.
    sed 's/^\(last seeds: [0-9]* [0-9]* [0-9]*\) \([0-9]*\)$/\1 12345/' "$recipe" > "$work/other.recipe"
    if cmp -s "$recipe" "$work/other.recipe"; then
        echo "FAILED: the recipe's last seeds are not four numbers"
        failed=1
    else
        "$detvm" replay "$work/other.recipe" --cpu "$first_core" > "$work/other.out" 2> "$work/other.err"
        if [ $? -eq 1 ] && grep -q '^DIFFERENT' "$work/other.out"; then
            echo "ok: the planted fault: the recipe with another fourth seed, which draws another power cut, does not replay as the run"
        else
            echo "FAILED: a recipe with another fourth seed replayed as the run: $(tail -1 "$work/other.out" | cut -c1-200)"
            failed=1
        fi
    fi
else
    echo "FAILED: the campaign did not find the bug in $bug_runs runs (exit status $status): $(head -1 "$work/bug.out")"
    failed=1
fi

# ---- 4. The server without the bug loses nothing -----------------------------------------
echo "=== faults: the toy server that makes a write durable before it acknowledges: $seeds runs, each with one power cut"
toy_campaign sound "" --most-runs "$seeds" --keep-going
status=$?
if [ "$status" -eq 0 ] && [ "$(ran sound)" -eq "$seeds" ] && [ "$(failures sound)" -eq 0 ]; then
    echo "faults: 0 of $seeds runs lost an acknowledged write, or failed in any other way. $(speed sound)"
else
    echo "FAILED: the sound server (exit status $status): $(head -1 "$work/sound.out")"
    grep ' FAILED' "$work/sound.out" | head -5 | cut -c1-200
    failed=1
fi

# ---- 5. A torn write ---------------------------------------------------------------------
echo "=== faults: one block written over and over, and a power cut: $torn_seeds runs with different seeds"
torn=0
whole=0
wrong=0
agree=0
example=""
seed=1
while [ "$seed" -le "$torn_seeds" ]; do
    boot "torn-$seed" "detvm.plan=torn" --net 1 --disk "$guest/disk.img" --disk blank:8 \
        --seed "$seed" --fault "at 120ms power cut"
    status=$?
    line="$(said "torn-$seed" torn)"
    case "$line" in
        *"torn: TORN: "*)
            torn=$((torn + 1))
            # What the guest read and what the monitor did must be the same tear: the same
            # write, after the same number of sectors. The probe is the only program that
            # writes to this disk, and it counts its writes from 1. The monitor counts a
            # disk's writes from 0.
            guest_sectors="$(echo "$line" | sed -n 's/.*the first \([0-9]*\) of [0-9]* sectors.*/\1/p')"
            guest_write="$(echo "$line" | sed -n 's/.*sectors are of write \([0-9]*\), and the rest.*/\1/p')"
            monitor_sectors="$(sed -n 's/.*disk 1: .* torn after \([0-9]*\) of its [0-9]* sectors.*/\1/p' "$work/torn-$seed.err")"
            monitor_write="$(sed -n 's/.*disk 1: .* write \([0-9]*\) torn after .*/\1/p' "$work/torn-$seed.err")"
            if [ -n "$guest_sectors" ] && [ "$guest_sectors" = "$monitor_sectors" ] \
                && [ -n "$guest_write" ] && [ -n "$monitor_write" ] \
                && [ "$guest_write" -eq $((monitor_write + 1)) ] && [ "$status" -eq 0 ]; then
                agree=$((agree + 1))
                example="seed $seed: the guest: $(echo "$line" | cut -c15-). The monitor, which counts the disk's writes from 0: $(sed -n 's/.*disk 1: \([0-9]* writes were not durable.*\)/\1/p' "$work/torn-$seed.err")"
            else
                echo "FAILED: seed $seed: the guest read write ${guest_write:-none} torn after ${guest_sectors:-no} sectors, and the monitor tore its write ${monitor_write:-none} after ${monitor_sectors:-no} (exit status $status)"
                failed=1
            fi
            ;;
        *"torn: whole: "*)
            whole=$((whole + 1))
            [ "$status" -eq 0 ] && ! grep -q 'disk 1: .* torn after' "$work/torn-$seed.err" || {
                echo "FAILED: seed $seed: the guest read a whole block (exit status $status), and the monitor says: $(sed -n 's/.*disk 1: \([0-9]* writes were not durable.*\)/\1/p' "$work/torn-$seed.err")"
                failed=1
            }
            ;;
        *)
            wrong=$((wrong + 1))
            echo "FAILED: seed $seed (exit status $status): ${line:-the probe said nothing}"
            failed=1
            ;;
    esac
    seed=$((seed + 1))
done
if [ "$torn" -gt 0 ] && [ "$wrong" -eq 0 ] && [ "$agree" -eq "$torn" ]; then
    echo "faults: in $torn of $torn_seeds runs the guest found the block torn, each time where the monitor tore it, and in $whole whole. One of them, $example"
else
    echo "FAILED: $torn runs with a torn block, $whole with a whole one, $wrong with something else"
    failed=1
fi

# ---- 6. InfinityDB ------------------------------------------------------------------------
if [ -f "$guest/infinity.cpio" ]; then
    echo "=== faults: InfinityDB, a durable namespace that syncs before it acknowledges: $infinity_runs runs, each with power cuts and kills"
    infinity="--kernel $guest/vmlinux --initrd $guest/infinity.cpio --net 2 --disk $guest/disk.img"
    # shellcheck disable=SC2086
    "$detvm" twin $infinity --append "detvm.plan=infinity" --fault "at 120ms kill 0" \
        --fault "at 250ms power cut" --runs 3 > "$work/infinity-twin.out" 2> "$work/infinity-twin.err"
    if [ $? -eq 0 ] && grep -q '^identical' "$work/infinity-twin.out"; then
        echo "ok: a run with a kill and a power cut repeats: $(grep '^identical' "$work/infinity-twin.out")"
    else
        echo "FAILED: a run of InfinityDB with a kill and a power cut does not repeat: $(tail -2 "$work/infinity-twin.out" | cut -c1-300)"
        failed=1
    fi
    explore infinity infinity.cpio "detvm.plan=infinity" --net 2 --disk "$guest/disk.img" \
        --search seeds --fault-kinds power-cut,kill --faults-most 2 --fault-window-ms 350 \
        --budget-ms 20000 --most-runs "$infinity_runs" --keep-going
    status=$?
    if [ "$status" -ne 0 ] && [ "$status" -ne 4 ]; then
        echo "FAILED: the campaign could not run (exit status $status): $(tail -1 "$work/infinity.err" | cut -c1-300)"
        failed=1
    else
        lost="$(failures infinity)"
        echo "faults: InfinityDB: $(ran infinity) runs, $lost of which failed. $(speed infinity)"
        if [ "${lost:-0}" -gt 0 ]; then
            grep ' FAILED' "$work/infinity.out" | sed 's/^run [0-9]* //' | sort | uniq -c | head -5 | cut -c1-200
            # A finding about the database. What this script insists on is that it replays.
            checked=0
            for recipe in $(ls "$work"/infinity/run-*.recipe | head -3); do
                if "$detvm" replay "$recipe" --cpu "$first_core" > "$work/infinity-replay.out" 2>&1 \
                    && grep -q '^identical' "$work/infinity-replay.out"; then
                    checked=$((checked + 1))
                else
                    echo "FAILED: $(basename "$recipe") does not replay: $(tail -1 "$work/infinity-replay.out" | cut -c1-300)"
                    failed=1
                fi
            done
            echo "faults: InfinityDB: $checked recipes of failing runs replayed from the boot as the run they are of"
        fi
    fi
    # That check can fail. The same client against a namespace that syncs once a second:
    # there the database acknowledges a write before it is durable, and says so in its own
    # documents, which allow the last second to be lost. A power cut within that second
    # must show as an acknowledged write that cannot be read back.
    explore infinity-everysec infinity.cpio "detvm.plan=infinity detvm.fsync=everysec" --net 2 \
        --disk "$guest/disk.img" --search seeds --fault-kinds power-cut --faults-most 1 \
        --fault-window-ms 350 --budget-ms 20000 --most-runs "$bug_runs"
    status=$?
    recipe="$(ls "$work"/infinity-everysec/run-*.recipe 2>/dev/null | head -n 1)"
    if [ "$status" -eq 4 ] && [ -n "$recipe" ] \
        && grep -q 'FAILED: an assertion did not hold: every write the database acknowledged can be read back' "$work/infinity-everysec.out" \
        && "$detvm" replay "$recipe" --cpu "$first_core" --out "$work/infinity-everysec-replay" > "$work/infinity-replay.out" 2>&1 \
        && grep -q '^identical' "$work/infinity-replay.out"; then
        echo "ok: the check can fail: with a namespace that syncs once a second, $(failures infinity-everysec) of $(ran infinity-everysec) runs lost an acknowledged write, as that mode allows. One of them, replayed: $(grep -a 'FAULTY: kv: the server acknowledged' "$work/infinity-everysec-replay/replay.console" | head -n 1 | tr -d '\r' | cut -c13-200)"
    else
        echo "FAILED: with a namespace that syncs once a second no run of $(ran infinity-everysec) lost an acknowledged write, or its recipe did not replay (exit status $status)"
        tail -n 2 "$work/infinity-replay.out" 2>/dev/null | cut -c1-300
        failed=1
    fi
else
    echo "=== faults: InfinityDB: $guest/infinity.cpio is missing, so this part was NOT run. guest/infinity/build.sh and then guest/redis/initramfs.sh make it."
fi

if [ "$failed" -eq 0 ]; then
    echo "=== faults: every kind of fault shows, a schedule is one run, the power cut found the bug and nothing else, and a torn write is a torn block"
else
    echo "=== faults: FAILED"
fi
exit "$failed"
