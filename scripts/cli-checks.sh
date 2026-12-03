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

exit "$failed"
