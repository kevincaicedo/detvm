#!/bin/sh
# The hostile twin: every check of cli-checks.sh again, on other cores, with the host under
# load. A deterministic guest must not care where it runs or what else the machine is doing.
#
#   scripts/hostile-twin.sh path/to/detvm [directory with vmlinux and initramfs.cpio]
#
# The load is one busy loop per CPU, which fights the guest for its core, and two loops that
# keep copying memory, which fight it for the caches.
set -u

detvm="${1:?usage: hostile-twin.sh path/to/detvm [guest directory]}"
guest="${2:-}"
here="$(cd "$(dirname "$0")" && pwd)"

# The cores detvm would pick, in reverse: the first run of every check lands on the last
# core, the second on the one before it.
cores="$("$detvm" cores)" || exit 2
reversed=""
for core in $cores; do reversed="$core${reversed:+,$reversed}"; done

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

echo "hostile twin: $count busy loops and 2 memory loops are running, guests go to CPUs $reversed"
DETVM_CPUS="$reversed" sh "$here/cli-checks.sh" "$detvm" $guest
status=$?
# The fourth field of this file is "tasks that want a CPU right now / all tasks".
echo "hostile twin: tasks wanting a CPU at the end, of all tasks: $(cut -d' ' -f4 /proc/loadavg)"
exit "$status"
