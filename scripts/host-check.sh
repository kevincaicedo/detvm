#!/bin/sh
# Looks at the host and says what it found. It changes nothing: every line is read from a
# file the kernel offers, or from detvm itself.
#
#   scripts/host-check.sh [path/to/detvm]
#
# Each line starts with one of three words:
#
#   ok       as detvm needs it
#   note     not as the design asks (DESIGN section 19). Experiment E1 was exact on the
#            reference box with the setting like this, so nothing is known to go wrong.
#   PROBLEM  detvm cannot count a guest's work here, or cannot run a guest the same way twice
#
# A line about a setting that can be changed ends with the command that changes it. This
# script never runs that command: what a host is set to is its owner's decision.
#
# Exit status 0 when no line says PROBLEM, 1 otherwise.
set -u

detvm="${1:-}"
problems=0

ok() { echo "ok       $*"; }
note() { echo "note     $*"; }
problem() {
    echo "PROBLEM  $*"
    problems=$((problems + 1))
}

# first <file>: the first line of a file, or nothing when it cannot be read.
first() { [ -r "$1" ] && head -n 1 "$1" 2>/dev/null; }

if [ "$(uname -s)-$(uname -m)" != "Linux-x86_64" ]; then
    problem "this is $(uname -s) on $(uname -m). detvm runs guests on Linux on x86-64 only."
    exit 1
fi

# ---- The machine --------------------------------------------------------------------------

model="$(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -n 1)"
microcode="$(sed -n 's/^microcode[[:space:]]*: //p' /proc/cpuinfo | head -n 1)"
ok "CPU: $model, microcode ${microcode:-unknown}, Linux $(uname -r)"

if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
    ok "/dev/kvm can be opened by this user"
else
    problem "/dev/kvm is missing, or this user may not open it. Usual fix: sudo usermod -aG kvm \$USER"
fi

# ---- The two kinds of core ------------------------------------------------------------------

fast="$(first /sys/devices/cpu_core/cpus)"
small="$(first /sys/devices/cpu_atom/cpus)"
if [ -n "$fast" ] && [ -n "$small" ]; then
    ok "two kinds of core: fast $fast, small $small. detvm puts guests on the fast ones only"
elif [ -r /sys/devices/cpu/cpus ] || [ -d /sys/devices/cpu ]; then
    ok "one kind of core"
else
    problem "the kernel lists no hardware counters for the CPU (nothing under /sys/devices/cpu*). Usual inside a virtual machine"
fi
if [ "$(first /sys/devices/system/cpu/smt/active)" = "1" ]; then
    note "each core has two threads. detvm uses one thread per core for a guest, and the host may use the other"
fi

# ---- What detvm itself finds ----------------------------------------------------------------

if [ -n "$detvm" ]; then
    if host="$("$detvm" host 2>&1)"; then
        case "$host" in
            *"counter: virtual"*) ok "KVM has the detvm patch: a guest's time-stamp counter is the monitor's clock" ;;
            *) problem "KVM is stock, without the detvm patch. After a reboot the patched modules are gone. Load them, as root: host/modules/load.sh" ;;
        esac
        case "$host" in
            *"step: yes"*) ok "KVM has the second part of the detvm patch: a guest can be run one instruction at a time" ;;
            *) problem "KVM cannot run a guest one instruction at a time: the second part of the detvm patch is missing (modules built before milestone M5, or a reboot), or the CPU is not an Intel one. Build and load, as root: host/modules/build.sh, host/modules/load.sh" ;;
        esac
        case "$host" in
            *"work: counted"*) ok "detvm can count a guest's work here" ;;
            *) problem "detvm cannot count a guest's work here: $(echo "$host" | sed -n 's/^work: //p')" ;;
        esac
        exact="$(echo "$host" | sed -n 's/^exact: \([^.]*\)\..*/\1/p')"
        case "$exact" in
            "") ;;
            *"not exact"*) problem "experiment E1 found a counter of this CPU wrong: $exact" ;;
            *"not measured"*) note "nobody has measured whether this CPU with this microcode counts exactly ($exact). Measure it: scripts/e1.sh $detvm" ;;
            *) ok "experiment E1 was run on this CPU with this microcode: $exact" ;;
        esac
        case "$host" in
            *"stops: exact"*) ok "detvm can stop a guest at an exact count of its work here. Experiment E2 measures the margin: scripts/e2.sh $detvm" ;;
            *) problem "detvm cannot stop a guest at an exact count of its work here. Guests run with --events exits only, and one that computes without an exit gets no interrupt" ;;
        esac
        ok "guests go to CPUs $("$detvm" cores 2>/dev/null)"
    else
        problem "\`$detvm host\` failed: $host"
    fi
else
    note "no detvm was named, so the KVM patch and the counters themselves were not tried. Run: scripts/host-check.sh target/release/detvm"
fi

# ---- Who may count --------------------------------------------------------------------------

