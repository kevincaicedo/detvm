# M8: the orchestrator

Written 2026-12-08. What milestone M8 built, how it works, and what running it showed. Section 16 goes through the milestone's six checks one by one.

## 1. What M8 is

One program runs a **campaign**: many runs of one guest, in search of one that fails. It boots the guest once, takes a snapshot where the test begins, and from then on every run is a branch of a snapshot with three seeds of its own. The runs go on at once, one worker for each fast core. A run in which the guest says something that no run before said leaves a snapshot at that place, and later runs begin there. When a run fails, the campaign writes a **recipe**, and the recipe runs the failure again from the boot.

M7 ended with a tree that nobody walked: `branch` took one snapshot at one point. M8 is the part that decides where to go.

On the reference box a race planted in a guest program showed once in ten thousand runs with ten thousand seeds. Twenty campaigns with twenty seeds each found it, after 209 runs in the middle, in 2.5 s. The same campaign seed gave the same campaign on one core and on eight, quiet and under load, and the twenty failing runs replayed from their recipes on other cores.

What running it showed that nobody had planned for:

- **The tree needed a rule the plan did not have.** A node made late in a test takes runs that have no time left to fail. The tree now keeps, for each thing a guest says, the earliest place where it was said (section 8). On toy guests that took the search from finding the bug in 21 to 34 of 40 campaigns to 38 to 40.
- **Weighting towards nodes whose runs found something, which the plan asked for, was no better** than weighting by depth alone. Neither was weighting by how much of the test is left (section 16).
- **A run left nodes after its own failure.** The guest goes on talking after an assertion has failed, and those lines were new. Every run from such a node had failed before it began, and they were more than half of a campaign that goes on after a failure.
- **Half of an empty run's cost was one check:** reading all of memory at the end of every run, 128 MiB, to compare with the hash kept page by page (section 15).
- **A run with nothing in it costs 27.5 ms, most of it in the host's kernel, and eight workers do 4.9 times what one does.** The test itself scales to 6.6. Making and unmaking machines is the first thing in the way of more runs a minute.
- **The guest's time says little about speed once preemption is seeded.** A point of preemption moves the guest's clock to its next tick. "3.86 s of the guest's time for one of ours" is mostly that.
- **Two of the three seeds do not move this bug at all.** Without seeded preemption 2,000 runs with 2,000 seeds ended at the same nanosecond of the guest's time.
- **One word more on the kernel's command line is another campaign.** `detvm.stages=2` is the default, and writing it out moves the root by 60 exits: the same campaign seed then finds the race in another run. A recipe holds the command line for that reason.

Seven things were built:

- **The commands** (section 2): what an orchestrator asks of a machine, as one Rust type, and **the worker** (section 3), the thread that owns machines and serves commands between bursts.
- **A seam with two engines behind it** (section 4): real machines under KVM, and machines made of arithmetic, on which the orchestrator is tested where there is no KVM.
- **The campaign** (sections 5 and 6): runs planned a generation at a time from one seed, run by all workers, and taken in the order of the plan.
- **What counts as new, and the tree** (sections 7 and 8): which nodes there are, which run begins where, and what is dropped when memory runs out.
- **The verdict, the recipe and its replay** (sections 9 and 10).
- **A guest program with a race planted in it** (section 11), and the same program with the race taken out.
- **A new crate, `detvm-explore`, two commands and a script** (sections 12 to 14): `detvm explore`, `detvm replay` for a recipe, and `scripts/explore.sh`, with one planted leak and one planted fault.

## 2. The commands

`Command` is one type, in `detvm-explore`. A command names a machine by a number that its worker gave it, and has one answer.

| Command | What it does | Answer |
|---|---|---|
| `Boot` | Makes the guest's first machine, at its first instruction | The machine's number |
| `Branch { from, seeds }` | Makes a machine from a sealed snapshot. With seeds it runs on as another machine. Without, as the one the snapshot is of | The machine's number |
| `Run { machine, until, at_most_ns }` | Runs the guest, burst after burst, until what was asked for holds | Why it stopped, how many bursts it took, where the machine stands, what the guest has reported |
| `Stop { machine }` | Ends that machine's run at its next burst boundary | Whether it was running |
| `Look { machine }` | Nothing to the machine | Where it stands, what the guest has reported, whether it is in a run |
| `Said { machine, from }` | Nothing to the machine | What the guest told the monitor, from its `from`-th thing on, one line each |
| `Snapshot { machine }` | Takes a snapshot where the machine stands, or at the first place after that where it can be saved whole | The snapshot, and the place it is of |
| `Restore { machine, to, seeds }` | Puts a snapshot of this machine back, with new seeds or with its own | Where the machine stands now |
| `Seeds { machine, seeds }` | Gives the machine new seeds where it stands | Where it stood |
| `Seal { snapshot }` | Makes a snapshot into one that any worker can branch from | The sealed snapshot |
| `Close { machine }` | Ends the machine | The record of its run |

**What a run can be asked to last for** (`Until`): a number of bursts, an amount of the guest's time, an amount of its work, a number of its exits, until the guest was idle for so long within one burst, until it reports anything, until it says that its set-up is complete, until it says something that is news to a campaign (section 7), or to its end. A run can also be given a limit of the guest's time (`at_most_ns`), and says `OutOfTime` when it gets there first.

A run stops at a burst boundary, the first one at which what was asked for holds. So "for 25,000 units of work" means at least that many: a stop at an exact count is M5's, and no part of a campaign needed one.

**The plan's list had `drop`, and there is none.** A snapshot is a value. Whoever holds the last reference to it lets go, and the pages it shared with nobody go with it (M7). `Close` is for machines, which do belong to a thread.

