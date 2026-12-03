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

check "hello runs, with its trace" 0 "$detvm" run hello --trace $tsc $cpus
check "hello is identical over 10 runs" 0 "$detvm" twin hello --runs 10 $tsc $cpus
# Whether the twin runs really were on different cores decides what one later check can show.
one_core=0
grep -q 'the only one on offer' "$output" && one_core=1

# ---- Milestone M3: the time-stamp counter is the monitor's clock ----------------------------

if [ "$virtual" -eq 1 ]; then
    # Milestone M0's planted leak, closed: the guest reads the counter and prints it. The
    # read is the guest's first exit, so the clock stands at one step of 1000.
    check "the tsc guest reads the monitor's clock" 0 "$detvm" run tsc --trace $cpus
    said  "the read came to the monitor, and got the clock" 'rip=0x1000 rdtsc value=1000$'
    said  "the run says what its clock read at the end" "^detvm: the guest's clock reads 0\.000006000 s"
    check "tsc is identical over 10 runs" 0 "$detvm" twin tsc --runs 10 $cpus
    # Two planted leaks. Each must turn the twin check red (status 1).
    check "planted leak: with the host's counter, runs differ" 1 \
        "$detvm" twin tsc --runs 10 --leak host-tsc $cpus
    check "planted leak: with host time in the clock, runs differ" 1 \
        "$detvm" twin tsc --runs 10 --leak host-time $cpus
    # One more exit before the read, and the guest reads another time: the clock is a count
    # of the guest's own exits.
    check "another step makes another clock" 0 "$detvm" run tsc --trace --ns-per-exit 250 $cpus
    said  "the read got the other clock" 'rip=0x1000 rdtsc value=250$'
else
    # The same guest shows that the leak is real where nothing closes it.
    check "with the host's counter, tsc differs between runs" 1 "$detvm" twin tsc --runs 10 $tsc $cpus
    # And detvm does not pretend: asked for a run it cannot repeat, it refuses (status 2).
    check "without the patch detvm refuses a run" 2 "$detvm" run tsc $cpus
    said  "the refusal names the patch" 'the patch is missing'
    check "without the patch detvm refuses a twin run" 2 "$detvm" twin hello $cpus
fi
check "a write above memory ends the run" 0 "$detvm" run mmio --trace $tsc $cpus
check "the mmio guest is identical over 10 runs" 0 "$detvm" twin mmio --runs 10 $tsc $cpus
check "hello64 runs in long mode" 0 "$detvm" run hello64 --trace $tsc $cpus
said  "hello64 printed its line" '^hello from long mode$'
check "hello64 is identical over 10 runs" 0 "$detvm" twin hello64 --runs 10 $tsc $cpus

# A guest that never exits cannot be given an interrupt, and until milestone M5 it cannot be
# stopped at a chosen instruction either. detvm gives up on it after a while of real time
# and says why (status 2). The guest here is two bytes: a jump to itself.
printf '\353\376' > "$work/spin"
check "a guest that spins without an exit is given up on" 2 \
    "$detvm" run "$work/spin" --stall-seconds 2 $tsc $cpus
said  "detvm says where the guest was spinning" 'without one exit, and was stopped at rip=0x1000'

# ---- Milestone M2: the fixed CPU, seen by flat guests ---------------------------------------

check "detvm describes the fixed CPU" 0 "$detvm" cpu
said  "the description names the microcode register" 'IA32_BIOS_SIGN_ID'

check "the cpuid guest prints what the CPU says about itself" 0 "$detvm" run cpuid $tsc $cpus
said  "the guest reads the fixed CPU's name" '^80000002 0: 68743331 6e654720 746e4920 52286c65$'
said  "the clock leaf says 1 GHz" '^00000015 0: 00000001 00000001 3b9aca00 00000000$'
# An Intel CPU answers a leaf it does not have as its last basic leaf. The fixed CPU's last
# leaf is zeroes, so a guest that asks for a hypervisor's leaf reads zeroes.
said  "the guest finds no hypervisor" '^40000000 0: 00000000 00000000 00000000 00000000$'
said  "the leaf for two kinds of core reads zero" '^0000001a 0: 00000000 00000000 00000000 00000000$'
said  "the last basic leaf is 0x20, as on the real CPU" '^00000000 0: 00000020 756e6547 6c65746e 49656e69$'
check "the CPU is the same over 4 runs on different cores" 0 "$detvm" twin cpuid --runs 4 $tsc $cpus