paranoid="$(first /proc/sys/kernel/perf_event_paranoid)"
if [ -z "$paranoid" ]; then
    problem "the kernel has no perf_event_paranoid setting: it was built without hardware counters"
elif [ "$(id -u)" -eq 0 ]; then
    ok "perf_event_paranoid is $paranoid, and this is root, who may count anything"
elif [ "$paranoid" -le 0 ]; then
    ok "perf_event_paranoid is $paranoid: this user may count a guest's work, and may disturb a whole core for experiment E1"
elif [ "$paranoid" -le 1 ]; then
    note "perf_event_paranoid is $paranoid: this user may count a guest's work, and may not open the counter on a whole core that E1's storm needs. Change: sudo sysctl kernel.perf_event_paranoid=-1"
else
    problem "perf_event_paranoid is $paranoid: this user may count its own user code only, and a guest's kernel is not that. Change: sudo sysctl kernel.perf_event_paranoid=1"
fi

rate="$(first /proc/sys/kernel/perf_event_max_sample_rate)"
[ -n "$rate" ] && ok "the kernel lets a counter interrupt $rate times a second before it holds it back (perf_event_max_sample_rate). A stop at an exact count takes one such interrupt, and detvm sets its counter again before each"

# ---- What else uses the counters, or stops the guest ---------------------------------------------

case "$(first /proc/sys/kernel/nmi_watchdog)" in
    0) ok "the NMI watchdog is off" ;;
    1) note "the NMI watchdog is on. It keeps one hardware counter busy on every CPU and interrupts every core now and then. Change: sudo sysctl kernel.nmi_watchdog=0" ;;
    *) note "the kernel does not say whether its NMI watchdog is on" ;;
esac

for unit in cpu_core cpu_atom cpu; do
    file="/sys/devices/$unit/freeze_on_smi"
    [ -e "$file" ] || continue
    if [ "$(first "$file")" = "1" ]; then
        ok "$unit: counters stand still inside a system-management interrupt (freeze_on_smi)"
    else
        problem "$unit: counters go on counting inside a system-management interrupt. One that arrives while the guest runs would be counted as the guest's work. Change: echo 1 | sudo tee $file"
    fi
done

# ---- Cores kept free for guests -------------------------------------------------------------

isolated="$(first /sys/devices/system/cpu/isolated)"
if [ -n "$isolated" ]; then
    ok "CPUs $isolated are kept free of other tasks (isolcpus)"
else
    note "no core is kept free for guests: the host runs its own tasks and interrupts on the cores guests use. Runs are slower and less even. Change: isolcpus=, nohz_full=, rcu_nocbs= and irqaffinity= on the kernel command line (DESIGN section 19)"
fi

# ---- Memory ---------------------------------------------------------------------------------

if [ "$(grep -c . /proc/swaps 2>/dev/null)" -gt 1 ]; then
    note "swap is on. A guest page the host has swapped out comes back through a fault in the host. Change: sudo swapoff -a"
else
    ok "no swap"
fi
case "$(first /sys/kernel/mm/ksm/run)" in
    1) note "the kernel merges identical pages (KSM). It only touches memory a program offers for it, and detvm offers none. Change: echo 0 | sudo tee /sys/kernel/mm/ksm/run" ;;
    *) ok "the kernel does not merge identical pages (KSM)" ;;
esac
huge="$(first /sys/kernel/mm/transparent_hugepage/enabled)"
[ -n "$huge" ] && ok "transparent huge pages: $huge. They change how often the host faults for a guest, which a guest cannot see"

# ---- KVM's own settings ---------------------------------------------------------------------

for module in kvm_intel kvm_amd kvm; do
    file="/sys/module/$module/parameters/enable_mediated_pmu"
    [ -e "$file" ] || continue
    if [ "$(first "$file")" = "Y" ]; then
        note "KVM can hand the CPU's counters to a guest whole ($module enable_mediated_pmu=Y). detvm's guests get no counters, so this is not used by them. Another VM on this host that does use it would keep detvm from opening its counter. Not tried"
    else
        ok "KVM leaves the CPU's counters with the host ($module enable_mediated_pmu=N)"
    fi
done
gap="$(first /sys/module/kvm_intel/parameters/ple_gap)"
[ -n "$gap" ] && [ "$gap" != "0" ] \
    && ok "KVM stops guests that spin on \`pause\` (ple_gap=$gap). detvm switches that off for each of its guests, because it would change an instruction count"

# ---- Speed, which no guest can see -----------------------------------------------------------

turbo="$(first /sys/devices/system/cpu/intel_pstate/no_turbo)"
governor="$(first /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor)"
[ -n "$turbo$governor" ] && ok "speed: turbo $([ "$turbo" = "1" ] && echo off || echo on), governor ${governor:-unknown}. This decides how long a run takes and nothing a guest reads"

if [ "$problems" -eq 0 ]; then
    echo "host-check: no problem found"
    exit 0
fi
echo "host-check: $problems problem(s) found"
exit 1
