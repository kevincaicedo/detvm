#!/bin/sh
# Checks the detvm command against real KVM. Plain sh, so it also runs under busybox.
#
#   scripts/cli-checks.sh path/to/detvm [directory with vmlinux and initramfs.cpio]
#
# With a guest directory, it also boots Linux. Exit status 0 when every check passes.
#
#   DETVM_CPUS=8,10   run every guest on these CPUs, in place of the ones detvm picks
set -u

detvm="${1:?usage: cli-checks.sh path/to/detvm [guest directory]}"
guest="${2:-}"
failed=0
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-cli-checks.XXXXXX")"
output="$work/output"
trap 'rm -rf "$work"' EXIT

# A kernel ends its console lines with a carriage return and a line feed. Patterns that
# match to the end of such a line allow for the first of the two.
cr="$(printf '\r')"

# Left unquoted where it is used: no words when empty, two when set.
cpus=""
[ -n "${DETVM_CPUS:-}" ] && cpus="--cpu $DETVM_CPUS"

# Whether this host's KVM has the detvm patch. With it, a guest's time-stamp counter is the
# monitor's clock, and runs can be asked to be identical. Without it, detvm runs a guest
# only when told to let it read the host's counter, and the checks of time are left out.
"$detvm" host > "$work/host" 2>&1
cat "$work/host"
virtual=0
grep -q '^counter: virtual' "$work/host" && virtual=1
# Left unquoted where it is used: no words on a host with the patch, two on one without.
tsc=""
if [ "$virtual" -eq 0 ]; then
    tsc="--leak host-tsc"
    echo "note: this host's KVM has no detvm patch. Every guest here runs with --leak host-tsc,"
    echo "      and the checks that need the monitor's clock in the guest are left out."
fi

# Whether this host can count a guest's work (milestone M4): a real CPU with hardware
# counters. A virtual machine has none, and neither has the test rig. There every guest runs
# on the clock of milestone M3, which is moved by exits alone, and the checks of W are left
# out.
counted=0
grep -q '^work: counted' "$work/host" && counted=1
# Left unquoted where it is used: no words on a host that counts, two on one that cannot.
clock=""
if [ "$counted" -eq 0 ]; then
    clock="--clock exits"
    echo "note: this host cannot count a guest's work. Every guest here runs with --clock exits,"
    echo "      and the checks of milestone M4 that need a count are left out."
fi
# The clock of milestone M3, asked for by name where a check is about its arithmetic.
exits="--clock exits"

# Whether this host can stop a guest at an exact count of its work (milestone M5): it counts
# that work, and its KVM has the second part of the patch. A host that counts and cannot
# stop runs every guest with what is due to it delivered at its next exit, as in M4.
exact=0
grep -q '^stops: exact' "$work/host" && exact=1
# Left unquoted where it is used: no words on a host that stops exactly or does not count.
events=""
if [ "$counted" -eq 1 ] && [ "$exact" -eq 0 ]; then
    events="--events exits"
    clock="$events"
    echo "note: this host cannot stop a guest at an exact count of its work. Every guest here"
    echo "      runs with --events exits, and the checks of milestone M5 are left out."
fi

# check <name> <expected exit status> <command...>
# Runs the command with its output on the terminal, and also kept in $output.
check() {
    name="$1"
    expected="$2"
    shift 2
    echo "--- $name"
    # A pipe to tee would hide the command's exit status, so the file is shown afterwards.
    "$@" > "$output" 2>&1
    status=$?
    cat "$output"
    if [ "$status" -eq "$expected" ]; then
        echo "ok: $name"
    else
        echo "FAILED: $name (exit status $status, expected $expected)"
        failed=1
    fi
}

# said <name> <pattern>: the last command's output has a line matching the pattern.
said() {
    if grep -q -E -e "$2" "$output"; then
        echo "ok: $1"
    else
        echo "FAILED: $1 (no line matches: $2)"
        failed=1
    fi
}

# unsaid <name> <pattern>: the last command's output has no line matching the pattern.
unsaid() {
    if grep -q -E -e "$2" "$output"; then
        echo "FAILED: $1 (a line matches: $2)"
        grep -E -e "$2" "$output" | head -5
        failed=1
    else
        echo "ok: $1"
    fi
}

# ---- Milestone M0: flat guests ---------------------------------------------------------------

check "hello runs, with its trace" 0 "$detvm" run hello --trace $tsc $clock $cpus
check "hello is identical over 10 runs" 0 "$detvm" twin hello --runs 10 $tsc $clock $cpus
# Whether the twin runs really were on different cores decides what one later check can show.
one_core=0
grep -q 'the only one on offer' "$output" && one_core=1

# ---- Milestone M3: the time-stamp counter is the monitor's clock ----------------------------

if [ "$virtual" -eq 1 ]; then
    # Milestone M0's planted leak, closed: the guest reads the counter and prints it. The
    # read is the guest's first exit, so the clock stands at one step of 1000. The numbers
    # of these checks are the exit clock's: on it the guest's own work moves nothing.
    check "the tsc guest reads the monitor's clock" 0 "$detvm" run tsc --trace $exits $cpus
    said  "the read came to the monitor, and got the clock" 'rip=0x1000 rdtsc value=1000$'
    said  "the run says what its clock read at the end" "^detvm: the guest's clock reads 0\.000006000 s"
    check "tsc is identical over 10 runs" 0 "$detvm" twin tsc --runs 10 $clock $cpus
    # Two planted leaks. Each must turn the twin check red (status 1).
    check "planted leak: with the host's counter, runs differ" 1 \
        "$detvm" twin tsc --runs 10 --leak host-tsc $clock $cpus
    check "planted leak: with host time in the clock, runs differ" 1 \
        "$detvm" twin tsc --runs 10 --leak host-time $clock $cpus
    # One more exit before the read, and the guest reads another time: the clock is a count
    # of the guest's own exits.
    check "another step makes another clock" 0 "$detvm" run tsc --trace --ns-per-exit 250 $exits $cpus
    said  "the read got the other clock" 'rip=0x1000 rdtsc value=250$'
else
    # The same guest shows that the leak is real where nothing closes it.
    check "with the host's counter, tsc differs between runs" 1 "$detvm" twin tsc --runs 10 $tsc $clock $cpus
    # And detvm does not pretend: asked for a run it cannot repeat, it refuses (status 2).
    check "without the patch detvm refuses a run" 2 "$detvm" run tsc $clock $cpus
    said  "the refusal names the patch" 'the patch is missing'
    check "without the patch detvm refuses a twin run" 2 "$detvm" twin hello $clock $cpus
fi
check "a write above memory ends the run" 0 "$detvm" run mmio --trace $tsc $clock $cpus
check "the mmio guest is identical over 10 runs" 0 "$detvm" twin mmio --runs 10 $tsc $clock $cpus
check "hello64 runs in long mode" 0 "$detvm" run hello64 --trace $tsc $clock $cpus
said  "hello64 printed its line" '^hello from long mode$'
check "hello64 is identical over 10 runs" 0 "$detvm" twin hello64 --runs 10 $tsc $clock $cpus

# A guest that never exits and has no timer has nothing to wait for and nothing to be
# stopped for. detvm gives up on it after a while of real time and says why (status 2). The
# guest here is two bytes: a jump to itself. Milestone M5 can end it by a budget of work,
# and can interrupt a guest that has a timer: see below.
printf '\353\376' > "$work/spin"
check "a guest that spins without an exit is given up on" 2 \
    "$detvm" run "$work/spin" --stall-seconds 2 $tsc $clock $cpus
said  "detvm says where the guest was spinning" 'without one exit, and was stopped at rip=0x1000'

# ---- Milestone M4: the guest's work, and time that follows it -------------------------------

if [ "$counted" -eq 1 ]; then
    # W stands in front of every event of a trace. For hello it can be checked by hand against
    # the listing: five instructions before the first `out`, four from each exit to the next.
    # The instruction that causes an exit is finished by the host, and is not in the count.
    check "hello's trace says how much work came before each exit" 0 "$detvm" run hello --trace $tsc $events $cpus
    said  "five instructions before the first exit" '^ +0 w=5 rip=0x100b out port=0x3f8 size=1 data=68$'
    said  "four more before the second" '^ +1 w=9 rip=0x100b out '
    said  "eighty-nine in all" '^ +21 w=89 rip=0x100f hlt$'
    # 89 instructions at eight to the nanosecond, and 22 exits at 1000 ns each.
    said  "the clock is the work at its pace and the exits at theirs" \
        "^detvm: the guest's clock reads 0\.000022011 s"
    check "hello counted in conditional branches" 0 "$detvm" run hello --trace --work branches $tsc $events $cpus
    said  "one branch before each exit" '^ +21 w=22 rip=0x100f hlt$'
    check "on the clock of M3 nothing is counted" 0 "$detvm" run hello --trace $exits $tsc $cpus
    said  "W reads zero" '^ +21 w=0 rip=0x100f hlt$'
    said  "the clock is the exits alone" "^detvm: the guest's clock reads 0\.000022000 s"
    check "another pace makes another clock" 0 "$detvm" run hello --pace 1/1 $tsc $events $cpus
    said  "a nanosecond an instruction" "^detvm: the guest's clock reads 0\.000022089 s"

    # The guest of experiment E1: a loop around a branch nobody can predict, two long string
    # instructions, and first writes to pages the host has not handed out yet.
    check "the count guest is identical over 10 runs" 0 "$detvm" twin count --runs 10 $tsc $events $cpus

    # The planted leak of M4: the counter also runs while the host works for the guest. It
    # must turn the twin check red (status 1), and E1 too.
    check "planted leak: with the host's work in the count, runs differ" 1 \
        "$detvm" twin hello --leak host-work $tsc $events $cpus
    said  "the report says the runs did the same after different work" \
        '^  The same exit in both runs, after different amounts of work'
    check "experiment E1 in the small: every round comes to the listing's count" 0 \
        "$detvm" count --rounds 300 --storm 100000 --neighbour 2000 --forget-every 5 $cpus
    said  "both counters were exact" '^exact: every round'
    check "planted leak: E1 with the host's work in the count is not exact" 1 \
        "$detvm" count --rounds 20 --leak host-work --keep 1 $cpus
    said  "the experiment says so" '^NOT EXACT'
