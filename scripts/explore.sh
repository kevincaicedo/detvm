#!/bin/sh
# The orchestrator on real machines: the "done when" lines of milestone M8.
#
#   scripts/explore.sh path/to/detvm <directory with vmlinux and redis.cpio>
#
# The guest is the one of guest/redis/initramfs.sh with the plan `planted`: a program of
# two threads that pass through a section with nothing to guard it (guest/planted). On
# one CPU the two are in the section at once only when the kernel switches threads inside
# a window of a few instructions. The first time that happens the program writes a line
# and goes on with a second section. The second time, in that one, its assertion does not
# hold. Seeded preemption (--preempt) decides where threads are switched, so a run's
# third seed decides whether it happens.
#
# Seven parts. The first four run on a quiet host, because they measure. For parts 5 and 6
# the host is kept busy: one busy loop per CPU and two loops that copy memory.
#
# 1. How rare the race is. RUNS runs from one snapshot, each with seeds of its own and no
#    search: with one stage, where the first clash is the failure, and with the two
#    stages. This is what the search has to beat, and where the budget of part 4 comes
#    from. Prints runs a minute and the guest's time for one second of ours. (Step 2 of
#    the milestone, and line 5.)
#
# 2. A boot for every run. BOOT_RUNS runs that each begin at the first instruction, to
#    say what a search without snapshots pays for a run. (Line 5.)
#
# 3. One seed is one campaign. For each of CAMPAIGNS campaign seeds: a campaign of
#    SAME_RUNS runs on every core, and the same campaign on one core. The two reports
#    must be the same file. Later, with the host busy, the campaign on every core again:
#    the same file once more. (Line 2.) Then the planted leaks: the campaign that takes
#    its results in the order they arrive must write another report. (Line 6.) And the
#    campaign whose machines keep their timer chip from the run before, when they are
#    used for another run, must be another campaign on every core than on one. (A worker
#    uses one machine for run after run since milestone M9.)
#    These campaigns preempt the guest four times as often as the others (SAME_PREEMPT)
#    and go on after a failing run, so that their trees have a few nodes and several
#    runs of one generation come to the same thing: that is where the order of the
#    results decides something. At least one of the trees must have grown past its root.
#    For that the first machine's seed is chosen: see first_seed below.
#
# 4. The search finds the race. CAMPAIGNS campaigns with different seeds, each of at most
#    BUDGET runs: every one must end with a run whose assertion did not hold. Then the
#    same program with a lock around its sections, the same number of campaigns, of
#    GUARDED_RUNS runs each: none may report anything. (Line 3.)
#
# 5. With the host busy: part 3's campaigns on every core again.
#
# 6. With the host busy: the recipe of each failing run of part 4, replayed from the
#    boot on another core. Every replay must be the run. (Line 4.) Then the planted
#    fault: one recipe with another seed in its last line of seeds is another run, and
#    its replay must say so.
#
# 7. A guest whose kernel gives up. The plan `panic` tells the kernel to panic when it
#    is out of memory and then holds more memory than the machine has. The campaign must
#    call the run failed, because the guest stopped before its test ended, and the
#    recipe must replay as that run, with the kernel's panic on its console. (Since
#    milestone M9: M8 had the verdict and no guest that showed it.)
#
#   CAMPAIGNS=20       how many campaign seeds for parts 3 to 6 (default 20, the milestone's)
#   RUNS=10000         runs for each half of part 1 (default 10000)
#   BOOT_RUNS=1000     runs for part 2 (default 1000)
#   SAME_RUNS=200      runs of each campaign of parts 3 and 5 (default 200)
#   BUDGET=5000        the most runs of a campaign of part 4 (default 5000: half the runs
#                      that seeds alone need on average, by part 1 on the reference box)
#   GUARDED_RUNS=5000  runs of each campaign on the guarded program (default: BUDGET, so
#                      that the search that finds the race is the one that finds nothing)
#   ROUNDS=5000        rounds for each of the program's two threads (default 5000)
#   PREEMPT=10000000   the mean gap between two points of seeded preemption, in units of
#                      the guest's work (default 10000000)
#   SAME_PREEMPT=2500000   the same for the campaigns of parts 3 and 5 (default 2500000)
#   LOAD=0             leave the host quiet in parts 5 and 6 (default 1: the host is loaded)
#
# Exit status 0 when every part passed.
set -u

