#!/bin/sh
# Runs recorded runs of the Redis workload again and compares each with its record: the
# part of done-when 3 of milestone M6 that has something in between, such as a reboot of
# the host.
#
#   KEEP=records scripts/redis-seeds.sh target/release/detvm guest/out     (before)
#   scripts/redis-replay.sh target/release/detvm records                   (after)
#
# A record holds what was run and how, every exit and every stop of the run, its state
# hashes, its console, what the guest told the monitor and every packet through the switch,
# and the run's fingerprint, which also covers the disk's content and all of memory. The
# replay runs the same guest the same way and must come out the same in all of it.
#
# A record names the guest's files by the path they had when it was made, and redis-seeds.sh
# keeps those files beside the records, in <directory of records>/guest. So run this from
# the directory the records were made from. A record is refused on another CPU model,
# another microcode or another kind of core, and when a file of the guest is no longer the
# same bytes.
#
#   RUN=1        which run of each seed's twin to replay (default 1)
#
# Exit status 0 when every replay is its record.
set -u

detvm="${1:?usage: redis-replay.sh path/to/detvm <directory of records>}"
records="${2:?usage: redis-replay.sh path/to/detvm <directory of records>}"
run="${RUN:-1}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-redis-replay.XXXXXX")"
trap 'rm -rf "$work"' EXIT INT TERM

echo "redis-replay: host kernel $(uname -r), up since $(uptime -s 2>/dev/null || echo unknown)"
failed=0
count=0
passed=0
for dir in "$records"/seed-*; do
    [ -f "$dir/run-$run.record" ] || continue
    count=$((count + 1))
    name="$(basename "$dir")"
    made_on="$(sed -n 's/^host kernel: //p' "$dir/run-$run.record")"
    "$detvm" replay "$dir" --run "$run" > "$work/output" 2>&1
    status=$?
    if [ "$status" -eq 0 ] && grep -q '^identical: the replay is the recorded run' "$work/output"; then
        echo "$name: the replay is the recorded run ($(sed -n 's/^fingerprint: \(.\{16\}\).*/\1/p' "$dir/run-$run.record"), recorded on kernel $made_on)"
        passed=$((passed + 1))
    else
        echo "$name: FAILED (exit status $status)"
        tail -n 14 "$work/output"
        failed=1
    fi
done

echo "redis-replay: $passed of $count recorded runs came out the same again"
if [ "$count" -gt 0 ] && [ "$failed" -eq 0 ]; then
    echo "=== redis-replay: every replay is its record"
    exit 0
fi
[ "$count" -eq 0 ] && echo "redis-replay: no records in $records (KEEP=$records scripts/redis-seeds.sh makes them)"
echo "=== redis-replay: FAILED"
exit 1