else
    # detvm does not pick another clock by itself: a run that was asked to follow the guest's
    # work and cannot is refused (status 2), and the refusal names the way out.
    check "without a counter detvm refuses the clock that needs one" 2 "$detvm" run hello $tsc $events $cpus
    said  "the refusal names the other clock" '--clock exits'
fi

# ---- Milestone M5: a stop at an exact count of work -----------------------------------------

if [ "$exact" -eq 1 ]; then
    # One instruction at a time. W rises by one for each, and the instruction that calls the
    # monitor arrives as the exit it is, at the count before it.
    check "hello, one instruction at a time" 0 "$detvm" step hello --max-steps 7 $tsc $cpus
    said  "the fifth step is the fifth instruction" '^step +5: w=5 rip=0x100b .* one instruction$'
    said  "the port write is an exit, and is not counted" '^step +6: w=5 rip=0x100b .* an exit: out port=0x3f8 data=68$'
    said  "no step shows in the guest's flags" '^step +7: w=6 rip=0x1006 rflags=0x2 '

    # Done-when 1: a guest that spins for ever with interrupts on. The tick guest counts in
    # a loop of two instructions and never calls the monitor from it. A timer interrupts
    # it, and the handler prints where: the address the loop was at, and the count.
    check "a spinning guest is interrupted by its timer" 0 "$detvm" run tick --trace $tsc $cpus
    if [ "$(grep -c -E '^0000103[68] [0-9a-f]{8}$' "$output")" -eq 8 ]; then
        echo "ok: eight ticks, each found the loop"
    else
        echo "FAILED: the tick guest did not print eight ticks in its loop"
        failed=1
    fi
    said  "the monitor stopped the guest where a tick was due" '^ +[0-9]+ w=[0-9]+ rip=0x103[68] stop$'
    said  "eight stops, each at an exact count" '^detvm: 8 stops at an exact count of work'
    check "the tick guest is identical over 8 runs on different cores" 0 \
        "$detvm" twin tick --runs 8 --out "$work/tick" $tsc $cpus
    # Before this milestone that guest hung, and it still does when asked to run that way.
    check "with events at exits the tick guest never gets its tick" 2 \
        "$detvm" run tick --events exits --stall-seconds 2 $tsc $cpus

    # The exit budget of M0 is now also a budget of work, and it ends a guest that never
    # exits, at exactly the count asked for (status 3: the guest did not halt).
    check "a budget of work ends a guest that spins without an exit" 3 \
        "$detvm" run "$work/spin" --max-work 1000000 $tsc $cpus
    said  "at exactly the count" '^detvm: on CPU [0-9]+: work limit reached after 0 exits, w=1000000, rip=0x1000'
    check "a guest ended by its budget is identical over 4 runs" 0 \
        "$detvm" twin spin-incs --max-work 1000003 --runs 4 $tsc $cpus

    # Done-when 2 and 3 in the small: experiment E2. Stops at counts a seed draws, and at
    # each the guest's registers against the loop's listing.
    check "experiment E2 in the small: every stop lands on its count" 0 \
        "$detvm" stops --stops 300 --gap 50000 $tsc $cpus
    said  "every loop was exact" '^exact: every stop landed'
    # Done-when 7 where it is plainest: the stop is made where the counter's interrupt
    # leaves the guest, and the registers are not the listing's.
    check "planted leak: a stop without the single steps is not exact" 1 \
        "$detvm" stops spin-nops --stops 100 --leak no-step --keep 1 $tsc $cpus
    said  "the experiment says so" '^NOT EXACT'
    # A margin that is too small is found out by the monitor itself, and never passed over.
    check "a margin smaller than the skid is reported as a missed stop" 1 \
        "$detvm" stops spin-nops --stops 100 --margin 8 $tsc $cpus
    said  "the monitor says which stop it missed" 'one MISSED: asked for at w='

    # Seeded preemption on the tick guest: the seed's points make the timer fire early, so
    # the ticks find the loop at other counts. The same seed, the same run.
    check "the tick guest preempted by seed is identical over 4 runs" 0 \
        "$detvm" twin tick --preempt 2000000 --runs 4 --out "$work/tick-seed0" $tsc $cpus
    check "the tick guest preempted by another seed" 0 \
        "$detvm" run tick --preempt 2000000 --seed 1 --out "$work/tick-seed1" $tsc $cpus
    if ! cmp -s "$work/tick/run-1.console" "$work/tick-seed0/run-1.console" \
        && ! cmp -s "$work/tick-seed0/run-1.console" "$work/tick-seed1/run-1.console" \
        && grep -q ' preempt$' "$work/tick-seed0/run-1.trace"; then
        echo "ok: preemption moved the ticks, and another seed moved them elsewhere"
    else
        echo "FAILED: the seed does not decide where the tick guest is preempted"
        failed=1
    fi
    check "a preempted run replays from its record" 0 "$detvm" replay "$work/tick-seed0" --run 3 $cpus
    said  "the replay is the recorded run" '^identical: the replay is the recorded run'

    # Done-when 7 as the milestone words it: with the steps left out, the twin check turns
    # red. The guest is the tick guest with forty instructions added to its loop: in a loop
    # of two the interrupt arrives the same number of instructions late nearly every time.
    "$detvm" image tick > "$work/tick.bin"
    {
        head -c 8 "$work/tick.bin"
        printf '\142\020'
        tail -c +11 "$work/tick.bin" | head -c 44
        printf '\146\103'
        i=0
        while [ "$i" -lt 40 ]; do printf '\220'; i=$((i + 1)); done
        printf '\353\324'
        tail -c +59 "$work/tick.bin"
    } > "$work/tick-long"
    check "the tick guest with a longer loop is identical over 8 runs" 0 \
        "$detvm" twin "$work/tick-long" --pc --runs 8 $tsc $cpus
    check "planted leak: without the single steps, runs of it differ" 1 \
        "$detvm" twin "$work/tick-long" --pc --runs 8 --leak no-step $tsc $cpus
    said  "the twin check says so" '^DIFFERENT: run [0-9]+ is not run 1'
elif [ "$counted" -eq 1 ]; then
    # detvm does not fall back by itself: a run that was asked to stop its guest at exact
    # counts and cannot is refused (status 2), and the refusal names the way out.
    check "without the step detvm refuses to stop a guest at exact counts" 2 \
        "$detvm" run hello $tsc $cpus
    said  "the refusal says what is missing" 'one instruction at a time'
fi

# A run is written down with the machine that made it, and replayed from what was written.
check "a run is recorded" 0 "$detvm" run hello --out "$work/rec" $tsc $clock $cpus
if grep -q '^host cpu: .' "$work/rec/run-1.record" && grep -q '^host microcode: .' "$work/rec/run-1.record"; then
    echo "ok: the record names the CPU and its microcode ($(grep '^host microcode: ' "$work/rec/run-1.record"))"
else
    echo "FAILED: the record does not name the CPU and its microcode"
    failed=1
fi
check "the record replays to the same run" 0 "$detvm" replay "$work/rec" $cpus
said  "the replay says so" '^identical: the replay is the recorded run'
# A replay on another CPU model or another microcode is refused (status 2). Here the record is
# edited to say that it came from one.
for what in microcode cpu; do
    mkdir "$work/rec-$what"
    cp "$work/rec"/run-1.* "$work/rec-$what/"
    sed "s/^host $what: .*/host $what: another/" "$work/rec/run-1.record" > "$work/rec-$what/run-1.record"
done
check "a record made with another microcode is refused" 2 "$detvm" replay "$work/rec-microcode" $cpus
said  "the refusal says why" 'another microcode'
check "a record made on another CPU model is refused" 2 "$detvm" replay "$work/rec-cpu" $cpus
said  "the refusal says why" 'another CPU model'
# And a record that was changed is found out: one W in its trace is not the one that was run.
mkdir "$work/rec-changed"
cp "$work/rec"/run-1.* "$work/rec-changed/"
sed '3s/ w=[0-9]*/ w=123456/' "$work/rec/run-1.trace" > "$work/rec-changed/run-1.trace"
sed 's/^fingerprint: ..../fingerprint: 0000/' "$work/rec/run-1.record" > "$work/rec-changed/run-1.record"
check "a replay that differs from its record says where" 1 "$detvm" replay "$work/rec-changed" $cpus
said  "the first difference is the changed line" '^DIFFERENT: .*the trace, line 2:'

# ---- Milestone M2: the fixed CPU, seen by flat guests ---------------------------------------

check "detvm describes the fixed CPU" 0 "$detvm" cpu
said  "the description names the microcode register" 'IA32_BIOS_SIGN_ID'