detvm="${1:?usage: explore.sh path/to/detvm <guest directory>}"
guest="${2:?usage: explore.sh path/to/detvm <guest directory>}"
campaigns="${CAMPAIGNS:-20}"
runs="${RUNS:-10000}"
boot_runs="${BOOT_RUNS:-1000}"
same_runs="${SAME_RUNS:-200}"
budget="${BUDGET:-5000}"
guarded_runs="${GUARDED_RUNS:-$budget}"
rounds="${ROUNDS:-5000}"
preempt="${PREEMPT:-10000000}"
same_preempt="${SAME_PREEMPT:-2500000}"
loaded="${LOAD:-1}"
work="$(mktemp -d "${TMPDIR:-/tmp}/detvm-explore.XXXXXX")"
load=""
trap 'kill $load 2>/dev/null; wait 2>/dev/null; rm -rf "$work"' EXIT INT TERM

for needed in vmlinux redis.cpio; do
    [ -f "$guest/$needed" ] || {
        echo "explore: $guest/$needed is missing. guest/kernel/build.sh and guest/redis/initramfs.sh make the two."
        exit 2
    }
done
"$detvm" host | grep -q '^stops: exact' || {
    echo "explore: this host cannot stop a guest at an exact count of its work, so a seed cannot decide where the guest's threads are switched. Nothing was run."
    exit 2
}
cores="$("$detvm" cores)" || exit 2
offered="$(echo "$cores" | wc -w | tr -d ' ')"
first_core="${cores%% *}"
failed=0

# explore <name> <words for the guest's program> <options of the campaign>...: runs one
# campaign, with its report in $work/<name>, what it printed in $work/<name>.out and what
# it said for people in $work/<name>.err. Returns detvm's exit status. The guest is
# preempted every $gap units of work on average, and its first machine has the seed $first.
explore() {
    name="$1"
    words="$2"
    shift 2
    rm -rf "${work:?}/$name"
    "$detvm" explore --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" --net 1 \
        --preempt "$gap" --seed "$first" --append "detvm.plan=planted detvm.rounds=$rounds $words" \
        --budget-ms 2000 --out "$work/$name" "$@" > "$work/$name.out" 2> "$work/$name.err"
}

# first_seed <gap>: the seed for the first machine of the campaigns that are preempted every
# <gap> units of work.
#
# What a campaign takes for news is what its first run did not say, the plain run with the
# first machine's seeds. With some seeds that run itself has two threads in the first
# section at once. No later run's first clash is news then, the tree stays at its root, and
# the campaign is a search by seeds alone: nothing in it leaves a node, and the order in
# which results are taken decides nothing. So the first machine gets the first seed whose
# plain run does not say that line. (2026-12-09: with the guest of milestone M9, seed 0 and
# a gap of 2,500,000 the plain run says it, and the twenty campaigns of part 3 had trees of
# one node. They were the same campaign on eight cores and on one, and compared little.)
first_seed() {
    try=0
    while [ "$try" -lt 16 ]; do
        "$detvm" explore --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" --net 1 \
            --preempt "$1" --seed "$try" --append "detvm.plan=planted detvm.rounds=$rounds detvm.stages=2" \
            --budget-ms 2000 --most-runs 1 --cpu "$first_core" > "$work/first.out" 2> "$work/first.err"
        status=$?
        if [ "$status" -eq 0 ] && ! grep -q '^new in run 0: log two threads were in the first section' "$work/first.out"; then
            echo "$try"
            return 0
        fi
        # 4: the plain run of this seed has both clashes, and has failed. Anything else:
        # the campaign could not run at all.
        [ "$status" -eq 0 ] || [ "$status" -eq 4 ] || return 1
        try=$((try + 1))
    done
    return 1
}
first_plain="$(first_seed "$preempt")" && first_same="$(first_seed "$same_preempt")" || {
    echo "FAILED: no seed from 0 to 15 gives a plain run without two threads in the first section, or a campaign could not run:"
    tail -n 3 "$work/first.err"
    exit 1
}
echo "explore: the first machine's seed: $first_plain for the campaigns preempted every $preempt units of work, $first_same for those preempted every $same_preempt. They are the first seeds whose plain run does not have two threads in the first section."
gap="$preempt"
first="$first_plain"

# The numbers of a campaign's first line: how many runs, and how many of them failed.
ran() { sed -n '1s/^\([0-9]*\) runs in .*/\1/p' "$work/$1.out"; }
failures() { sed -n '1s/.* \([0-9]*\) runs failed\.$/\1/p' "$work/$1.out"; }
# What it said for people about its speed.
speed() { sed -n 's/^detvm: \([0-9]* runs in .* for one of ours\)\..*/\1/p' "$work/$1.err"; }

# ---- 1. How rare the race is -------------------------------------------------------------

