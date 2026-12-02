#!/bin/sh
# Checks the detvm command against real KVM. Plain sh, so it also runs under busybox.
#
#   scripts/cli-checks.sh path/to/detvm [directory with vmlinux and initramfs.cpio]
#
# With a guest directory, it also boots Linux. Exit status 0 when every check passes.
set -u

detvm="${1:?usage: cli-checks.sh path/to/detvm [guest directory]}"
guest="${2:-}"
failed=0
output="${TMPDIR:-/tmp}/detvm-cli-checks.$$"
trap 'rm -f "$output"' EXIT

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

check "hello runs, with its trace" 0 "$detvm" run hello --trace
check "hello is identical over 10 runs" 0 "$detvm" twin hello --runs 10
# The planted leak: the time-stamp counter must make the runs differ (status 1).
check "tsc differs between runs" 1 "$detvm" twin tsc --runs 10
check "a write above memory ends the run" 0 "$detvm" run mmio --trace
check "the mmio guest is identical over 10 runs" 0 "$detvm" twin mmio --runs 10
check "hello64 runs in long mode" 0 "$detvm" run hello64 --trace
said  "hello64 printed its line" '^hello from long mode$'
check "hello64 is identical over 10 runs" 0 "$detvm" twin hello64 --runs 10

if [ -n "$guest" ]; then
    kernel="$guest/vmlinux"
    initrd="$guest/initramfs.cpio"

    check "Linux boots, runs a program and halts" 0 \
        "$detvm" boot --kernel "$kernel" --initrd "$initrd"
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

    # With no initramfs the kernel has nothing to run. It panics, and panic=-1 on the command
    # line turns that into a reset. Status 3: the guest ran, and did not end by halting.
    check "a kernel with no file system panics and resets" 3 "$detvm" boot --kernel "$kernel"
    said "the kernel panicked" 'Kernel panic'
    said "detvm saw the reset" '^detvm: the guest ended: reset requested by the guest'

    # Until M3 the timer ticks on the host's clock, so two boots take their interrupts at
    # different points. This check is expected to say DIFFERENT. Its second line is the
    # number this project is about: how far two boots agree before the first difference.
    check "two boots differ, as expected before M3" 1 \
        "$detvm" twin --kernel "$kernel" --initrd "$initrd"
    said "the report counts the events the boots share" '^The runs agree for their first [0-9]+ events'
fi

exit "$failed"