check "the cpuid guest prints what the CPU says about itself" 0 "$detvm" run cpuid $tsc $clock $cpus
said  "the guest reads the fixed CPU's name" '^80000002 0: 68743331 6e654720 746e4920 52286c65$'
said  "the clock leaf says 1 GHz" '^00000015 0: 00000001 00000001 3b9aca00 00000000$'
# An Intel CPU answers a leaf it does not have as its last basic leaf. The fixed CPU's last
# leaf is zeroes, so a guest that asks for a hypervisor's leaf reads zeroes.
said  "the guest finds no hypervisor" '^40000000 0: 00000000 00000000 00000000 00000000$'
said  "the leaf for two kinds of core reads zero" '^0000001a 0: 00000000 00000000 00000000 00000000$'
said  "the last basic leaf is 0x20, as on the real CPU" '^00000000 0: 00000020 756e6547 6c65746e 49656e69$'
check "the CPU is the same over 4 runs on different cores" 0 "$detvm" twin cpuid --runs 4 $tsc $clock $cpus

check "the msr guest reads the registers" 0 "$detvm" run msr $tsc $clock $cpus
said  "the microcode version is the fixed one" '^msr 0000008b = 0000013300000000$'
# Read as a register, the counter is the same clock: a small number, since this guest has
# caused a few dozen exits and no more.
said  "the time-stamp counter reads the monitor's clock as a register too" \
    '^msr 00000010 = 00000000000[0-9a-f]{5}$'
said  "the temperature cannot be read" '^msr 0000019c fault$'
said  "the clock KVM offers its guests cannot be read" '^msr 4b564d01 fault$'
said  "a register the guest owns reads without the monitor" '^msr c0000080 = 0000000000000000$'
said  "the time-stamp counter cannot be written as a register" '^wrmsr 00000010 fault$'
said  "there is no performance counter" '^rdpmc fault$'
check "the registers answer the same over 4 runs" 0 "$detvm" twin msr --runs 4 $tsc $clock $cpus

check "the rand guest asks for hardware randomness" 0 "$detvm" run rand $tsc $clock $cpus
if grep -q 'not an Intel one' "$output"; then
    # AMD's virtualization cannot intercept the two instructions. detvm says so itself.
    echo "note: this host cannot make RDRAND and RDSEED fault. Three checks are left out."
else
    said  "RDRAND faults" '^rdrand: fault$'
    said  "RDSEED faults" '^rdseed: fault$'
    check "with no randomness the runs are identical" 0 "$detvm" twin rand --runs 4 $tsc $clock $cpus
fi

# The two planted leaks of M2. Each must turn the twin check red (status 1).
check "planted leak: with RDRAND back, runs differ" 1 "$detvm" twin rand --leak rdrand $tsc $clock $cpus
said  "the leaking guest printed a random number" 'only: rdrand: [0-9a-f]{8}$'
if [ "$one_core" -eq 0 ]; then
    check "planted leak: with the host's CPUID, runs on two cores differ" 1 \
        "$detvm" twin cpuid --leak host-cpuid $tsc $clock $cpus
else
    echo "note: one core on offer. The host's CPUID is the same in every run, so that leak"
    echo "      cannot be shown here. One check is left out."
fi

# ---- Milestone M7: snapshots, on flat guests -----------------------------------------------
#
# `rewind` runs a guest untouched, and then again with snapshots in it: at each one the
# guest runs ahead, the snapshot is put back, and the guest runs the same stretch again.
# Both times through must be the same, and the whole run must be the untouched one.
# `branch` starts several machines from one snapshot at once. scripts/snapshots.sh is the
# milestone's own check, on the database. Here the two commands are shown to work on the
# small guests, at every burst boundary there is, and each planted leak to be seen.

check "hello, with a snapshot put back at every third exit, is the plain run" 0 \
    "$detvm" rewind hello --every-ms 0 --checkpoint-every 3 $tsc $clock $cpus
said  "each stretch came out the same twice" '^restores: [0-9]+ made, each followed by the same stretch again with the same hashes'
said  "the run with snapshots in it is the run without" '^identical: the run with [0-9]+ snapshots and [0-9]+ restores in it is the plain run'
check "the same in long mode" 0 \
    "$detvm" rewind hello64 --every-ms 0 --checkpoint-every 3 $tsc $clock $cpus
# This guest is refused a model-specific register: an exception is waiting to be delivered
# at some of its snapshots, and comes back as one that is still waiting.
check "a guest with an exception on its way, with a snapshot put back at every seventh exit" 0 \
    "$detvm" rewind msr --every-ms 0 --checkpoint-every 7 $tsc $clock $cpus
check "planted leak: a snapshot put back without the CPU's registers is seen" 1 \
    "$detvm" rewind hello --every-ms 0 --checkpoint-every 3 --leak snapshot-registers $tsc $clock $cpus
said  "the check says in which round" '^DIFFERENT: round 1, the snapshot at '
check "two branches of hello from one snapshot, at once and then each alone" 0 \
    "$detvm" branch hello --at-ms 0 --branches 2 --checkpoint-every 3 $tsc $clock $cpus
said  "a branch with the first machine's seeds is the first machine" \
    "^branch with the first machine's seeds, on CPU [0-9]+: the first machine from the snapshot on"
said  "each branch alone is the branch it was among the others" '^identical: each of the 2 branches, run again alone'
check "a leak of the snapshots is refused where no snapshot is put back" 2 \
    "$detvm" twin hello --leak snapshot-timer $tsc $clock $cpus
said  "the refusal names the command to use" 'Use `detvm rewind`'
check "a snapshot is refused a clock the host moves" 2 \
    "$detvm" rewind hello --leak host-time $tsc $clock $cpus
check "a guest that never says its set-up is complete needs a point for its snapshot" 2 \
    "$detvm" branch hello $tsc $clock $cpus
said  "the refusal names the option" 'Give another --at-ms'
if [ "$exact" -eq 1 ]; then
    # A guest with a timer: the snapshot holds a tick that is on its way, and after it is
    # put back the monitor stops the guest at the exact count of work the tick is due at.
    check "the tick guest, with a snapshot put back at every fifth exit, is the plain run" 0 \
        "$detvm" rewind tick --every-ms 0 --checkpoint-every 5 $tsc $cpus
    said  "the stops after a restore landed where they had landed before" \
        '^stops: after [0-9]+ of the [0-9]+ restores the guest was stopped at an exact count'
    check "planted leak: a snapshot put back without its timer chip is seen" 1 \
        "$detvm" rewind tick --every-ms 0 --checkpoint-every 5 --leak snapshot-timer $tsc $cpus
    said  "the check names the piece of state" 'timer chip'
    check "three branches of the tick guest, each preempted by a seed of its own" 0 \
        "$detvm" branch tick --at-ms 0 --branches 3 --checkpoint-every 5 --preempt 20000 $tsc $cpus
    said  "the three seeds gave three runs" '^at once: 3 branches on [0-9]+ CPUs in [0-9]+ ms, 3 different runs'
fi

# ---- Milestone M8: a campaign, on a flat guest ---------------------------------------------
#
# `explore` runs a campaign: many runs of one guest, each a branch of a snapshot with seeds
# of its own, planned from one seed. A flat guest has no test in it, so every run of it
# counts as failed: it halts and never says how its test ended. That is enough to show the
# command at work on any host: the workers, the report, a recipe and its replay.

# same <name> <file> <file>: the two files are the same.
same() {
    if [ -f "$2" ] && cmp -s "$2" "$3"; then
        echo "ok: $1"
    else
        echo "FAILED: $1"
        diff "$2" "$3" | head -6
        failed=1
    fi
}
# The first of the CPUs that guests run on here.
first_cpu="${DETVM_CPUS:-$("$detvm" cores | tr ' ' ',')}"
first_cpu="${first_cpu%%,*}"

check "a campaign of nine runs of hello, from its boot" 4 \
    "$detvm" explore hello --root boot --most-runs 9 --generation 4 --keep-going --out "$work/flat" $tsc $clock $cpus
said  "the campaign counts its runs and its generations" '^9 runs in 3 generations\. 1 nodes in the tree'
said  "a guest that halts has not passed a test" '^run 8 FAILED: the guest stopped before the test ended: halted$'
check "the same campaign on one CPU" 4 \
    "$detvm" explore hello --root boot --most-runs 9 --generation 4 --keep-going --out "$work/flat-one" $tsc $clock --cpu "$first_cpu"
same  "one seed is one campaign, on one CPU and on all of them" "$work/flat/campaign.report" "$work/flat-one/campaign.report"
check "the recipe of one of its runs replays from the boot" 0 \
    "$detvm" replay "$work/flat/run-5.recipe" $cpus
said  "the replay is the run" "^identical: the replay on CPU [0-9]+ is the campaign's run 5: "
check "a campaign is refused a clock the host moves" 2 \
    "$detvm" explore hello --root boot --leak host-time $tsc $clock $cpus
check "a campaign of a guest that never says its set-up is complete needs another root" 2 \
    "$detvm" explore hello --most-runs 3 $tsc $clock $cpus
said  "the refusal says what was waited for" 'the guest never said that its set-up was complete'

# ---- Milestones M1 to M5: Linux -----------------------------------------------------------------