**They are M7's calls behind one door.** `Snapshot` is `Snapshots::take`, `Restore` is `Snapshots::restore`, `Seal` and `Branch` are `Snapshot::seal` and `Sealed::branch`. `Seeds` is new only as a word: it is a snapshot of the machine put back at once with other seeds, which M7 showed to be the same as a branch with them. A recipe's replay stands on that (section 10).

## 3. The worker

A machine cannot leave the thread that made it: the counter of its guest's work belongs to that thread (M7). So there is one **worker** for each core that guests run on. It is a thread, pinned to its core, that owns machines and serves commands for them. A command can be sent from any thread. The sender gets something to wait on, or to ask later.

**A command is served between two bursts.** The worker's thread is the one that runs the guest, so during a burst it does nothing else. At each burst boundary of a run it takes in what has arrived:

- `Stop`, `Look` and `Snapshot` for the machine that is running are served there.
- Everything else waits for the run to end, in the order it came. A command never overtakes an earlier command for the same machine.

A snapshot needs a clean point (M7), and a burst boundary is not always one. Then the snapshot waits for the next boundary. If the run ends first, the snapshot is the first thing served after it, before anything that arrived later. If the guest's run is over by then, the answer says so.

**What a command finds in the middle of a run depends on when it arrived, and that is the host's doing.** The types cannot forbid it, so the rule is the campaign's: it never sends one. It says how long a run is to last when it starts it, and the length is in the guest's terms. `Stop` is for people and for a campaign that is being ended.

A worker that is dropped stops what it runs at the next burst boundary and drops its machines on their own thread. If a worker's thread dies, whoever waits for an answer is told that the worker is gone, and does not wait for ever.

## 4. Two engines behind one seam