echo "=== explore: how rare the planted race is: $runs runs from one snapshot, each with seeds of its own, and no search"
echo "    ($rounds rounds a thread, preempted every $preempt units of work on average; the host is quiet)"
for stages in 1 2; do
    explore "rare-$stages" "detvm.stages=$stages" --search seeds --most-runs "$((runs + 1))" --keep-going
    status=$?
    if [ "$status" -ne 0 ] && [ "$status" -ne 4 ]; then
        echo "FAILED: the campaign did not run (exit status $status)"
        tail -n 6 "$work/rare-$stages.err"
        failed=1
        continue
    fi
    echo "stages $stages: the assertion did not hold in $(failures "rare-$stages") of $runs runs. $(speed "rare-$stages")."
done
if [ "$(failures rare-1)" -gt 0 ] 2>/dev/null; then
    echo "ok: with one stage the race shows in a run now and then, so a seed does decide where the threads are switched"
else
    echo "FAILED: with one stage the race never showed. Nothing here is being searched for."
    failed=1
fi

# ---- 2. A boot for every run ---------------------------------------------------------------

echo "=== explore: a boot for every run: $boot_runs runs from the first instruction, each with seeds of its own"
explore boots "detvm.stages=2" --search seeds --root boot --most-runs "$((boot_runs + 1))" --keep-going
status=$?
if [ "$status" -eq 0 ] || [ "$status" -eq 4 ]; then
    echo "ok: $(speed boots). The assertion did not hold in $(failures boots) of them."
else
    echo "FAILED: the campaign did not run (exit status $status)"
    tail -n 6 "$work/boots.err"
    failed=1
fi

# ---- 3. One seed is one campaign, and the planted leak ---------------------------------------

echo "=== explore: one seed is one campaign: $campaigns campaigns of $same_runs runs, on the $offered CPUs on offer ($cores) and on CPU $first_core alone"
echo "    (preempted every $same_preempt units of work on average)"
gap="$same_preempt"
first="$first_same"
same=0
grown=0
seed=1
while [ "$seed" -le "$campaigns" ]; do
    explore "all-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going
    all=$?
    explore "one-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going --cpu "$first_core"
    one=$?
    if [ "$all" -eq "$one" ] && { [ "$all" -eq 0 ] || [ "$all" -eq 4 ]; } \
        && [ "$(ran "all-$seed")" = "$same_runs" ] \
        && cmp -s "$work/all-$seed/campaign.report" "$work/one-$seed/campaign.report"; then
        same=$((same + 1))
        nodes="$(sed -n '1s/.*\. \([0-9]*\) nodes in the tree.*/\1/p' "$work/all-$seed.out")"
        [ "${nodes:-1}" -gt 1 ] && grown=$((grown + 1))
        echo "seed $seed: the same campaign on $offered cores and on one: $same_runs runs, $nodes nodes, $(failures "all-$seed") runs failed, report $(cksum < "$work/all-$seed/campaign.report" | cut -d' ' -f1)"
    else
        echo "seed $seed: FAILED (exit status $all on $offered cores, $one on one)"
        diff "$work/all-$seed/campaign.report" "$work/one-$seed/campaign.report" | head -n 6
        failed=1
    fi
    seed=$((seed + 1))
done
echo "explore: $same of $campaigns campaigns are the same campaign on $offered cores and on one. $grown of them have a tree of more than its root"
if [ "$grown" -eq 0 ]; then
    echo "FAILED: no campaign's tree grew, so no run left a node and the order of the results decided nothing: these campaigns compared too little"
    failed=1
fi

echo "=== explore: the planted leak: results taken in the order they arrive"
leaked=0
leaking=$((campaigns < 3 ? campaigns : 3))
seed=1
while [ "$seed" -le "$leaking" ]; do
    explore "leak-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going --leak arrival-order
    status=$?
    if { [ "$status" -eq 0 ] || [ "$status" -eq 4 ]; } \
        && [ -f "$work/leak-$seed/campaign.report" ] && [ -f "$work/all-$seed/campaign.report" ] \
        && ! cmp -s "$work/leak-$seed/campaign.report" "$work/all-$seed/campaign.report"; then
        leaked=$((leaked + 1))
    fi
    seed=$((seed + 1))
done
if [ "$offered" -le 1 ]; then
    echo "note: with one CPU on offer the results arrive in the plan's order, and the leak cannot show"
elif [ "$leaked" -eq "$leaking" ]; then
    echo "ok: each of $leaking leaking campaigns wrote another report than the campaign with its seed"
else
    echo "FAILED: $((leaking - leaked)) of $leaking leaking campaigns wrote the report of the campaign with their seed"
    failed=1