if [ -n "$guest" ]; then
    kernel="$guest/vmlinux"
    initrd="$guest/initramfs.cpio"

    check "Linux boots, runs a program and halts" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd" $tsc $clock $cpus
    said "the kernel printed its banner" 'Linux version [0-9]'
    said "the kernel found no local interrupt controller" 'No local APIC present'
    said "init ran" '^DETVM-GUEST: init is running'
    said "the guest's date is the fixed one" '^DETVM-GUEST: date 2026-01-01'
    said "a one-second sleep ended" '^DETVM-GUEST: awake'
    # /proc/interrupts: the line of IRQ 0 must show a count that is not zero.
    said "timer interrupts arrived" '^ *0: +[1-9][0-9]* .*timer'
    said "the script reached its end" '^DETVM-GUEST: done'
    said "the kernel halted the machine" 'System halted'
    said "detvm saw the halt" '^detvm: the guest ended: halted'
    # M2: the seed, the speed, and the CPU as the kernel and a program see it.
    said "the kernel's random numbers were seeded before it started" \
        '^\[ +0\.000000\] random: crng init done'
    said "the kernel read its speed from the CPU and measured nothing" \
        'tsc: Detected 1000\.000 MHz processor'
    said "the kernel sees the fixed CPU's name" \
        '^model name[[:space:]]*: 13th Gen Intel\(R\) Core\(TM\) i7-13700KF'
    said "the kernel sees the fixed microcode version" "^microcode[[:space:]]*: 0x133$cr?\$"
    said "the kernel sees a 1 GHz CPU" "^cpu MHz[[:space:]]*: 1000\\.000$cr?\$"
    unsaid "the kernel sees no RDRAND, RDSEED, hypervisor or local APIC" \
        '^flags[[:space:]]*:.* (rdrand|rdseed|hypervisor|apic|x2apic|tsc_adjust) '
    unsaid "the kernel has no complaint about the CPU" \
        'unchecked MSR|old microcode|Disabled fast string'
    # Bit 27 of leaf 1's ecx says "the operating system uses XSAVE". It follows the guest's
    # own register, so it reads 0 in the flat guest and 1 here.
    said "inside Linux, CPUID shows that the kernel switched XSAVE on" \
        "^00000001 0: [0-9a-f]{8} [0-9a-f]{8} [0-9a-f][89a-f][0-9a-f]{6} [0-9a-f]{8}$cr?\$"
    # M3: the kernel keeps time by the counter, which is the monitor's clock.
    said "the kernel keeps time by the time-stamp counter" 'clocksource: Switched to clocksource tsc'
    unsaid "the kernel has no complaint about its clock" \
        'Marking TSC unstable|clocksource: timekeeping watchdog|Clocksource tsc unstable'
    said "the kernel's random numbers reached a program" '^DETVM-GUEST: urandom [0-9a-f]{32}'
    if [ "$virtual" -eq 1 ]; then
        # The sleep took one second of the guest's time, to the hundredth that /proc/uptime
        # shows. On the host's counter it takes whatever the host's clock makes of it.
        before="$(sed -n 's/^DETVM-GUEST: sleeping 1 second(s) at \([0-9.]*\).*/\1/p' "$output")"
        after="$(sed -n 's/^DETVM-GUEST: awake at \([0-9.]*\).*/\1/p' "$output")"
        slept="$(awk -v a="$before" -v b="$after" 'BEGIN { printf "%.2f", b - a }')"
        if [ "$slept" = "1.00" ] || [ "$slept" = "1.01" ]; then
            echo "ok: the one-second sleep took $slept seconds of the guest's time ($before to $after)"
        else
            echo "FAILED: the one-second sleep took $slept seconds of the guest's time ($before to $after)"
            failed=1
        fi
        said "the boot says what it was made of" '^detvm: exits and injected interrupts by kind: .*rdtsc'
    fi

    # With no initramfs the kernel has nothing to run. It panics, and panic=-1 on the command
    # line turns that into a reset. Status 3: the guest ran, and did not end by halting.
    check "a kernel with no file system panics and resets" 3 "$detvm" boot --kernel "$kernel" $tsc $clock $cpus
    said "the kernel panicked" 'Kernel panic'
    said "detvm saw the reset" '^detvm: the guest ended: reset requested by the guest'

    if [ "$virtual" -eq 1 ]; then
        # The seed must be what makes the kernel's generator ready at once. Without it the
        # line comes late: the kernel has to collect its own randomness first, which it does
        # by reading the counter in a loop until a few ticks have passed.
        check "a kernel given no seed still boots" 0 \
            "$detvm" boot --kernel "$kernel" --initrd "$initrd" --no-rng-seed $clock $cpus
        unsaid "without the seed the kernel's random numbers are not ready at the start" \
            '^\[ +0\.000000\] random: crng init done'
    else
        # That loop is why the boot without a seed is left out on the host's counter: there
        # the reads do not exit, the guest's clock stands still, and the ticks never come.
        echo "note: the boot without a seed is left out. On the host's counter it never ends."
    fi

    if [ "$virtual" -eq 1 ]; then
        # An idle guest costs no real time: the clock jumps to the next tick. Ten minutes of
        # sleep are 150,000 ticks, and nothing in between.
        check "a guest that sleeps ten minutes" 0 "$detvm" boot --kernel "$kernel" --initrd "$initrd" \
            --cmdline "console=ttyS0 noapic tsc=reliable random.trust_cpu=off panic=-1 detvm.sleep=600" $clock $cpus
        said "the guest's clock moved ten minutes" "^detvm: the guest's clock reads 60[0-9]\\.[0-9]* s"
        grep -E '^detvm: the guest.s clock reads' "$output"

        # The goal of milestone M3. Three boots, each on another core: every exit and every
        # injected interrupt, the state hash every 100 exits, the registers, the console and
        # all of memory must be the same.
        check "three boots of Linux are identical" 0 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --runs 3 --out "$work/twin" $clock $cpus
        said "the twin check says so" '^identical: 3 runs'
        said "the boots were compared at many points" '^identical: .* [0-9]{3,} state hashes each'

        # How often the monitor looks must not change what the guest does. Before M3 it did:
        # a look takes time, and time was the host's.
        check "two boots hashed every 7 exits are identical" 0 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --checkpoint-every 7 \
            --out "$work/often" $clock $cpus
        if cmp -s "$work/twin/run-1.trace" "$work/often/run-1.trace" \
            && cmp -s "$work/twin/run-1.console" "$work/often/run-1.console"; then
            echo "ok: hashing 14 times as often changed no exit and no byte of the console ($(wc -l < "$work/twin/run-1.trace") events)"
        else
            echo "FAILED: the boot hashed every 7 exits is not the boot hashed every 100"
            failed=1
        fi

        # The seed decides the kernel's random numbers, and nothing else does.
        check "a boot with another seed" 0 \
            "$detvm" boot --kernel "$kernel" --initrd "$initrd" --seed 1 --out "$work/seed1" $clock $cpus
        for what in boot_id urandom; do
            for run in twin/run-1 twin/run-2 seed1/run-1; do
                grep "^DETVM-GUEST: $what " "$work/$run.console" > "$work/$what-$(basename "$(dirname "$run")")-$(basename "$run")"
            done
            if [ -s "$work/$what-twin-run-1" ] \
                && cmp -s "$work/$what-twin-run-1" "$work/$what-twin-run-2" \
                && ! cmp -s "$work/$what-twin-run-1" "$work/$what-seed1-run-1"; then
                echo "ok: $what is the same on two boots with one seed, and another with another seed"
            else
                echo "FAILED: $what does not follow the seed"
                cat "$work/$what-twin-run-1" "$work/$what-twin-run-2" "$work/$what-seed1-run-1"
                failed=1
            fi
        done

        # The planted leaks, on the whole kernel. Each must turn the twin check red.
        check "planted leak: with host time in the clock, two boots differ" 1 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --leak host-time $clock $cpus
        said "the report says where the boots part" '^The runs agree for their first [0-9]+ events'
        check "planted leak: with the host's counter, two boots differ" 1 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --leak host-tsc $clock $cpus

        # Both boots, on their two cores, saw the same CPU: /proc/cpuinfo and every CPUID leaf.
        for run in 1 2; do
            sed -n '/^DETVM-GUEST: cpuinfo/,/^DETVM-GUEST: cpu end/p' "$work/twin/run-$run.console" \
                > "$work/cpu-$run"
        done
        if [ "$(wc -l < "$work/cpu-1")" -gt 50 ] && cmp -s "$work/cpu-1" "$work/cpu-2"; then
            echo "ok: both boots saw the same /proc/cpuinfo and the same CPUID ($(wc -l < "$work/cpu-1") lines)"
        else
            echo "FAILED: the two boots did not see the same CPU"
            diff "$work/cpu-1" "$work/cpu-2" | head -20
            failed=1
        fi

        # A boot is replayed from its record: the kernel, the initramfs, the seed and the
        # clock are the ones the record names.
        check "a boot replays from its record" 0 "$detvm" replay "$work/twin" --run 2 $cpus
        said  "the replay is the recorded boot" '^identical: the replay is the recorded run'
        # And so is a record that one `boot --out` wrote. Until 2026-12-03 the replay of such
        # a record kept no trace of its own, and called every one of them different.
        check "a single boot replays from its record" 0 "$detvm" replay "$work/seed1" $cpus
        said  "the replay is the recorded boot" '^identical: the replay is the recorded run'

        if [ "$counted" -eq 1 ]; then
            # The goal of milestone M4. The three boots above ran on the clock that follows
            # the guest's work. Every event of their traces carries W, and the traces are
            # the same: W was the same at every exit.
            unmarked="$(grep -c -v -E '^ *[0-9]+ w=[0-9]+ rip=' "$work/twin/run-1.trace")"
            last="$(tail -n 1 "$work/twin/run-1.trace" | sed 's/.* w=\([0-9]*\) .*/\1/')"
            if [ "$unmarked" -eq 0 ] && [ "${last:-0}" -gt 1000000 ] \
                && cmp -s "$work/twin/run-1.trace" "$work/twin/run-2.trace" \
                && cmp -s "$work/twin/run-1.trace" "$work/twin/run-3.trace"; then
                echo "ok: W is the same at every exit of three boots (w=$last at the end, $(wc -l < "$work/twin/run-1.trace") events)"
            else
                echo "FAILED: the boots do not agree on W at every exit"
                failed=1
            fi
            # The same on the clock of M3, with W recorded and not used. There time does not
            # depend on W, so a count that differed would show as itself: the same exits
            # after different work.
            check "three boots on the exit clock agree on W at every exit" 0 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" --runs 3 \
                $exits --work instructions $events $cpus
            check "three boots counted in conditional branches are identical" 0 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" --runs 3 --work branches $events $cpus
            check "planted leak: with the host's work in the count, two boots differ" 1 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" --leak host-work $events $cpus
            said "the boots part at the first exit" '^The runs agree for their first 0 events'
        fi

        if [ "$exact" -eq 1 ]; then
            # Milestone M5 on a kernel. Done-when 1: a process that never asks the kernel
            # for anything shares the one CPU with a sleeper. The sleep ends only if the
            # kernel's timer interrupts the loop, and the timer fires only if the monitor
            # stops the guest where the tick is due.
            check "a spinning process is preempted by the kernel's timer" 0 \
                "$detvm" boot --kernel "$kernel" --initrd "$initrd" --append detvm.spin $cpus
            said "the sleeper woke up next to the spinner" '^DETVM-GUEST: the spinner was preempted'
            said "the monitor stopped the guest at exact counts" '^detvm: [0-9]+ stops at an exact count of work'
            check "two boots with a spinning process are identical" 0 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" --append detvm.spin $cpus
            check "with events at exits the spinning process hangs the guest" 2 \
                "$detvm" boot --kernel "$kernel" --initrd "$initrd" --append detvm.spin \
                --events exits --stall-seconds 3 $cpus

            # A budget of work ends a boot in the middle, at the same instruction each time.
            check "two boots ended by a budget of work are identical" 0 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" --max-work 20000000 $cpus
            said "both ended on the budget" '^detvm: run 2 on CPU [0-9]+: work limit reached after [0-9]+ exits, w=20000000,'

            # Done-when 4 and 5 in the small: seeded preemption, and a program of two
            # threads with a race. What is left of their shared number says where the
            # kernel switched between them. `scripts/preempt-seeds.sh` runs a hundred seeds.
            race="--append detvm.race=300000 --preempt 100000"
            check "three boots preempted by seed are identical" 0 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" $race --runs 3 \
                --out "$work/race-a" $cpus
            check "a boot preempted at other points" 0 \
                "$detvm" boot --kernel "$kernel" --initrd "$initrd" $race --preempt-seed 1 \
                --out "$work/race-b" $cpus
            for run in race-a/run-1 race-a/run-3 race-b/run-1; do
                grep '^DETVM-GUEST: race ' "$work/$run.console" > "$work/race-$(echo "$run" | tr / -)"
            done
            if [ -s "$work/race-race-a-run-1" ] \
                && cmp -s "$work/race-race-a-run-1" "$work/race-race-a-run-3" \
                && ! cmp -s "$work/race-race-a-run-1" "$work/race-race-b-run-1"; then
                echo "ok: the race ends the same for one seed ($(tr -d '\r' < "$work/race-race-a-run-1")) and otherwise for another ($(tr -d '\r' < "$work/race-race-b-run-1"))"
            else
                echo "FAILED: the race does not follow the seed of the preemption"
                cat "$work"/race-race-*
                failed=1
            fi
            check "a preempted boot replays from its record" 0 "$detvm" replay "$work/race-a" --run 2 $cpus
            said  "the replay is the recorded boot" '^identical: the replay is the recorded run'

            # Done-when 7 on the whole kernel.
            check "planted leak: without the single steps, two preempted boots differ" 1 \
                "$detvm" twin --kernel "$kernel" --initrd "$initrd" $race --leak no-step $cpus
            said "the report says where the boots part" '^The runs agree for their first [0-9]+ events'
        fi
    else
        # On the host's counter two boots differ, as they did before M3.
        check "with the host's counter, two boots differ" 1 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --out "$work/twin" $tsc $clock $cpus
        said "the report counts the events the boots share" '^The runs agree for their first [0-9]+ events'
        # Both boots still saw the same CPU: /proc/cpuinfo and every CPUID leaf.
        for run in 1 2; do
            sed -n '/^DETVM-GUEST: cpuinfo/,/^DETVM-GUEST: cpu end/p' "$work/twin/run-$run.console" \
                > "$work/cpu-$run"
        done
        if [ "$(wc -l < "$work/cpu-1")" -gt 50 ] && cmp -s "$work/cpu-1" "$work/cpu-2"; then
            echo "ok: both boots saw the same /proc/cpuinfo and the same CPUID ($(wc -l < "$work/cpu-1") lines)"
        else
            echo "FAILED: the two boots did not see the same CPU"
            diff "$work/cpu-1" "$work/cpu-2" | head -20
            failed=1
        fi
    fi