The worker and the campaign see a machine through two traits, `Machine` and `Engine`. A machine runs one burst, says where it stands (`Point`: the guest's time, its work, its exits, how much time the clock skipped), says what the guest has reported, gives and takes snapshots, and ends in a record. An engine boots a machine, seals a snapshot, makes a branch, says how large a sealed snapshot is, and gives the fingerprint of a record.

- **`OnKvm`** is the real thing: M7's recorded run in bursts, its snapshots and its branches. What it does not know is how the first machine is made, which kernel and which devices. Whoever starts a campaign brings that, as a `Guest`.
- **`Toy`** is a machine made of arithmetic. A burst turns one number into the next by a rule that the three seeds are part of. Now and then the number makes the "guest" write a line, report an assertion or leave its clock idle. It can be told to stand at places where it cannot be saved, to take the host a while, to fail, and to wait at a gate before each burst.

The toy is why the orchestrator's own tests need no KVM, and why they can be exact about a thing that is a race on a real machine. A test closes the gate, sends a command, opens the gate for one burst, and knows at which boundary the command has to be served. On a real machine a test can only try until a command happens to arrive in the middle (section 16, check 1).

A toy guest can have a bug planted in it: one burst in `rare` takes it a level deeper, and at level `deep` its assertion does not hold. That is the planted race of section 11 in small, and the search rules of section 8 were measured on it first: forty campaigns with each of three rules take ten seconds.

A toy is as deterministic as a machine can be. Whatever differs between two campaigns on toys is the orchestrator's own doing.

## 5. One run

`drive` is one run of a campaign, from any thread, on the worker that will own the machine:

1. `Branch` from the node's sealed snapshot, with the run's seeds.
2. `Run` until the guest says something that is news, with what is left of the run's budget of the guest's time as its limit.
3. Read what the guest said. If something of it is news, take a `Snapshot` there: a **candidate**, a place a later run could begin at. At most four in one run, and none after an assertion has failed: every run from such a place has failed before it begins.
4. Back to 2, until the guest's run is over or the budget is used up.
5. `Close` the machine, and take the fingerprint of its record.

What comes back is the verdict (section 9), where the run ended, its fingerprint, what the guest said that the campaign had not heard, and the candidates.

**Nothing in a run follows from how fast the host was.** The run stops where the guest says something, and at a limit of the guest's own time. Both are burst boundaries that the guest decides. The same task gives the same outcome on every worker, and section 16 is the check of that.

**The worker reads what the guest says, and runs on when it is not news.** The first version stopped a run at every report and let the campaign decide. A guest that reports a hundred known things then costs a hundred round trips between two threads. The goal `News` takes the campaign's list of known things with it, so the round trips are as many as there is news.

**The fingerprint of a run** is a hash over how it ended, where it ended, and the hash of each piece of the machine's state at the end: the registers, each device, the clock, the event queue, memory. It does not cover the trace or the state hashes along the way, and the reason is the replay. A branch's record holds those from its snapshot on, a boot's from the boot, and the two have to agree. It does not cover the content of a disk either: no guest of this milestone has one. A campaign on the Redis guest has to add it.

## 6. A campaign, in generations

The campaign boots the guest on its first worker and runs it to where the test begins: by default to where the guest tells the monitor that its set-up is complete. It takes a snapshot there and seals it. That is **the root**, node 0 of the tree. What the guest said on the way is known from the start.

**A generation is a list of runs,** 32 by default: for each, the node it begins at and its three seeds. The list is drawn from the campaign's seed and from what earlier generations found, before any run of it starts. Then:

1. Each worker has a driver, a thread that takes the next run of the list and drives it (section 5). Which worker gets which run is whoever is free first.
2. When all runs are done, their results are put in the order of the list.
3. They are taken one by one in that order: into the report, and into the tree.

Three things make the same seed the same campaign, on one worker and on eight:

- **A run cannot see what another run of its generation found.** Every run of a generation is given the same list of known things, the one from before the generation.
- **A run's outcome does not depend on its worker** (section 5).
- **The results are taken in the plan's order.** Which run gets which number, which of two runs that say the same new thing leaves the node, which snapshot is dropped when memory runs out: all of that is decided in step 3, and step 3 does not know who finished first.

The planted leak is step 2 left out (section 13).

**The first generation is one run, the plain run:** from the root to the end with the first machine's own seeds. What the guest says in it is what the test says when nothing unusual happens, and none of it counts as new afterwards. It leaves no nodes.

A campaign ends when its runs are used up (`--most-runs`), or with the generation in which a run failed. With `--keep-going` only the first.

**The report** holds every node and every run: for a node the run that left it, its place, what was new there, how many runs began at it and whether it still has its snapshot. For a run its generation, its node, its seeds, its verdict, where it ended and its fingerprint. Nothing in it is a time of the host's or the number of a CPU. Two campaigns were the same campaign when their reports are the same file, and that is how the check compares them.

## 7. What is new

A guest's programs talk to the monitor through the DST port (M6): a line for the journal, an assertion that held or did not, that set-up is complete, a request for a random number, the exit code. The monitor writes each down with the guest's time.

**What a search steers by is a line a program chose to write:** a line for the log, or an assertion with its name and whether it held. The time is taken off, so the same line at another time is the same thing. The rest is the same in every run or different in every run, and says nothing: that set-up is complete, the exit code, a random number.

So a program under test decides what the search can see, by what it logs. That is coarse, and it costs the guest nothing: no instrumented code, and no slower guest. The planted race is built so that one line of its log is the halfway mark (section 11). A program that logs nothing on the way to its failure gives the tree nothing to hold on to, and the search is then seeds from the root.

## 8. The tree

**A node** is a snapshot, the run that left it, and what the guest had just said that was new. A node's parent is the node its run began at, so the way from the root to a node is a list of runs: with these seeds as far as this place, then with those as far as that. The snapshots are sealed, because a run that begins at a node may be on any worker.

**The tree keeps the earliest place for each thing.** This rule was not in the plan, and the first real campaigns asked for it. A node made late in a test has little of the test left for its runs to go wrong in. In the planted race the halfway line can come in the first round or in the last, and a node from the last round is worth nothing: no run from it has time for the second clash. So a run in which the guest says a *known* thing at an earlier time than the tree has it leaves a snapshot too. The node that was the earliest place until then is that no longer, and a node that is the earliest place for nothing gives its snapshot up. It stays in the tree as a step of the ways that go through it.

"Earlier" has a margin: a new place has to be an eighth of the way closer to the root than the old one. Without it every run that is a microsecond earlier would cost a snapshot and a seal.

**Which node a run begins at is drawn by weight.** A node weighs more the deeper it is, and less with every run that began at it:

    weight = (1 + depth) / (1 + runs that began here)

Depth is how many times something new had to be said to get there. The plan said "weighted towards nodes whose runs showed something new". That was built and measured, and it was no better (section 16). A node whose runs found something has, by that, children, and the children are where the next runs should go. The count is still kept and printed for each node.

`--search tree` draws every node alike, and `--search seeds` begins every run at the root: no tree, the search that a tree has to beat.

**Memory.** The tree's snapshots may hold `--tree-mib` of the host's memory, 4 GiB by default, the root not counted. Beyond that the node that weighs least loses its snapshot, the oldest first among equals. The root keeps its own. A sealed snapshot of the planted guest holds 25 MiB and sealing is not incremental (M7), so 4 GiB are some 160 nodes. No campaign of this milestone came near. The earliest-place rule keeps one snapshot for each different thing a guest says before it fails, and the planted guest says one such thing: its trees had the root and one more snapshot at a time, and the nodes that had given theirs up.

## 9. The verdict

A run **passed** when the guest ended the test with exit code 0 and every assertion it reported held. Everything else is a failure, and the report says which:

- an assertion did not hold: the name of the first one,
- the test ended with another exit code,
- the guest stopped before the test ended: a halt, a reset, a shutdown. A kernel that panics is meant to end here: its command line tells it to reboot at once. No guest of this milestone panicked, so that was not seen,
- the test did not end within the run's budget of the guest's time (`--budget-ms`).

The last is a failure and not an error: a guest that hangs is a finding. What is not a finding is a campaign that cannot go on, because a worker failed or the guest never got to the root. Those end the command with a message and exit status 2.

## 10. The recipe and its replay

A failing run is written down as a file. It is M6's record of a run, the same lines, with the way through the tree added:

    kernel hash: cdcc498a…            the guest's files, by their hashes
    initrd hash: c2f70417…
    append: detvm.plan=planted detvm.rounds=5000
    preempt: 10000000                 the machine's options, all of them
    checkpoint every: 4               the length of a burst, in exits
    host cpu: GenuineIntel family 6 model 183 stepping 1 …
    host microcode: 0x133
    recipe: detvm explore 1
    campaign seed: 12
    campaign run: 147
    root: 21623907 28458745 17448 618564
    steps: 1
    step 1 seeds: 11688642812585293223 12480472695056416223 8770912137517511218
    step 1 to: 41322914 47464513 17900 17489850
    last seeds: 16172783588694895285 1832257461596577346 2730260975968066423
    said before: 5
    end: 54890278 93018186 18483 24780005
    verdict: FAILED: an assertion did not hold: one thread at a time in the section
    end fingerprint: 689bb45f6ca8…

A place is four numbers: the guest's time, its work, its exits, and how much of the time the clock skipped.

**`detvm replay file.recipe`** boots the guest and takes it along the way:

1. From the boot to the root, with the first machine's seeds.
2. For each step: give the machine the step's seeds where it stands, and run it to the step's place.
3. Give it the run's own seeds, and run it as far as the run went.

A stretch is run for a number of exits. A burst is a fixed number of exits, so a count of exits names a burst boundary exactly. After each stretch the machine has to stand where the recipe says, in all four numbers, or the replay stops and says at which step it left the way. At the end the verdict, the place and the fingerprint have to be the run's.

**In the campaign the seeds went to a branch of a sealed snapshot, on some worker. In the replay they go to one machine, in place.** That these are the same is M7's result, and the replay is a second proof of it with every recipe.

The replay refuses a host with another CPU model or microcode, as M6's does, and a guest whose files do not have the recipe's hashes.

**The replay runs the whole machine again and keeps its record.** `--out` writes the serial output. A campaign's runs keep nothing along the way (section 15), so the recipe is also how to look at a failure: replay it, with whatever is to be seen switched on.

## 11. The planted race

`guest/planted` is a program for the inside of the guest, and the plan `planted` runs it as the test. Two threads do rounds. Most of a round is private work, 8,035 instructions. At the end of each round the thread passes through a **section** that only one thread should be in, and nothing guards it: the thread writes its name into a shared word, does a few instructions, and looks whether the word still holds its name.

The guest has one CPU. So both threads are in the section at once only when the kernel takes one off the CPU inside a window of some 15 instructions, and the other gets to its own section before the first comes back.

- **One stage** (`detvm.stages=1`): the first clash is the failure.
- **Two stages** (the default): the first clash writes a line to the log, "two threads were in the first section at once", and from then on both threads use a second section of the same kind. A clash in that one is the failure. The failure lies behind a state that is itself rare.
- **Guarded** (`detvm.guard=1`): every pass through a section is made under a lock. The same program without its bug.

**Without seeded preemption it did not show.** The kernel then switches these two threads at its own ticks, at the same instructions in every run: 2,000 runs with 2,000 seeds all passed, and all ended at the same nanosecond (section 16). With `--preempt N` the monitor makes the guest's timer fire at points of the guest's work that the run's third seed draws, N units apart on average, and the kernel switches threads there. Another seed is other points. How often a point falls into the window is section 16's first number.

The program was first tried on the host, outside any guest, pinned to one CPU, with a window a hundred times as wide and a tenth of the private work. The host's own scheduler shows the race there within some thousands of rounds, and the guarded program went through 200,000 rounds without it. That is how it is known to be a race, and not a mistake in the check.

## 12. The two commands

**`detvm explore`** takes a guest the way `boot` does, and runs a campaign on it:

    detvm explore --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --net 1 \
        --append "detvm.plan=planted detvm.rounds=5000" --preempt 10000000 \
        --campaign-seed 12 --most-runs 5000 --budget-ms 2000 --out /tmp/campaign

It says where the root is and how large, prints a line every sixteen generations, and at the end the summary: runs, generations, nodes, how many new things were seen, each failing run with its verdict, and each new thing with the run that first showed it. With `--out` it writes `campaign.report`, which is everything, and `run-N.recipe` for each failing run. Exit status 4 when a run failed, as `boot` has for a guest that fails.

How fast it was goes to the terminal, for people, and is in no file: runs a minute, and the guest's time for one second of ours.

| Option | Default | |
|---|---|---|
| `--campaign-seed` | 0 | What the plan is drawn from |
| `--most-runs` | 1000 | The plain run counted in |
| `--generation` | 32 | Runs to a generation |
| `--budget-ms` | 10000 | The guest's time one run may take, from its node |
| `--search` | `weighted` | Or `tree`, or `seeds` |
| `--root` | `setup` | Or `boot`: the tree begins at the first instruction, and every run from the root is a whole boot |
| `--tree-mib` | 4096 | What the tree's snapshots may hold |
| `--burst` | 4 | Exits between two places where a machine can be stopped and saved |
| `--keep-going` | off | Do not end at the first failing run |
| `--leak arrival-order` | off | The planted leak |

A flat guest can be explored too, from `--root boot`. It has no test in it, so each of its runs "fails" by halting. That is of use for one thing, and the command's checks use it for that: to show the workers, the report and a recipe at work on a host that has nothing but KVM.

**`detvm replay`** got a second meaning. Given a directory it replays a recorded run, as since M2. Given a file it takes it for a recipe (section 10). It prints `identical: the replay on CPU 6 is the campaign's run 147: …` or `DIFFERENT: …` with both endings, and its exit status is 0 or 1.

## 13. The planted leak and the planted fault

**The leak: `--leak arrival-order`.** The results of a generation are taken in the order the workers finished. The outcome of each run is still the same. What changes is everything the campaign makes of them: which run gets which number, which of two runs with the same news leaves the node, and with that the next plan. Two campaigns with one seed are then two campaigns. The check that compares reports turns red with the first generation in which two runs finish out of the plan's order. With eight workers and 32 runs to a generation that did not take long: every leaking campaign that was run wrote another report (section 16).

With one worker there is one order, and the leak cannot show. The script says so and does not count it.

**The fault: a recipe with another seed.** The check of the recipes compares a replay with what the recipe says the run came to. To show that it can fail, the script changes one number in a recipe, the seed that says where the last stretch is preempted. The replay then gets to the node as before, runs on as another run, and has to say `DIFFERENT`.

Along the way the tests and checks were tried against faults put in by hand and taken out again: a worker that serves commands out of their order, a snapshot that does not wait for a clean point, a restore that puts nothing back, new seeds that lose the one for preemption, and an idle goal that adds up over bursts. Each turned a test red.

## 14. Where the code is

| Crate | What M8 put there |
|---|---|
| `detvm-explore` (new) | `command.rs`: the commands and their answers. `worker.rs`: the worker. `engine.rs`: the seam. `kvm.rs`: real machines behind it. `toy.rs`: machines of arithmetic. `run.rs`: one run, the verdict, what is news. `campaign.rs`: generations, the tree, the report. `recipe.rs`: the way of a run and its replay |
| `detvm-core` | `Seeds`: a machine's three seeds as one value |
| `detvm-snap` | A snapshot with other seeds, as a value: what `Seeds` and a replay's steps are made of |
| `guest/planted` (new) | The program with the race, and its plan |
| `bins/detvm` | `explore`, `replay` for a recipe, the options and the leak |

`detvm-explore` has no unsafe code and makes no system call. Without KVM it builds with the toy alone, so its 23 tests of the worker and the search run on any machine, and 6 more drive real machines. It is on the list of crates that may not read the host's clock: a campaign that looked at the time would plan by it. The times in this document are taken by the command, around the campaign.

## 15. What it costs

All of this is on the reference box with nothing else running, on its eight fast cores, one worker each (CPUs 0, 2, … 14). The guest is the planted program with 128 MiB and one network card. Its root is 21.7 ms of the guest's time after the boot, some 17,500 exits in, and getting there takes 0.2 s. The root's sealed snapshot holds 25 MiB. From the root a whole test is 82 million instructions: 5,000 rounds for each of two threads.

**A state hash was taken at the end of each run, and none on the way.** The command prints that line with its numbers, because M7 found that the hash is a price that has to be named.

| Campaign | Runs | Time | Runs a minute | The guest's time for one second of ours |
|---|---|---|---|---|
| Seeds from the root, eight workers | 10,001 | 113.5 s | **5,287** | 3.86 s |
| The same, one worker | 801 | 61.6 s | 780 | 0.57 s |
| A boot for every run, eight workers | 1,001 | 34.4 s | 1,746 | 2.05 s |
| The same, twenty times as long, with the rig's emulator running on the box beside it | 20,001 | 639.4 s | 1,877 | 2.19 s |
| Seeds from the root with no seeded preemption, eight workers | 2,001 | 20.8 s | 5,760 | 2.19 s |

**The guest's time is not a measure of work here.** The clock gives a nanosecond for eight instructions and a microsecond for an exit (M4), so 82 million instructions are 10 ms. But a point of seeded preemption makes the guest's timer fire at once, which is the clock moved to its next tick, up to 4 ms on. A run with eight such points passes some 40 ms of the guest's time. "3.86 s for one of ours" is mostly those jumps. What the eight workers did is 7.2 billion guest instructions a second, 0.9 billion a core. Outside a guest the same loop does 2.0 billion a second on one of these cores (3.2 billion instructions in 1.59 s, measured once).

**A run has a fixed cost, and it is the larger part.** With the test cut down to one round, a run is what stays: the branch, the agent starting the program, two threads, the reports, the end. That is 13.5 ms of the guest's time and about a thousand exits.

| Workers | Runs a minute, the test at one round | Against one worker | Runs a minute, the test at 5,000 rounds | Against one worker |
|---|---|---|---|---|
| 1 | 2,179 | | 780 | |
| 2 | 3,606 | 1.7 | | |
| 4 | 6,269 | 2.9 | | |
| 8 | 10,627 | 4.9 | 5,159 | 6.6 |

So one run costs one worker 27.5 ms with nothing in it and 77 ms with the test, 49 ms of which are the guest's own instructions. With eight workers the empty run costs each of them 45 ms. What is known of where that goes:

- **Most of it is in the host's kernel.** A profile of one worker over 400 empty runs has 70% of its samples there, in KVM's modules and the kernel proper. They could not be given names: the box shows kernel addresses to root only. 14% are in `detvm`, half of that in the hash, and 4% in the C library.
- **A run is nearly two thousand calls to KVM** and a thousand reads of the counter of work, one at each exit. It also starts one thread, the guard against a guest that never exits.
- **The fixed part does not scale to eight.** 4.9 times one worker, where the test itself scales to 6.6. During a campaign of seeds the process used 5.4 of its eight cores, seen once. Part of that is known: the workers wait at the end of each generation for its slowest run, and for the results to be taken. The rest is a guess that was not looked into: eight threads make and unmake machines in one process, and meet in the kernel on its one address space.
- **Reading all of memory at the end of a run was half of it.** M7's check that the hash kept page by page is the hash of what is in memory reads 128 MiB. Without it in a campaign's runs the empty run went from 78 ms to 43 ms of a worker's time. A replay still does it.

**A boot for every run costs three times a run from the snapshot:** 275 ms of a worker's time against 91 ms. The boot of this guest is short, a fifth of a second. A guest that takes two seconds to set up would not be searched from its boot at all.

**The tree's memory:** 25 MiB for each node that has its snapshot, sealed whole (M7: 8 ms each, not measured again here). The campaigns of this milestone held the root and one more.

> **Note, 2026-12-09 (M9).** The fixed cost is mostly gone. A worker now keeps the machine of a run that was closed and puts the next run's snapshot into it in place, so a run no longer makes a machine and takes one apart. Measured at M9's close, with M9's guest: an empty run costs one worker 5.9 ms (27.5 above), eight workers do 7.4 times one worker's empty runs (4.9 above) and 7.7 times its full ones (6.6), 11.4 billion guest instructions a second (7.2), and the first line of the table is 8,246 runs a minute (5,287). A boot for every run: 2,613 (1,746). The command's speed line now says the guest's instructions next to its time. [M9's write-up](m9-faults.md), section 20, has the table.

## 16. What running it showed

On the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-48 with both parts of the detvm patch in its KVM modules, guest kernel 6.18.66. The box's kernel had been updated the day before, from 7.0.0-44. The modules were built again for the new release, and E1 (50,000 rounds on each fast core) and E2 (100,000 stops for each loop) were run again at full size and passed, before any of M8 was measured. `scripts/test-kvm.sh` passes on the final code: 466 tests, 79 of them under KVM, 305 checks of the command, the same 305 again on other cores with every CPU busy, twenty seeds of preemption, ten seeds of the Redis workload under load, the snapshot script with three seeds, and M8's script with three campaign seeds. The lint is clean for four targets, and `cargo doc` builds without a warning.

The milestone's run is `scripts/explore.sh target/release/detvm guest/out`, made on 2026-12-08 with the final code: 23 minutes. Its first four parts run on the quiet box. For the last two every one of the 24 CPUs has a busy loop and two more loops copy memory. The guest is the planted race with 5,000 rounds a thread.

| Check | Result |
|---|---|
| 1. Every command has a test that drives a real VM. A command that arrives while the guest runs is served at the next burst boundary, never inside the burst | Yes. Six tests in `crates/detvm-explore/tests/commands.rs` drive the built-in guests under KVM: `boot`, `run` to every kind of goal, `look`, `said`, `snapshot`, `restore`, `seeds`, `seal`, `branch` on another worker and core, `stop`, `close`. A machine driven in pieces, saved, sent back to its middle and run on has done the plain run, trace and fingerprint. **A command in the middle of a run:** on a toy a gate holds the machine inside a burst, so the test knows the boundary the command must be served at, and that it is not served before. On a real machine nothing can hold a guest inside a burst, so the test sends a look, a snapshot and a stop into a running guest, a little later each time, until each has arrived in the middle. Each is answered at a count of exits that is a multiple of the burst, and the run is the plain run all the same |
| 2. Two campaigns with the same seed are the same campaign: tree, runs, fingerprints, report. 20 of 20, quiet and under load, with one worker and with eight | **Yes, 20 of 20, three ways.** Twenty campaign seeds, 200 runs each in eight generations, preempted every 2.5 million instructions so that the trees have something in them: 2 to 5 nodes, and 2 to 10 failing runs, since these campaigns go on after a failure. For each seed the report of the campaign on eight cores is the same file as the report of the campaign on CPU 0 alone, and the same file again with the host under load. A report has every node and every run with its fingerprint |
| 3. The campaign finds the planted race in each of 20 campaigns with different seeds, within a budget set from step 2. On the guest without the race, 20 campaigns report nothing | **Yes, 20 of 20,** within a budget of 5,000 runs: half of the ten thousand runs in which seeds alone showed the failure once. The runs each campaign needed: 97, 97, 97, 129, 129, 129, 161, 161, 193, 193, 225, 257, 289, 321, 321, 321, 513, 673, 737 and 2,593. In the middle 209, on average 382. **On the guarded program 20 of 20 campaigns reported nothing:** no failing run, and no node, because the halfway line was never written. In the script's run they had 2,000 runs each. They were then run again with the search's own budget, 5,000 runs each, which is the script's default since: 20 of 20 again, 100,000 runs without a failing one and without the halfway line |
| 4. The failing run's recipe replays 20 of 20: from the boot, on another core, with the host under load | **Yes, 20 of 20.** The twenty failing runs of check 3, each replayed on one of CPUs 2 to 14, never on CPU 0 where the campaign's first machine booted, with the host under load: each ended at the same count of work and of exits as in its campaign, with the same verdict and the same fingerprint of the machine's state, memory included. Each recipe has one step: the run that wrote the halfway line, and then the run that failed. The planted fault, a recipe with another seed for its last stretch, is `DIFFERENT` |
| 5. The numbers are recorded: runs a minute, seconds of the guest's time for one of ours, and the time to the planted bug with the tree against a boot for every run | Section 15 for the first two: 5,287 runs a minute on eight cores and 3.86 s of the guest's time for one of ours, with what that time means. The time to the bug is below |
| 6. Planted leak: a campaign that takes its results in the order they arrive. Check 2 turns red | Yes. Three campaigns with `--leak arrival-order`, seeds 1 to 3: each wrote another report than the campaign with its seed |

> **Note, 2026-12-09 (M9).** Check 2's script depended on the guest more than it showed. Its campaigns are preempted four times as often as the others so that their trees get a few nodes. With M9's guest the plain first run of those campaigns had two threads in the first section itself, nothing after it was news, and every tree stayed at its root: twenty campaigns compared equal with little in them to compare, and the check was green. `scripts/explore.sh` now gives the first machine the first seed whose plain run does not say that line, and fails when no tree grows. On M9's code: 20 of 20 the same on eight cores and on one, trees of 2 to 5 nodes, and the same under load.

**How rare the race is** (step 2). Ten thousand runs from the root, each with seeds of its own, no tree:

| | Runs in which the assertion did not hold |
|---|---|
| One stage: the first clash is the failure | 157 of 10,000 |
| Two stages: a clash, and later in the same run a second one | **1 of 10,000** |
| One stage, and no seeded preemption | 0 of 2,000 |

Without seeded preemption every one of the 2,000 runs ended at the same nanosecond of the guest's time, 43,938,665. Their fingerprints all differ, as they must: a machine's seeds are part of its state. But the first two seeds, what the guest takes for random and how long its devices take, move nothing in when these two threads run. The third seed is what finds this bug.

One clash in a run has a chance of 1.6%. If a second clash were as likely in what is left of the run, two would have a chance of about half of 1.6% squared, one in 8,000. One in 10,000 was seen, once, which says no more than that the two agree.

**The time to the bug** (check 5):

| Search | Runs to the failure | Time on eight cores |
|---|---|---|
| The tree, weighted: 20 campaigns | 97 to 2,593, in the middle 209, on average 382 | 1.1 to 22 s, in the middle 2.5 s, on average **3.9 s** |
| Seeds from the root, no tree | once in 10,000 | 114 s for the 10,000 |
| A boot for every run, no snapshot at all | twice in 20,000: at run 12,100 and at run 18,368 | **6 min 27 s** to the first, 10 min 39 s for the 20,000 |

Seeds alone showed the failure three times in 30,000 runs, from the root or from the boot, which is the one in 10,000 that the first measurement gave. The plan's first risk was that the tree would not beat seeds. It does here, by some twenty-five times in runs. In time it is eighty to a hundred times ahead of a search that boots for every run, which pays three times as much for each run: that search took 387 s to its first failure and 320 s for each of the two it found, against 3.9 s. The reason is the one the planted bug was built to show: the failure lies behind a state that the program reports, so a run that begins at that state has one rare thing left to happen and not two.

**What one campaign looks like.** Campaign seed 12 on this guest, 161 runs in 2.1 s. Run 126 began at the root and passed, and on its way the program wrote the halfway line, in round 1,041 of thread 1, at 41.3 ms. The campaign kept the machine as it stood there: node 1. The next generation planned all of its 32 runs at node 1: a node that has not been tried outweighs a root that has been tried 129 times. The 19th of them, run 147, was switched by its third seed inside the second section in round 2,782, at 54.9 ms. The recipe is the one in section 10. Replayed on CPUs 6 and 14 it ends at the same place with the same fingerprint, and the serial output of the replay has both lines of the program: "fell back to the second section in round 1041" and "FAILED. Thread 1 found another thread in its section, in round 2782".

**Which weights were tried.** On the toy first, forty campaign seeds for each of four guests (`cargo run --release -p detvm-explore --example toy_search`). The guests differ in how rare a level is and how many levels lie before the failure:

| One burst in … goes a level deeper, the failure is at level … | Weighted: found, runs in the middle | Every node alike | Seeds from the root |
|---|---|---|---|
| 400, 4 (at most 3,000 runs) | 40 of 40, 276 | 38 of 40, 404 | 0 of 40 |
| 150, 6 (3,000) | 40 of 40, 249 | 40 of 40, 406 | 0 of 40 |
| 1,000, 3 (3,000) | 38 of 40, 470 | 39 of 40, 576 | 2 of 40 |
| 250, 5 (4,000) | 40 of 40, 357 | 40 of 40, 584 | 0 of 40 |

Before the tree kept the earliest place for each thing, every weight that was tried found the bug in 21 to 34 of 40 campaigns on these guests. The ones that were tried and dropped, all on the toy: by what a node's runs found, which is what the plan had; by how much of the test was left at the node; by the number of runs alone; with a square root over the number of runs; and two mixtures of those. None was better than depth over runs, and the simplest stayed.

On the planted race, twenty campaign seeds each:

| | Found | Runs in the middle | On average | Most |
|---|---|---|---|---|
| Weighted, as it is: the script's run | 20 of 20 | 209 | 382 | 2,593 |
| Weighted also by how much of the test was left at a node | 20 of 20 | 225 | 375 | 2,369 |
| Weighted, as it is, with the kernel's command line one word shorter | 20 of 20 | 273 | 367 | 1,761 |
| Every node alike (`--search tree`), on that same command line | 20 of 20 | 337 | 455 | 1,697 |

The first two rows are the same twenty campaigns, and do not tell the two weights apart. The last two are another twenty, because a shorter command line is another boot. There the tree with every node alike is behind the weighted one by a fifth on average. That is the direction the toy showed and less than it showed, and twenty campaigns do not make it certain.

**Also run, beyond the six checks:**

- **The orchestrator on toys:** 23 tests, among them a campaign that is the same with one worker, with two and with eight when the runs take the host different lengths of time, the planted leak turning that red, a tree that finds a bug of six levels that 2,000 runs from the root do not, a node that gives way to an earlier place, a path that replays from the boot, a tree over its budget of memory that drops snapshots and never the root, and a campaign that says why it cannot go on.
- **A campaign on a flat guest,** in the command's checks: nine runs of `hello` from its boot, the same campaign on one CPU, and the recipe of one of its runs replayed. Each run "fails" by halting. It is there so that every host shows the workers and a recipe at work (section 17).
- **A run that does not end within its budget** counts as failed: a campaign with 5 ms for each run of this test, five of five.
- **A guest that never says its set-up is complete** is refused with what was waited for, and so is a campaign with the host's time in its clock.
- **The earlier milestones' checks on M8's build.** `scripts/test-kvm.sh` runs them every time, and they pass: twin runs on other cores under load, twenty seeds of preemption, ten seeds of the Redis workload, and under Redis the snapshots put back and the eight branches. M8 changed nothing in how a machine runs. The new crate calls what M7 built.

## 17. Other hosts

An orchestrator needs nothing that only the box has: threads, and M7's snapshots and branches. What differs on another host is the third seed. Seeded preemption takes a stop at an exact count of the guest's work (M5). A host that cannot make one has campaigns whose runs differ in two seeds, and those two did not move the planted race at all (section 16). A campaign runs there, is the same campaign twice, and finds nothing in this guest.

The rig was run three ways on the box, on the final code, one after the other:

| Host | What ran |
|---|---|
| The rig, emulated: an AMD CPU in QEMU, Linux 6.18 with both parts of the patch. `step: no`, `work: none`, `stops: exits` | 79 tests under KVM and 207 checks of the command pass. Of M8's: the six tests of the commands, and as checks a campaign of nine runs of `hello` from its boot, the recipe of one of its runs replayed, the two refusals, and a campaign on the planted program with no seed switching its threads: nine runs from the root where the guest's set-up is complete, none failed, and the same report twice |
| The rig with stock KVM (`RIG_KERNEL=stock`). `counter: host` | 79 tests and 149 checks pass. Of M8's: the six tests, the campaign on `hello` with its recipe, the refusals. The campaign on the planted program is left out: a kernel there reads the host's counter, and no two runs of it are the same run |
| The rig on the box's own CPU (`RIG_KERNEL=host RIG_ACCEL=kvm`): Ubuntu's 7.0.0-48 kernel in a virtual machine, with the patched modules. `step: yes`, `work: none`, `stops: exits` | 79 tests and 210 checks pass, on Intel's side of KVM. Of M8's the same as in the first row |
| A Mac | Not tried. The lint passes for its target, and the 23 tests on toy machines need no KVM |

The three runs took 26, 6 and 2 minutes, the first of them while the box was busy with other campaigns.

**The rig's machine has one CPU.** "The same campaign on one CPU and on all of them" compares two campaigns with one worker each there. What the rig shows is that a campaign on real KVM is the same twice, on AMD's side and on Intel's, with events at exits. That one seed is one campaign on eight workers is shown on the box alone.

**One test file was taken out of the rig, and it was the rig that said so.** The orchestrator's tests on toy machines run campaigns with eight busy worker threads. On the rig's one emulated CPU the first of the nine took some three minutes. They have no KVM in them, which is what the rig is for, so the rig runs the crate's tests on real machines only. A host with one slow CPU is a host too: a campaign there is not wrong, and it is not what the worker threads were made for.

**A machine that does not count its guest's work says 0 for it at every place:** `w=0` in a report, as on the box with `--clock exits`. A run "for an amount of work" goes to the guest's end there, and the test of that goal expects one or the other.

## 18. Decisions made while building

- **The orchestrator lives in the monitor's process, and its commands are a type.** No socket and no wire format. A socket is the encoding of that one type, for the day a second client exists.
- **A campaign is planned in generations, and takes its results in the plan's order.** The other way to be deterministic on eight cores is to make every decision a function of a run's number alone, with no barrier between generations. It keeps the cores busier and is harder to get right. The barrier costs something (section 15), and was the first thing that worked.
- **A run's length is the guest's.** A campaign gives a run its goal and its limit when it starts it, in the guest's time and the guest's words, and sends nothing while it runs.
- **The worker reads what the guest says.** The goal `News` carries the campaign's list of known things to the worker. The campaign does not sit between the guest and every line it writes.
- **What is new is the lines of the log and the assertions, with their time taken off.** Nothing else of what the monitor knows about a run: not its exits, not its state hashes. Those are different in nearly every run, and a search that keeps every run keeps none.
- **The tree keeps the earliest place for each thing,** with a margin of an eighth. Not in the plan. Without it the toy's planted bug was found in 21 to 34 of 40 campaigns by every weight that was tried, and with it in 38 to 40.
- **A node weighs by its depth and by how often it was tried,** and not by what its runs found. Section 16 has the measurements.
- **No node after a failed assertion.** A run can say new things after its assertion failed, and the first version made nodes of those places. Every run that began at one had failed before it began, and with `--keep-going` they were more than half of a campaign's runs.
- **A recipe names a place by its count of exits and checks it by all four numbers.** A count of exits is a burst boundary. The time and the work there are what would differ first if the replay were another run.
- **A replay gives one machine its seeds in place.** It could have rebuilt the tree: snapshot, seal, branch. In place it is one machine with one record from the boot, which is what a person wants to look at, and it tests M7's claim that the two are the same.
- **A campaign's runs keep nothing along the way.** No trace, no state hashes between bursts, and no read of all of memory at the end. One state hash at the end is what a run is known by. A replay keeps everything. Section 15 has what that saved.
- **A snapshot is sealed when it becomes a node,** on the first worker, while the results are taken. A run's candidates that lose to an earlier run of the same generation are never sealed.
- **The toy is part of the crate,** not of its tests. The example that measures search rules uses it, and so can anything that wants to try a rule in seconds.
- **The leak is an option of the command,** as before. The fault of the recipes is an edit of a file, made by the script.

## 19. What M8 does not do

- **No faults.** A search varies three seeds: what the guest takes for random, how long its devices take, where its threads are switched. That finds races and bugs of timing, and not a lost write or a dead node. M9.
- **No shrinking.** A recipe is the whole way to a failure, every preemption point of every step. Which few of them matter is not asked.
- **It does not steer by the guest's code.** No coverage. A program that logs nothing on its way to a failure is searched by seeds from the root.
- **A campaign does not outlive its process.** The tree is in memory. What stays is the report and the recipes, and a campaign cannot be taken up again where it stopped.
- **Every run is a branch.** M7's restore in place, half a millisecond, is not used by the search: a worker makes a new machine for each run and lets it go at the end. The plan's question "sealed or in place" was answered with "sealed", because that was simpler, and section 15 says what it costs.
- **The fingerprint of a run does not cover a disk.** No guest of this milestone has one.
- **A flat guest's campaign finds nothing,** and a campaign on a host that cannot stop a guest at a count has two seeds that do something, not three (section 17).
- **No socket, no second client, no report for people beyond the text file.**

> **Note, 2026-12-09 (M9).** Three lines of this list are no longer so. Faults are M9. A worker uses one machine for run after run. And the fingerprint of a run did cover a disk when this was written: a disk is a piece of the machine's state, and its piece is a hash over every write it was sent, though not over its content. M9 has a test of that. [M9's write-up](m9-faults.md), section 20.

## 20. Things to try

- **The fixed cost of a run** (section 15). It is the first thing in the way of more runs a minute, and most of it is in the host's kernel.
- **Runs in place.** A worker that keeps a machine at a node and puts the node's snapshot back for each run, in place of a branch and a teardown each time.
- **No barrier between generations.** Results taken in the plan's order as they become ready, so that no worker waits for the slowest run of 32.
- **Schedules with a guarantee.** The points of preemption are drawn evenly over the guest's work. Burckhardt's scheduler (the milestone's reading) picks a few change points and gives a bound on the chance to hit a bug of a given depth. A node is also a hint: more points right after it.
- **Shrinking,** from the recipe: fewer points, earlier end, the same verdict.
- **A second kind of news.** The guest's coverage, if what it logs turns out too coarse on a real program. Redis is the next guest to try, with its disk in the fingerprint.
- **A campaign that can be taken up again:** the report has every run's node and seeds, which is the plan.