fi

echo "=== explore: the planted leak: a machine that is used again keeps its timer chip from the run before"
stale=0
seed=1
while [ "$seed" -le "$leaking" ]; do
    explore "stale-all-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going --leak stale-machine
    explore "stale-one-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going --leak stale-machine --cpu "$first_core"
    if [ -f "$work/stale-all-$seed/campaign.report" ] && [ -f "$work/stale-one-$seed/campaign.report" ] \
        && ! cmp -s "$work/stale-all-$seed/campaign.report" "$work/stale-one-$seed/campaign.report"; then
        stale=$((stale + 1))
    fi
    seed=$((seed + 1))
done
if [ "$offered" -le 1 ]; then
    echo "note: with one CPU on offer every run follows the same run on the same machine, and the leak cannot show"
elif [ "$stale" -eq "$leaking" ]; then
    echo "ok: each of $leaking leaking campaigns is another campaign on $offered cores than on one"
else
    echo "FAILED: $((leaking - stale)) of $leaking leaking campaigns were the same campaign on $offered cores and on one"
    failed=1
fi
gap="$preempt"
first="$first_plain"

# ---- 4. The search finds the race ------------------------------------------------------------

echo "=== explore: the search: $campaigns campaigns with different seeds, each of at most $budget runs"
found=0
seed=1
while [ "$seed" -le "$campaigns" ]; do
    explore "find-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$budget"
    status=$?
    recipe="$(ls "$work/find-$seed"/run-*.recipe 2>/dev/null | head -n 1)"
    if [ "$status" -eq 4 ] && [ -n "$recipe" ] \
        && grep -q '^verdict: FAILED: an assertion did not hold: one thread at a time in the section$' "$recipe"; then
        found=$((found + 1))
        echo "seed $seed: found after $(ran "find-$seed") runs, $(sed -n 's/^detvm: [0-9]* runs in \([0-9.]* s\) .*/\1/p' "$work/find-$seed.err"), $(sed -n 's/^steps: //p' "$recipe") node(s) on the way"
    else
        echo "seed $seed: FAILED: not found in $(ran "find-$seed") runs (exit status $status)"
        failed=1
    fi
    seed=$((seed + 1))
done
echo "explore: $found of $campaigns campaigns found the race within $budget runs"

echo "=== explore: the same program with a lock around its sections: $campaigns campaigns of $guarded_runs runs"
quiet=0
seed=1
while [ "$seed" -le "$campaigns" ]; do
    explore "guarded-$seed" "detvm.stages=2 detvm.guard=1" --campaign-seed "$seed" --most-runs "$guarded_runs"
    status=$?
    if [ "$status" -eq 0 ] && [ "$(ran "guarded-$seed")" = "$guarded_runs" ] && [ "$(failures "guarded-$seed")" = 0 ]; then
        quiet=$((quiet + 1))
    else
        echo "seed $seed: FAILED: $(failures "guarded-$seed") runs failed of $(ran "guarded-$seed") (exit status $status)"
        head -n 3 "$work/guarded-$seed.out"
        failed=1
    fi
    seed=$((seed + 1))
done
echo "explore: $quiet of $campaigns campaigns on the guarded program reported nothing, in $guarded_runs runs each"

# ---- The host, busy from here on -------------------------------------------------------------

if [ "$loaded" != 0 ]; then
    count="$(getconf _NPROCESSORS_ONLN)"
    index=0
    while [ "$index" -lt "$count" ]; do
        sh -c 'while :; do :; done' &
        load="$load $!"
        index=$((index + 1))
    done
    for _ in 1 2; do
        sh -c 'while :; do dd if=/dev/zero of=/dev/null bs=1M count=4096 2>/dev/null; done' &
        load="$load $!"
    done
    busy="$count busy loops and 2 memory loops are running"
else
    busy="the host is left quiet (LOAD=0)"
fi

# ---- 5. One seed is one campaign, with the host busy -----------------------------------------

echo "=== explore: the campaigns of part 3 again, on the $offered CPUs on offer; $busy"
gap="$same_preempt"
first="$first_same"
again=0
seed=1
while [ "$seed" -le "$campaigns" ]; do
    explore "busy-$seed" "detvm.stages=2" --campaign-seed "$seed" --most-runs "$same_runs" --keep-going
    status=$?
    if { [ "$status" -eq 0 ] || [ "$status" -eq 4 ]; } \
        && cmp -s "$work/busy-$seed/campaign.report" "$work/all-$seed/campaign.report"; then
        again=$((again + 1))
    else
        echo "seed $seed: FAILED (exit status $status)"
        diff "$work/busy-$seed/campaign.report" "$work/all-$seed/campaign.report" | head -n 6
        failed=1
    fi
    seed=$((seed + 1))