fi

# ---- Milestone M6: devices, the agent and a database ------------------------------------------
#
# The second guest: the agent as its first program, one node per network namespace, and a
# Redis server with a seeded client. `guest/redis/initramfs.sh` builds redis.cpio, and
# `guest/disk/build.sh` the disk a node starts with. Without both files this part is left
# out.
#
#   REDIS_OPS=400   how many commands each of the client's four connections sends

# Devices are for a kernel, and what cannot work is refused before anything runs.
check "a flat guest gets no devices" 2 "$detvm" run hello --net 1 $tsc $clock $cpus
said  "the refusal says why" 'a flat guest has no driver for them'

nodes="$guest/redis.cpio"
disk="$guest/disk.img"
if [ -n "$guest" ] && [ -f "$nodes" ] && [ -f "$disk" ]; then
    ops="${REDIS_OPS:-400}"
    commands=$((4 * ops))
    # Left unquoted where they are used: the words every run of this guest is given.
    machine="--kernel $kernel --initrd $nodes"
    redis="$machine --disk $disk --net 2 --entropy --append detvm.ops=$ops"
    # A kernel's complaints about a device or a file system.
    trouble='BUG:|WARNING:|Call Trace|I/O error|EXT4-fs error|blk_update_request|virtio.*(failed|error)'
    disk_before="$(cksum < "$disk")"

    printf 'abc' > "$work/odd.img"
    check "a disk image that is not whole sectors is refused" 2 \
        "$detvm" boot $machine --disk "$work/odd.img" $tsc $clock $cpus
    said  "the refusal says why" 'cannot be a disk'
    check "a disk image that is not there is refused" 2 \
        "$detvm" boot $machine --disk "$work/no-such.img" $tsc $clock $cpus
    check "a disk of no size is refused" 2 "$detvm" boot $machine --disk blank:0 $tsc $clock $cpus
    check "more devices than interrupt lines are refused" 2 \
        "$detvm" boot $machine --net 9 $tsc $clock $cpus
    said  "the refusal says how many a machine holds" 'a machine holds at most 8'
    check "a leak in a device that is not there is refused" 2 \
        "$detvm" twin $machine --disk "$disk" --leak net-thread $tsc $clock $cpus

    # Step 1 of the milestone, on the first guest: the kernel finds every device.
    check "Linux finds a disk, two network cards and the entropy device" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd" --disk blank:8 --net 2 --entropy \
        $tsc $clock $cpus
    said "the kernel was told where the devices are" \
        'Kernel command line: .*virtio_mmio\.device=4K@0xd0000000:5 virtio_mmio\.device=4K@0xd0001000:10'
    said "the kernel found the disk and its size" \
        'virtio_blk virtio0: \[vda\] 16384 512-byte logical blocks'
    said "the disk has its interrupt line" '^ *5: +[0-9]+ +XT-PIC +virtio0'
    said "a card has a line on the second interrupt controller" '^ *10: +[0-9]+ +XT-PIC +virtio1'
    said "the entropy device has its line" '^ *9: +[0-9]+ +XT-PIC +virtio3'
    said "the kernel asked the entropy device for bytes" \
        '^detvm: the entropy device gave [1-9][0-9]* bytes'
    unsaid "the kernel has no complaint about a device" "$trouble"

    # Step 3: two nodes, each with a network stack of its own, and the switch between them.
    check "two nodes ping each other through the switch" 0 \
        "$detvm" boot $machine --net 2 --append "detvm.plan=ping" $tsc $clock $cpus
    said "the agent is the guest's first program" '^DETVM-AGENT: plan ping'
    said "every ping was answered" "^3 packets transmitted, 3 packets received, 0% packet loss$cr?\$"
    said "the frames went through the switch" \
        '^detvm: the switch: [1-9][0-9]* frames in \([0-9]+ bytes\), [1-9][0-9]* copies sent on, [1-9][0-9]* arrived, 0 refused'
    said "both cards sent and received" \
        '^detvm: network card 1: [1-9][0-9]* frames sent, [1-9][0-9]* received, 0 lost'
    # Step 4: the run ends when the guest says so, with the guest's exit code.
    said "the guest ended the run through the DST port" \
        '^detvm: the guest ended: the guest ended the run with exit code 0 '
    said "the agent said when its set-up was complete" 'Its set-up was complete at [0-9.]+ s'

    check "a test that fails gives the run its exit code" 4 \
        "$detvm" boot $machine --disk "$disk" --net 1 --append "detvm.plan=file detvm.file=read" \
        $tsc $clock $cpus
    said "the guest's exit code is the test's" \
        '^detvm: the guest ended: the guest ended the run with exit code 1 '

    # Done-when 5: a file written and synced in the guest is in the disk image afterwards.
    text="kept-by-detvm-$$"
    check "a node writes a file to its disk and syncs" 0 \
        "$detvm" boot $machine --disk "$disk" --net 1 \
        --append "detvm.plan=file detvm.text=$text" --disk-out "$work/file" $tsc $clock $cpus
    said "the node mounted the disk" 'EXT4-fs \(vda\): mounted filesystem'
    said "the file was written" "^DETVM-FILE: written and synced: DETVM-FILE-CONTENT $text$cr?\$"
    unsaid "the kernel has no complaint about the disk" "$trouble"
    # An image is mostly zero bytes, and a grep that reads lines makes one line of them: the
    # one in the rig's machine took minutes over it and then missed the text, which lies
    # behind a zero byte. So the zero bytes are taken out first.
    if LC_ALL=C tr -d '\000' < "$work/file/run-1.disk-0.img" 2>/dev/null \
        | LC_ALL=C grep -F -q "DETVM-FILE-CONTENT $text"; then
        echo "ok: the file's content is in the disk image the run left"
    else
        echo "FAILED: the disk image the run left does not hold the file's content"
        failed=1
    fi
    if [ "$(cksum < "$disk")" = "$disk_before" ]; then
        echo "ok: the image the disk started from was not written to"
    else
        echo "FAILED: the run changed the image its disk started from"
        failed=1
    fi
    check "a second boot finds the file on that disk" 0 \
        "$detvm" boot $machine --disk "$work/file/run-1.disk-0.img" --net 1 \
        --append "detvm.plan=file detvm.file=read" $tsc $clock $cpus
    said "the file is there" "^DETVM-FILE: the disk holds: DETVM-FILE-CONTENT $text$cr?\$"
    # Where the host has the tools of ext4, it looks at the image as a file system: clean,
    # and the file reads out of it. (The rig's machine has no such tools.)
    fsck="$(command -v e2fsck || ls /sbin/e2fsck 2>/dev/null)"
    debugfs="$(command -v debugfs || ls /sbin/debugfs 2>/dev/null)"
    if [ -n "$fsck" ] && [ -n "$debugfs" ]; then
        check "the file system in that image is clean" 0 "$fsck" -fn "$work/file/run-1.disk-0.img"
        if "$debugfs" -R 'cat /detvm-file' "$work/file/run-1.disk-0.img" 2>/dev/null \
            | grep -q "DETVM-FILE-CONTENT $text"; then
            echo "ok: the host reads the file out of the image"
        else
            echo "FAILED: the host cannot read the file out of the image"
            failed=1
        fi
    fi

    # The way a modern database reaches its disk: io_uring, several requests handed over
    # at once, with the kernel's cache left out.
    check "a program writes, syncs and reads back through io_uring" 0 \
        "$detvm" boot $machine --disk "$disk" --net 1 --append "detvm.plan=uring" $tsc $clock $cpus
    said "every block read back as written" \
        '^DETVM-URING: ok: 8 blocks of 4096 bytes written, synced and read back through io_uring'
    unsaid "the kernel has no complaint about the disk" "$trouble"

    # Done-when 1: the database, and the client that checks it.
    check "Redis serves the seeded workload to its end" 0 \
        "$detvm" boot $redis --out "$work/redis" --disk-out "$work/redis" $tsc $clock $cpus
    said "the server came up on its node" 'Ready to accept connections tcp'
    said "every reply was the one the client's model expects" \
        "^DETVM-WORKLOAD: seed [0-9]+, 4 connections, $commands commands: 0 wrong replies"
    said "the run's exit code came from the guest" \
        '^detvm: the guest ended: the guest ended the run with exit code 0 '
    said "the client's three assertions held" '3 assertions, which held 3 times and failed 0 times'
    said "the server wrote to its disk and had every write made durable" \
        '^detvm: disk 0: [0-9]+ reads \([0-9]+ bytes\), [1-9][0-9]* writes \([0-9]+ bytes\), [1-9][0-9]* flushes, 0 requests refused'
    said "no frame was lost" '^detvm: network card 0: [1-9][0-9]* frames sent, [1-9][0-9]* received, 0 lost'
    unsaid "no device gave up on its driver" 'gave up on the guest'
    unsaid "the kernel has no complaint" "$trouble"
    # What was acknowledged is on the disk: the server starts again on the image the run
    # left, and the client reads back every key the same seed wrote.
    check "Redis starts again on the disk the run left, and every key is there" 0 \
        "$detvm" boot $machine --disk "$work/redis/run-1.disk-0.img" --net 2 --entropy \
        --append "detvm.plan=verify detvm.ops=$ops" $tsc $clock $cpus
    said "the server loaded its log from the disk" 'DB loaded from append only file'
    said "every key read as it was written" \
        '^DETVM-WORKLOAD: seed [0-9]+, 4 connections, [1-9][0-9]* keys read back: 0 wrong replies'
    said "the client's two assertions held" '2 assertions, which held 2 times and failed 0 times'

    if [ "$virtual" -eq 1 ]; then
        # Done-when 2: twin runs are identical, in everything the check compares and in the
        # two things a person can look at afterwards: the disks and the list of packets.
        check "two runs of the Redis workload are identical" 0 \
            "$detvm" twin $redis --out "$work/twin" --disk-out "$work/twin" $clock $cpus
        said "the check compared the runs and found no difference" '^identical: 2 runs'
        if cmp -s "$work/twin/run-1.disk-0.img" "$work/twin/run-2.disk-0.img"; then
            echo "ok: the two runs left the same disk, byte for byte"
        else
            echo "FAILED: the two runs left different disks"
            failed=1
        fi
        packets="$(grep -c ' sends ' "$work/twin/run-1.journals" 2>/dev/null)"
        if [ "${packets:-0}" -gt 100 ] && cmp -s "$work/twin/run-1.journals" "$work/twin/run-2.journals"; then
            echo "ok: the two runs sent the same $packets frames through the switch at the same times"
        else
            echo "FAILED: the two runs' lists of packets differ, or are too short (${packets:-0} frames)"
            failed=1
        fi
        check "the Redis run replays from its record" 0 "$detvm" replay "$work/twin" --run 2 $cpus
        said  "the replay is the recorded run" '^identical: the replay is the recorded run'

        # Done-when 4: other seeds, other latencies and another order of packets.
        # sends <journals>: the frames in the order they were sent, by content and target.
        sends() {
            sed -n 's/^t=[0-9]* port [0-9]* sends .* frame \([0-9a-f]*\) to port \([0-9]*\) as packet.*/\1 \2/p' "$1"
        }
        # latencies <journals>: how long each frame was given to arrive, in nanoseconds.
        latencies() {
            sed -n 's/^t=\([0-9]*\) port .* due t=\([0-9]*\)$/\1 \2/p' "$1" \
                | while read -r sent due; do echo $((due - sent)); done
        }
        workload() { grep '^DETVM-WORKLOAD: ' "$1" | tr -d '\r'; }
        check "the same seed with another seed for the devices' timing" 0 \
            "$detvm" boot $redis --device-seed 1 --out "$work/timing" $clock $cpus
        sends "$work/twin/run-1.journals" > "$work/sends-a"
        sends "$work/timing/run-1.journals" > "$work/sends-b"
        latencies "$work/twin/run-1.journals" > "$work/latencies-a"
        latencies "$work/timing/run-1.journals" > "$work/latencies-b"
        if [ -s "$work/latencies-a" ] && ! cmp -s "$work/latencies-a" "$work/latencies-b"; then
            echo "ok: another device seed gives other latencies (the first frame: $(head -n 1 "$work/latencies-a") ns and $(head -n 1 "$work/latencies-b") ns)"
        else
            echo "FAILED: another device seed gave the same latencies"
            failed=1
        fi
        if [ -s "$work/sends-a" ] && ! cmp -s "$work/sends-a" "$work/sends-b"; then
            echo "ok: another device seed gives another order of packets"
        else
            echo "FAILED: another device seed gave the same order of packets"
            failed=1
        fi
        if [ "$(workload "$work/twin/run-1.console")" = "$(workload "$work/timing/run-1.console")" ]; then
            echo "ok: and the same workload with the same replies: $(workload "$work/timing/run-1.console" | sed 's/.*commands: //')"
        else
            echo "FAILED: another device seed changed the workload or its replies"
            failed=1
        fi
        check "another seed for the run" 0 "$detvm" boot $redis --seed 1 --out "$work/seed" $clock $cpus
        sends "$work/seed/run-1.journals" > "$work/sends-c"
        if [ -s "$work/sends-c" ] && ! cmp -s "$work/sends-a" "$work/sends-c" \
            && [ "$(workload "$work/twin/run-1.console")" != "$(workload "$work/seed/run-1.console")" ]; then
            echo "ok: another seed gives another workload and another order of packets"
        else
            echo "FAILED: another seed gave the same workload or the same order of packets"
            failed=1
        fi

        # Done-when 7: the two planted leaks. Each must turn the twin check red (status 1).
        check "planted leak: a disk as slow as the host's clock says" 1 \
            "$detvm" twin $redis --leak disk-host-time $clock $cpus
        said "the report says where the runs part" '^The runs agree for their first [0-9]+ events'
        if [ "$one_core" -eq 0 ]; then
            check "planted leak: frames carried by a second thread" 1 \
                "$detvm" twin $redis --leak net-thread $clock $cpus
            said "the report says where the runs part" '^The runs agree for their first [0-9]+ events'
        else
            echo "note: one core on offer. A second thread has no core of its own to race the guest"
            echo "      from, so that leak may not show here. One check is left out."
        fi

        # Experiment E5's counting must not be something the guest can see.
        check "the pages written to are counted, 100 ms at a time" 0 \
            "$detvm" boot $redis --dirty-every-ms 100 --out "$work/dirty" $clock $cpus
        said "the counts are printed" '^detvm: pages written to, in [0-9]+ stretches'
        if cmp -s "$work/dirty/run-1.trace" "$work/twin/run-1.trace"; then
            echo "ok: with the counting on, the guest ran the very same run"
        else
            echo "FAILED: counting the pages written to changed the run"
            failed=1
        fi

        if [ "$exact" -eq 1 ]; then
            # The devices must be right under both ways of delivering what is due, and
            # under seeded preemption, which is how other interleavings are reached.
            check "with events at exits, two runs of Redis are identical" 0 \
                "$detvm" twin $redis --events exits $cpus
            check "preempted by seed, two runs of Redis are identical" 0 \
                "$detvm" twin $redis --preempt 100000 --out "$work/preempted" $cpus
            if [ "$(grep -c ' preempt$' "$work/preempted/run-1.trace")" -gt 10 ] \
                && grep -q "^DETVM-WORKLOAD: .* $commands commands: 0 wrong replies" "$work/preempted/run-1.console"; then
                echo "ok: the workload ran to its end across $(grep -c ' preempt$' "$work/preempted/run-1.trace") points of preemption"
            else
                echo "FAILED: the preempted run did not finish the workload, or was not preempted"
                failed=1
            fi
        fi
    else
        # On the host's counter two runs differ, and the database must work all the same.
        check "with the host's counter, two runs of Redis differ" 1 \
            "$detvm" twin $redis $tsc $clock $cpus
    fi