check "the msr guest reads the registers" 0 "$detvm" run msr $tsc $cpus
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
check "the registers answer the same over 4 runs" 0 "$detvm" twin msr --runs 4 $tsc $cpus

check "the rand guest asks for hardware randomness" 0 "$detvm" run rand $tsc $cpus
if grep -q 'not an Intel one' "$output"; then
    # AMD's virtualization cannot intercept the two instructions. detvm says so itself.
    echo "note: this host cannot make RDRAND and RDSEED fault. Three checks are left out."
else
    said  "RDRAND faults" '^rdrand: fault$'
    said  "RDSEED faults" '^rdseed: fault$'
    check "with no randomness the runs are identical" 0 "$detvm" twin rand --runs 4 $tsc $cpus
fi

# The two planted leaks of M2. Each must turn the twin check red (status 1).
check "planted leak: with RDRAND back, runs differ" 1 "$detvm" twin rand --leak rdrand $tsc $cpus
said  "the leaking guest printed a random number" 'only: rdrand: [0-9a-f]{8}$'
if [ "$one_core" -eq 0 ]; then
    check "planted leak: with the host's CPUID, runs on two cores differ" 1 \
        "$detvm" twin cpuid --leak host-cpuid $tsc $cpus
else
    echo "note: one core on offer. The host's CPUID is the same in every run, so that leak"
    echo "      cannot be shown here. One check is left out."
fi

# ---- Milestones M1 to M3: Linux -----------------------------------------------------------------

if [ -n "$guest" ]; then
    kernel="$guest/vmlinux"
    initrd="$guest/initramfs.cpio"

    check "Linux boots, runs a program and halts" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd" $tsc $cpus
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
    check "a kernel with no file system panics and resets" 3 "$detvm" boot --kernel "$kernel" $tsc $cpus
    said "the kernel panicked" 'Kernel panic'
    said "detvm saw the reset" '^detvm: the guest ended: reset requested by the guest'

    if [ "$virtual" -eq 1 ]; then
        # The seed must be what makes the kernel's generator ready at once. Without it the
        # line comes late: the kernel has to collect its own randomness first, which it does
        # by reading the counter in a loop until a few ticks have passed.
        check "a kernel given no seed still boots" 0 \
            "$detvm" boot --kernel "$kernel" --initrd "$initrd" --no-rng-seed $cpus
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
            --cmdline "console=ttyS0 noapic tsc=reliable random.trust_cpu=off panic=-1 detvm.sleep=600" $cpus
        said "the guest's clock moved ten minutes" "^detvm: the guest's clock reads 60[0-9]\\.[0-9]* s"
        grep -E '^detvm: the guest.s clock reads' "$output"

        # The goal of milestone M3. Three boots, each on another core: every exit and every
        # injected interrupt, the state hash every 100 exits, the registers, the console and
        # all of memory must be the same.
        check "three boots of Linux are identical" 0 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --runs 3 --out "$work/twin" $cpus
        said "the twin check says so" '^identical: 3 runs'
        said "the boots were compared at many points" '^identical: .* [0-9]{3,} state hashes each'

        # How often the monitor looks must not change what the guest does. Before M3 it did:
        # a look takes time, and time was the host's.
        check "two boots hashed every 7 exits are identical" 0 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --checkpoint-every 7 \
            --out "$work/often" $cpus
        if cmp -s "$work/twin/run-1.trace" "$work/often/run-1.trace" \
            && cmp -s "$work/twin/run-1.console" "$work/often/run-1.console"; then
            echo "ok: hashing 14 times as often changed no exit and no byte of the console ($(wc -l < "$work/twin/run-1.trace") events)"
        else
            echo "FAILED: the boot hashed every 7 exits is not the boot hashed every 100"
            failed=1
        fi

        # The seed decides the kernel's random numbers, and nothing else does.
        check "a boot with another seed" 0 \
            "$detvm" boot --kernel "$kernel" --initrd "$initrd" --seed 1 --out "$work/seed1" $cpus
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
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --leak host-time $cpus
        said "the report says where the boots part" '^The runs agree for their first [0-9]+ events'
        check "planted leak: with the host's counter, two boots differ" 1 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --leak host-tsc $cpus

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
    else
        # On the host's counter two boots differ, as they did before M3.
        check "with the host's counter, two boots differ" 1 \
            "$detvm" twin --kernel "$kernel" --initrd "$initrd" --out "$work/twin" $tsc $cpus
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