done
echo "explore: $again of $campaigns campaigns are the campaign they were on a quiet host"
gap="$preempt"
first="$first_plain"

# ---- 6. The recipes --------------------------------------------------------------------------

echo "=== explore: the recipe of each failing run of part 4, replayed from the boot on another core; $busy"
replayed=0
recipes=0
seed=1
while [ "$seed" -le "$campaigns" ]; do
    recipe="$(ls "$work/find-$seed"/run-*.recipe 2>/dev/null | head -n 1)"
    if [ -n "$recipe" ]; then
        recipes=$((recipes + 1))
        # Another core each time, and never the first, on which the campaign booted.
        # shellcheck disable=SC2086 # $cores is a list of words.
        set -- $cores
        shift $(( (seed % (offered > 1 ? offered - 1 : 1)) + (offered > 1 ? 1 : 0) ))
        cpu="$1"
        "$detvm" replay "$recipe" --cpu "$cpu" > "$work/replay" 2>&1
        status=$?
        if [ "$status" -eq 0 ] && grep -q '^identical: the replay on CPU ' "$work/replay"; then
            replayed=$((replayed + 1))
        else
            echo "seed $seed: FAILED: the replay on CPU $cpu is not the run (exit status $status)"
            grep -A 3 '^DIFFERENT' "$work/replay" || tail -n 6 "$work/replay"
            failed=1
        fi
    fi
    seed=$((seed + 1))
done
echo "explore: $replayed of $recipes recipes replayed as the run they are of"
if [ "$recipes" -eq 0 ]; then
    echo "FAILED: there was no recipe to replay"
    failed=1
else
    # The planted fault. The last of a run's three seeds decides where its threads are
    # switched, so with another one there the guest does something else from the last
    # node on.
    recipe="$(ls "$work"/find-*/run-*.recipe | head -n 1)"
    sed 's/^\(last seeds: [0-9]* [0-9]* \)[0-9]*$/\11/' "$recipe" > "$work/wrong.recipe"
    "$detvm" replay "$work/wrong.recipe" --cpu "$first_core" > "$work/replay" 2>&1
    status=$?
    if [ "$status" -eq 1 ] && grep -q '^DIFFERENT: ' "$work/replay" && ! cmp -s "$recipe" "$work/wrong.recipe"; then
        echo "ok: the planted fault: a recipe with another seed for its last stretch does not replay as the run"
        sed -n 's/^DIFFERENT: /    /p' "$work/replay" | cut -c1-160
    else
        echo "FAILED: a recipe with another seed for its last stretch replayed as the run (exit status $status)"
        tail -n 4 "$work/replay"
        failed=1
    fi
fi

# ---- 7. A guest whose kernel gives up ---------------------------------------------------------

echo "=== explore: a guest whose kernel panics: the campaign must call the run failed, and its recipe must replay"
rm -rf "${work:?}/panic"
"$detvm" explore --kernel "$guest/vmlinux" --initrd "$guest/redis.cpio" --net 1 \
    --append "detvm.plan=panic" --most-runs 5 --out "$work/panic" > "$work/panic.out" 2> "$work/panic.err"
status=$?
recipe="$(ls "$work"/panic/run-*.recipe 2>/dev/null | head -n 1)"
if [ "$status" -eq 4 ] && [ -n "$recipe" ] \
    && grep -q 'FAILED: the guest stopped before the test ended: reset requested by the guest' "$work/panic.out" \
    && "$detvm" replay "$recipe" --cpu "$first_core" --out "$work/panic-replay" > "$work/replay" 2>&1 \
    && grep -q '^identical: the replay on CPU ' "$work/replay" \
    && grep -a -q 'Kernel panic - not syncing: Out of memory' "$work/panic-replay/replay.console"; then
    echo "ok: $(sed -n 's/^verdict: //p' "$recipe"). The replay is the run, and its console has the kernel's own words: $(grep -a -o 'Kernel panic - not syncing: [^.]*' "$work/panic-replay/replay.console" | head -n 1)"
else
    echo "FAILED: the guest whose kernel panics (exit status $status): $(head -n 2 "$work/panic.out" | tr '\n' ' ')"
    tail -n 3 "$work/replay" 2>/dev/null
    failed=1
fi

if [ "$failed" -eq 0 ]; then
    echo "=== explore: one seed is one campaign, the search found the race and nothing else, and every recipe replayed"
else
    echo "=== explore: FAILED"
fi
exit "$failed"