elif [ -n "$guest" ]; then
    echo "note: $nodes or $disk is missing, so the checks of milestone M6 that need the second"
    echo "      guest are left out. guest/redis/initramfs.sh and guest/disk/build.sh make them."
fi

# ---- Milestone M7: snapshots, on the database ---------------------------------------------------
#
# The same two commands on the second guest, with its disk, its two network cards and its
# entropy device: what a snapshot has to hold there is requests and frames on their way.
# In short here. scripts/snapshots.sh does the milestone's hundred rounds and eight branches.

if [ -n "$guest" ] && [ -f "$nodes" ] && [ -f "$disk" ] && [ "$virtual" -eq 1 ]; then
    check "Redis, with a snapshot put back every 20 ms of its time, is the plain run" 0 \
        "$detvm" rewind $redis --every-ms 20 $clock $cpus
    said  "each stretch came out the same twice" '^restores: [0-9]+ made, each followed by the same stretch again with the same hashes'
    said  "the run with snapshots in it is the run without" '^identical: the run with [0-9]+ snapshots and [0-9]+ restores in it is the plain run'
    said  "the workload ran to its end in it" 'the run with snapshots on CPU [0-9]+: the guest ended the run with exit code 0 '
    # The three planted leaks. Each must turn the check red (status 1), and the check must
    # name what was left out.
    check "planted leak: a snapshot put back without its timer chip is seen" 1 \
        "$detvm" rewind $redis --every-ms 20 --leak snapshot-timer $clock $cpus
    said  "the check names the piece of state" 'the pieces that differ are .*timer chip'
    check "planted leak: a snapshot put back without the CPU's registers is seen" 1 \
        "$detvm" rewind $redis --every-ms 20 --leak snapshot-registers $clock $cpus
    # The pages a device wrote are not on KVM's list of written pages. A restore that goes
    # by that list alone leaves them as the guest's second time through finds them.
    check "planted leak: a restore that leaves the pages a device wrote is seen" 1 \
        "$detvm" rewind $redis --every-ms 10 --leak snapshot-device-pages $clock $cpus
    said  "the check names the piece of state" 'the pieces that differ are .*memory'
    if [ "$exact" -eq 1 ]; then
        # The run that found the last hole of the milestone. Preempted by seed 2, one of its
        # 378 snapshots falls on a burst boundary at which the guest is handed an interrupt
        # as the next thing, right after a read of the counter. A clean point moves the
        # guest's instruction pointer past that read, the trace's line for the interrupt
        # carries the pointer, and the run with snapshots was three bytes off the run
        # without in that one line.
        check "preempted by seed 2, Redis with a snapshot put back every 5 ms is the plain run" 0 \
            "$detvm" rewind $redis --seed 2 --preempt 100000 --every-ms 5 $cpus
        said  "the run with snapshots in it is the run without" '^identical: the run with [0-9]+ snapshots and [0-9]+ restores in it is the plain run'
    fi
    check "three branches of Redis from one snapshot, at once and then each alone" 0 \
        "$detvm" branch $redis --branches 3 $clock $cpus
    said  "the snapshot was taken when the guest said its set-up was complete" '^snapshot: at [0-9.]+ ms of the guest.s time, after [0-9]+ exits'
    said  "a branch with the first machine's seeds is the first machine" \
        "^branch with the first machine's seeds, on CPU [0-9]+: the first machine from the snapshot on"
    said  "the three seeds gave three runs" '^at once: 3 branches on [0-9]+ CPUs in [0-9]+ ms, 3 different runs'
    said  "each branch alone is the branch it was among the others" '^identical: each of the 3 branches, run again alone'
