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

check "hello runs, with its trace" 0 "$detvm" run hello --trace $cpus
check "hello is identical over 10 runs" 0 "$detvm" twin hello --runs 10 $cpus
# Whether the twin runs really were on different cores decides what one later check can show.
one_core=0
grep -q 'the only one on offer' "$output" && one_core=1
# The planted leak: the time-stamp counter must make the runs differ (status 1).
check "tsc differs between runs" 1 "$detvm" twin tsc --runs 10 $cpus
check "a write above memory ends the run" 0 "$detvm" run mmio --trace $cpus
check "the mmio guest is identical over 10 runs" 0 "$detvm" twin mmio --runs 10 $cpus
check "hello64 runs in long mode" 0 "$detvm" run hello64 --trace $cpus
said  "hello64 printed its line" '^hello from long mode$'
check "hello64 is identical over 10 runs" 0 "$detvm" twin hello64 --runs 10 $cpus

# ---- Milestone M2: the fixed CPU, seen by flat guests ---------------------------------------

check "detvm describes the fixed CPU" 0 "$detvm" cpu
said  "the description names the microcode register" 'IA32_BIOS_SIGN_ID'

check "the cpuid guest prints what the CPU says about itself" 0 "$detvm" run cpuid $cpus
said  "the guest reads the fixed CPU's name" '^80000002 0: 68743331 6e654720 746e4920 52286c65$'
said  "the clock leaf says 1 GHz" '^00000015 0: 00000001 00000001 3b9aca00 00000000$'
# An Intel CPU answers a leaf it does not have as its last basic leaf. The fixed CPU's last
# leaf is zeroes, so a guest that asks for a hypervisor's leaf reads zeroes.
said  "the guest finds no hypervisor" '^40000000 0: 00000000 00000000 00000000 00000000$'
said  "the leaf for two kinds of core reads zero" '^0000001a 0: 00000000 00000000 00000000 00000000$'
said  "the last basic leaf is 0x20, as on the real CPU" '^00000000 0: 00000020 756e6547 6c65746e 49656e69$'
check "the CPU is the same over 4 runs on different cores" 0 "$detvm" twin cpuid --runs 4 $cpus

check "the msr guest reads the registers" 0 "$detvm" run msr $cpus
said  "the microcode version is the fixed one" '^msr 0000008b = 0000013300000000$'
said  "the time-stamp counter cannot be read as a register" '^msr 00000010 fault$'
said  "the temperature cannot be read" '^msr 0000019c fault$'
said  "the clock KVM offers its guests cannot be read" '^msr 4b564d01 fault$'
said  "a register the guest owns reads without the monitor" '^msr c0000080 = 0000000000000000$'
said  "the time-stamp counter cannot be written as a register" '^wrmsr 00000010 fault$'
said  "there is no performance counter" '^rdpmc fault$'
check "the registers answer the same over 4 runs" 0 "$detvm" twin msr --runs 4 $cpus

check "the rand guest asks for hardware randomness" 0 "$detvm" run rand $cpus
if grep -q 'not an Intel one' "$output"; then
    # AMD's virtualization cannot intercept the two instructions. detvm says so itself.
    echo "note: this host cannot make RDRAND and RDSEED fault. Three checks are left out."
else
    said  "RDRAND faults" '^rdrand: fault$'
    said  "RDSEED faults" '^rdseed: fault$'
    check "with no randomness the runs are identical" 0 "$detvm" twin rand --runs 4 $cpus
fi

# The two planted leaks of M2. Each must turn the twin check red (status 1).
check "planted leak: with RDRAND back, runs differ" 1 "$detvm" twin rand --leak rdrand $cpus
said  "the leaking guest printed a random number" 'only: rdrand: [0-9a-f]{8}$'
if [ "$one_core" -eq 0 ]; then
    check "planted leak: with the host's CPUID, runs on two cores differ" 1 \
        "$detvm" twin cpuid --leak host-cpuid $cpus
else
    echo "note: one core on offer. The host's CPUID is the same in every run, so that leak"
    echo "      cannot be shown here. One check is left out."
fi

# ---- Milestones M1 and M2: Linux ---------------------------------------------------------------

if [ -n "$guest" ]; then
    kernel="$guest/vmlinux"
    initrd="$guest/initramfs.cpio"

    check "Linux boots, runs a program and halts" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd" $cpus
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

    # With no initramfs the kernel has nothing to run. It panics, and panic=-1 on the command
    # line turns that into a reset. Status 3: the guest ran, and did not end by halting.
    check "a kernel with no file system panics and resets" 3 "$detvm" boot --kernel "$kernel" $cpus
    said "the kernel panicked" 'Kernel panic'
    said "detvm saw the reset" '^detvm: the guest ended: reset requested by the guest'

    # The seed must be what makes the kernel's generator ready: without it, the line is gone.
    check "a kernel given no seed still boots" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd" --no-rng-seed $cpus
    unsaid "without the seed the kernel's random numbers are not ready" 'random: crng init done'

    # Until M3 the clocks are the host's, so two boots differ. This check is expected to say
    # DIFFERENT. What M2 adds is that time is all they differ by, and the rest of this
    # section holds the report to that.
    check "two boots on two cores differ, as expected before M3" 1 \
        "$detvm" twin --kernel "$kernel" --initrd "$initrd" --out "$work/twin" $cpus
    said "the report counts the events the boots share" '^The runs agree for their first [0-9]+ events'
    # While the traces agree, the two machines must be in the same state, except for what
    # the host's clock drives: the board's clock, the timer chip, and the interrupt
    # controller the timer raises its line on. A CPU register in this list is a leak.
    time_driven='(board clock|timer chip|interrupt controller)'
    said "before the boots part, only time-driven state differs" \
        "^  Pieces that differ at one or more of them: $time_driven(, $time_driven)*\.\$"
    # The consoles may differ in the order of lines, and in how many interrupts were counted.
    # Any other line that only one boot printed is something new.
    if grep -E '^    run [0-9]+ only: ' "$output" | grep -v -E 'only: +[0-9]+: +[0-9]+ +XT-PIC' ; then
        echo "FAILED: a console line is in one boot only, and it is not an interrupt count"
        failed=1
    else
        echo "ok: no console line is in one boot only, apart from interrupt counts"
    fi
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
fi

exit "$failed"