fi

# ---- Milestone M8: a campaign, on a planted race ----------------------------------------------
#
# The guest is the program of guest/planted: two threads pass through a section that
# nothing guards, and on one CPU both are in it only when the kernel switches threads
# inside a window of a few instructions. Seeded preemption decides where threads are
# switched, so this needs a host that stops a guest at an exact count of its work.
# In short here. scripts/explore.sh does the milestone's campaigns and its ten thousand runs.

# Left unquoted where it is used: the words every campaign on this guest is given.
race="--kernel ${kernel:-none} --initrd $nodes --net 1 --budget-ms 2000"
if [ -n "$guest" ] && [ -f "$nodes" ] && [ "$virtual" -eq 1 ] && [ "$exact" -eq 0 ]; then
    # A host that cannot stop a guest at a count of its work. No seed switches the guest's
    # threads here, so a campaign cannot find this race. It is still a campaign: a root
    # where the guest's set-up is complete, branches with seeds of their own, a report, and
    # one seed is one campaign.
    check "a campaign on the planted program, on a host where no seed switches threads" 0 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=200" \
        --most-runs 9 --generation 4 --out "$work/unswitched" $clock $cpus
    said  "nine runs, and none of them failed" '^9 runs in 3 generations\. 1 nodes in the tree.* 0 runs failed\.$'
    said  "the plain run's lines are what the campaign knows" '^new in run 0: assertion held: one thread at a time in the section$'
    check "the same campaign on one CPU" 0 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=200" \
        --most-runs 9 --generation 4 --out "$work/unswitched-one" $clock --cpu "$first_cpu"
    same  "one seed is one campaign, on one CPU and on all of them" \
        "$work/unswitched/campaign.report" "$work/unswitched-one/campaign.report"
fi

if [ -n "$guest" ] && [ -f "$nodes" ] && [ "$virtual" -eq 1 ] && [ "$exact" -eq 1 ]; then
    check "seeds from one snapshot find the race when its first clash is the failure" 4 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000 detvm.stages=1" \
        --preempt 10000000 --search seeds --most-runs 2000 --out "$work/race" $cpus
    said  "the campaign ended with the generation in which a run failed" '^[0-9]+ runs in [0-9]+ generations\. .* [1-9][0-9]* runs failed\.$'
    said  "the report names the assertion" '^run [0-9]+ FAILED: an assertion did not hold: one thread at a time in the section$'
    said  "the failing run has a recipe" '^the recipe of run [0-9]+ is '
    recipe="$(ls "$work/race"/run-*.recipe 2>/dev/null | head -n 1)"
    check "the recipe replays from the boot" 0 "$detvm" replay "${recipe:-no-recipe}" --cpu "$first_cpu"
    said  "the replay is the run" "^identical: the replay on CPU [0-9]+ is the campaign's run [0-9]+: FAILED: an assertion did not hold"
    # The planted fault of the replay: the last of a run's three seeds decides where its
    # threads are switched, and with another one there it is another run.
    sed 's/^\(last seeds: [0-9]* [0-9]* \)[0-9]*$/\11/' "${recipe:-/dev/null}" > "$work/wrong.recipe"
    check "planted fault: a recipe with another seed for its last stretch is another run" 1 \
        "$detvm" replay "$work/wrong.recipe" --cpu "$first_cpu"
    said  "the replay says so" '^DIFFERENT: '

    # The tree, on the race in two stages: the first clash is a line of the log, and only a
    # second one, later in the same run, is the failure. A run that shows the first leaves
    # a snapshot there, and the runs that begin at it are halfway. Preempted four times as
    # often as above, so that a few generations are enough.
    check "a campaign with a tree finds the race in two stages" 4 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000" --preempt 2500000 \
        --campaign-seed 7 --most-runs 3000 --out "$work/tree" $cpus
    said  "a run that showed the first clash left a node" '^[0-9]+ runs in [0-9]+ generations\. ([2-9]|[1-9][0-9]+) nodes in the tree'
    said  "the first clash is something new" '^new in run [0-9]+: log two threads were in the first section at once'
    said  "the second clash is the failure" '^run [0-9]+ FAILED: an assertion did not hold: one thread at a time in the section$'
    check "the same campaign on one CPU" 4 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000" --preempt 2500000 \
        --campaign-seed 7 --most-runs 3000 --out "$work/tree-one" --cpu "$first_cpu"
    same  "one seed is one campaign, on one CPU and on all of them" "$work/tree/campaign.report" "$work/tree-one/campaign.report"
    # The planted leak of M8. Results taken in the order the workers finish: which run gets
    # which number then follows from which worker was fast. With one CPU there is one order.
    if [ "$("$detvm" cores | wc -w)" -gt 1 ] && [ "${DETVM_CPUS:-0,1}" != "$first_cpu" ]; then
        check "planted leak: a campaign that takes its results in the order they arrive" 4 \
            "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000" --preempt 2500000 \
            --campaign-seed 7 --most-runs 3000 --leak arrival-order --out "$work/tree-leak" $cpus
        if [ -f "$work/tree-leak/campaign.report" ] && ! cmp -s "$work/tree/campaign.report" "$work/tree-leak/campaign.report"; then
            echo "ok: the leaking campaign is another campaign than the one with its seed"
        else
            echo "FAILED: the leaking campaign wrote the report of the campaign with its seed"
            failed=1
        fi
    fi
    # A guest that does not get to the end of its test is a finding, not an error. Five
    # milliseconds are not enough for this test, so every run counts as failed.
    check "a run that does not end within its budget of the guest's time has failed" 4 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000" --preempt 10000000 \
        --most-runs 5 --generation 4 --keep-going --budget-ms 5 $cpus
    said  "the verdict says so" '^run 4 FAILED: the test did not end within its budget of time$'
    check "the guarded program: a campaign finds nothing where nothing is" 0 \
        "$detvm" explore $race --append "detvm.plan=planted detvm.rounds=5000 detvm.guard=1" --preempt 2500000 \
        --campaign-seed 7 --most-runs 200 --out "$work/guarded" $cpus
    said  "no run failed" '^200 runs in [0-9]+ generations\. .* 0 runs failed\.$'
    unsaid "no two threads were in a section at once" 'two threads were in the first section'
fi

# ---- Milestone M9: faults -------------------------------------------------------------------
#
# What the monitor breaks on purpose: the power, the network, a disk, the clock, and
# through the guest's agent a node of the plan. The guest is the pair of guest/faulty: a
# server that writes what it is sent to a file and acknowledges, and a client that checks
# after everything that each acknowledged write is in the file. In short here.
# scripts/faults.sh does the milestone's checks, every kind of fault among them.

# What cannot happen is refused before anything runs.
check "a line that is no fault is refused" 2 \
    "$detvm" boot --kernel "${kernel:-none}" --fault "at noon power cut" $tsc $clock $cpus
said  "the refusal says what a fault is" 'is no fault: .noon. is no length of time'
check "a flat guest has nothing to break" 2 "$detvm" run hello --fault "at 1ms power cut" $tsc $clock $cpus
said  "the refusal says why" 'a flat guest has no disk, no network and no agent'
check "a fault of the network needs a network" 2 \
    "$detvm" boot --kernel "${kernel:-none}" --fault "at 1ms net drop 10% for 1ms" $tsc $clock $cpus
said  "the refusal says why" 'is a fault of the network, and no --net was given'
check "a fault of a disk needs that disk" 2 \
    "$detvm" boot --kernel "${kernel:-none}" --disk blank:1 --fault "at 1ms disk 1 full for 1ms" $tsc $clock $cpus
said  "the refusal says why" 'is a fault of disk 1, and the machine has 1 disk'
check "a fault that lasts needs to be told for how long" 2 \
    "$detvm" boot --kernel "${kernel:-none}" --net 1 --fault "at 1ms net drop 10%" $tsc $clock $cpus
said  "the refusal says why" 'lasts for a time: add .for TIME.'
check "kinds of fault to draw from need their devices too" 2 \
    "$detvm" explore --kernel "${kernel:-none}" --net 1 --fault-kinds all $tsc $clock $cpus
said  "the refusal says why" 'a fault of a disk, and no --disk was given'
check "the leak of the faults needs a fault" 2 \
    "$detvm" twin --kernel "${kernel:-none}" --net 1 --leak fault-host-time $tsc $clock $cpus
said  "the refusal says why" 'and none was given'

if [ -n "$guest" ] && [ -f "$nodes" ] && [ -f "$disk" ]; then
    # Left unquoted where it is used: the words every run of this guest is given.
    toy="--kernel $kernel --initrd $nodes --disk $disk --net 2"

    # On every host: the power goes while the kernel boots, long before the test. The
    # guest boots a second time, and the test runs in that boot.
    check "a guest that loses its power while it boots, boots again and runs its test" 0 \
        "$detvm" boot $toy --append "detvm.plan=toy" --fault "at 5ms power cut" \
        --out "$work/cut" $tsc $clock $cpus
    boots="$(grep -a -c 'Linux version' "$output")"
    if [ "$boots" -eq 2 ]; then
        echo "ok: the kernel started twice"
    else
        echo "FAILED: the kernel started $boots times, not twice"
        failed=1
    fi
    said  "the test ran in the second boot, and every acknowledged write is in the file" \
        "^FAULTY: client: the file holds 200 of 200 writes, 200 were acknowledged, over 1 connection\\(s\\), in boot 1\\."
    said  "the monitor says what it broke" '^detvm: 1 faults were planted, and the machine lost its power 1 time\(s\)'
    said  "and when" '^detvm:   t=50[0-9]+ power cut for 10ms$'
    said  "the trace has the cut" '^detvm: exits and injected interrupts by kind: .* power-cut 1,'
    if grep -q '^faults: at 5ms power cut for 10ms$' "$work/cut/run-1.record" 2>/dev/null; then
        echo "ok: the record has the fault"
    else
        echo "FAILED: the record of the run does not have its fault"
        failed=1
    fi
    if [ "$virtual" -eq 1 ]; then
        check "a run with a power cut replays from its record" 0 "$detvm" replay "$work/cut" $cpus
        said  "the replay is the run" '^identical: the replay is the recorded run'
    fi
fi

if [ -n "$guest" ] && [ -f "$nodes" ] && [ -f "$disk" ] && [ "$virtual" -eq 1 ] && [ "$counted" -eq 1 ]; then
    # From here on the faults fall inside the test, at times of a clock that the guest's
    # work moves: the test takes about 0.4 s of it.
    cat > "$work/some.faults" <<'FAULTS'
# The network, the disk, the clock, a node and the power, in one test.
at 80ms net drop 20% for 40ms
at 100ms disk 0 slow 10 for 40ms
at 120ms pause 0 for 20ms    # node 0 is the server
at 150ms clock jump 1s
at 1200ms kill 0
at 1400ms power cut
FAULTS
    check "one run with six faults in it" 0 \
        "$detvm" boot $toy --append "detvm.plan=toy" --faults "$work/some.faults" $clock $cpus
    said  "the monitor says what it broke, and when" '^detvm:   t=[0-9]+ net drop 20% for 40ms$'
    said  "the switch counts what it did to frames" '^detvm: the switch, because of faults: [0-9]+ copies lost, '
    said  "each fault that lasts has its end" '^detvm:   t=[0-9]+ over: disk 0 slow 10 for 40ms$'
    said  "the agent stopped a node and let it go on" '^DETVM-AGENT: node server goes on, on the monitor.s order'
    said  "the agent got its orders" '^DETVM-AGENT: node server was killed on the monitor.s order, and started again'
    said  "the machine lost its power" 'the machine lost its power 1 time\(s\)'
    said  "every acknowledged write is in the file all the same" '^FAULTY: client: the file holds 200 of 200 writes'
    check "the same run twice, on two cores" 0 \
        "$detvm" twin $toy --append "detvm.plan=toy" --faults "$work/some.faults" $clock $cpus
    said  "the two runs are one run" '^identical: '
    check "planted leak: every fault begins late, by the host's clock" 1 \
        "$detvm" twin $toy --append "detvm.plan=toy" --faults "$work/some.faults" \
        --leak fault-host-time $clock $cpus
    said  "the check says where the runs part" '^DIFFERENT: run 2 is not run 1\. First difference: '

    # The bug the power cut is for. A server that acknowledges a write before it has
    # synced it loses that write when the power goes in between. A campaign draws a
    # moment for the cut in each run, and a run in which the client finds an
    # acknowledged write missing has failed.
    check "a campaign with power cuts finds the server that acknowledges before it syncs" 4 \
        "$detvm" explore $toy --append "detvm.plan=toy detvm.sync=after" --budget-ms 3000 \
        --fault-kinds power-cut --faults-most 1 --fault-window-ms 400 \
        --most-runs 400 --out "$work/unsynced" $clock $cpus
    said  "the report names the assertion" \
        '^run [0-9]+ FAILED: an assertion did not hold: every write the server acknowledged is in its file$'
    said  "the campaign's runs have a fourth seed" 'fourth seed'
    recipe="$(ls "$work/unsynced"/run-*.recipe 2>/dev/null | head -n 1)"
    check "its recipe replays from the boot, power cut and all" 0 \
        "$detvm" replay "${recipe:-no-recipe}" --cpu "$first_cpu"
    said  "the replay is the run" "^identical: the replay on CPU [0-9]+ is the campaign's run [0-9]+: FAILED: an assertion did not hold"
    said  "the replay says when the power went" '^detvm:   t=[0-9]+ power cut for 10ms$'
    # The write that is gone was in the disk's cache or still in the kernel's memory, so
    # the disk may have lost none of its own.
    said  "and what became of the writes the disk had not made durable" \
        '^detvm:   t=[0-9]+ disk 0: [0-9]+ writes were not durable: [0-9]+ kept, [0-9]+ lost'
    # The planted fault of the replay: the fourth of a run's seeds draws its faults, and
    # with another one there the power goes at another moment.
    sed 's/^\(last seeds: [0-9]* [0-9]* [0-9]* \)[0-9]*$/\11/' "${recipe:-/dev/null}" > "$work/wrong.recipe"
    check "planted fault: a recipe with another fourth seed is another run" 1 \
        "$detvm" replay "$work/wrong.recipe" --cpu "$first_cpu"
    said  "the replay says so" '^DIFFERENT: '
    check "the server that syncs first: the same campaign finds nothing" 0 \
        "$detvm" explore $toy --append "detvm.plan=toy" --budget-ms 3000 \
        --fault-kinds power-cut --faults-most 1 --fault-window-ms 400 \
        --most-runs 100 --keep-going $clock $cpus
    said  "no run failed" '^100 runs in [0-9]+ generations\. .* 0 runs failed\.$'
fi

exit "$failed"
