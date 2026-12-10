# M9: faults

Written 2026-12-09. What milestone M9 built, how it works, and what running it showed. Section 18 goes through the milestone's six checks one by one, section 19 is about InfinityDB, and section 20 closes what M8 left open.

## 1. What M9 is

The monitor breaks things on purpose. A fault is a line of text with a time of the guest's clock in it. A list of such lines is part of a run's input, next to its seeds, and each fault begins at the same instruction in every run. There are fourteen kinds: five things a network does to frames, three things a disk does to requests, a clock that runs at another rate or jumps, a node of the test that is killed and started again, paused, or held to a limit of memory, and the power.

The power cut is what the milestone is for. The machine's memory is gone. Each disk keeps what it was told to make durable, and of the rest what a seed draws, one write perhaps torn. Then the guest boots again, on the same clock, and the run goes on: one run with two boots in it.

M8 ended with a search that could vary three things about a run and break nothing. On the reference box a campaign with one power cut in each run found a toy database that acknowledges a write before the write is durable, in its run 4, and the run's recipe replayed twenty times of twenty. The same database without the bug lost nothing in ten thousand such runs. A probe in the guest read a block torn where the monitor had torn it. One schedule with a fault of every kind gave the same run 104 times of 104, on eight cores at once. And InfinityDB, a database written elsewhere, ran two thousand runs under power cuts and kills and lost nothing.

What running it showed that nobody had planned for:

- **Choosing faults by search came nearly for nothing.** The plan left it to a later orchestrator. A schedule is a draw from a seed, and M8's search hands out seeds, so a run got a fourth one (section 12).
- **The disk had nothing to lose.** M6's disk took a write at once. Before a power cut could mean anything it needed a cache, a flush that counts when it is answered, and a bound (section 4).
- **A test of durability needs a memory outside the machine.** The client that was promised a write loses its own memory in the cut. The monitor keeps a few bytes for it (section 11).
- **The date had to follow the clock,** or a second boot begins at the same second as the first (section 6).
- **A power cut costs a boot, and that is most of such a run:** 1,365 runs a minute against 3,135 for the toy database. For InfinityDB 623 against 2,805, because its second boot does 1.1 billion instructions where its whole first run does 173 million (sections 17 and 19).
- **A budget of the guest's time and a jump of its clock do not go together** (section 9).
- **A write that fails ends the file system before it reaches the program.** With every kind of fault on, 19 runs of 100 did not end, and all 19 for one reason: a write to the file system's disk failed, and ext4 aborted its journal and went read-only (section 18).
- **M8's own check had gone soft, and was green.** With this milestone's guest the campaigns it compares had trees of one node. That was found by reading its output, and no check had failed (section 20).
- **A worker that keeps its machine does nearly five empty runs where it did one:** 5.9 ms each where M8 measured 27.5, and eight workers do 7.4 times one where they did 4.9 (section 20).

Seven things were built:

- **The schedule** (sections 2 and 3): a fault as a line, fourteen kinds, each an event on the board at a time of the guest's clock, and a journal of what was broken.
- **The disk's cache and the power cut** (sections 4 to 6): what is durable, what a cut leaves, and the machine put back to before its first instruction with the clock going on.
- **The faults of the network, of a disk and of the clock** (sections 7 to 9).
- **Orders to the guest's agent** (section 10): kill, pause and a limit on memory. And **what outlasts a cut** (section 11).
- **The fourth seed** (section 12): a campaign draws a schedule for each run, and a recipe replays it.
- **Guests in which things break** (section 13): a toy database with and without a bug, probes, and InfinityDB.
- **Options for five commands, a script, a planted leak and a planted fault** (sections 14 to 16).

Section 20 goes through what M8 left open: what was closed with this milestone, and what is still open.

## 2. A fault is a line, and a schedule is input

A fault is one line of text: a moment of the guest's time, and what breaks then.

    at 120ms power cut
    at 50ms net drop 10% for 200ms
    at 80ms net partition 0,1 for 300ms
    at 90ms disk 0 errors 5% for 50ms
    at 100ms clock jump 10s
    at 110ms kill 0

A list of such lines is a **schedule**. It is part of a run's input, next to its seeds: the same guest with the same seeds and the same schedule is the same run. `detvm_core::faults` is the list, its text, and the way to draw one from a seed (section 12). It reads a line and writes it back as the same fault, and says what is wrong with a line that is none.

**A fault happens at a time of the guest's clock,** and never when the monitor gets to it. The board keeps each fault as an event in its queue, like a timer's tick: one event where it begins, and for a fault that lasts one more where it ends. The run loop aims at the work the next event is due at (M5), so on a host that stops a guest at an exact count, a fault begins at one exact instruction, the same one in every run. The clock moves in steps, a microsecond for an exit, so the fault of `at 5ms` begins at the first moment the clock reads five milliseconds or more: `t=5000972` in one run on the box, and in every run of that guest.

**The board writes down what it broke.** A journal named "what the monitor broke" gets a line when a fault begins, one when it ends, and one for each disk at a power cut:

    t=80000000 net drop 20% for 40ms
    t=120000000 over: net drop 20% for 40ms
    t=1400000000 power cut for 10ms
    t=1400000000 disk 0: 2 writes were not durable: 0 kept, 2 lost

`detvm boot` prints it at the end, a twin check compares it like every other journal, and a recipe's replay prints it, because a recipe holds the seed that drew a fault and not the fault.

**A board with no fault planted pays nothing for faults.** It has no piece of state for them, the switch and the disks draw nothing from their rows of fates, and the agent does not ask for orders. A run without a schedule is the run it would have been without this milestone's code in the monitor. (It is not M8's run to the bit: the guest's kernel and its agent were built again, see section 10.)

## 3. Where each fault is carried out

Fourteen kinds. None of them needs anything from the guest's kernel, and three need the agent.

| Kind | Line | Where | What it does |
|---|---|---|---|
| `power-cut` | `power cut [for TIME]` | The board, the run loop, and whoever owns the machine | Sections 4 to 6 |
| `net-drop` | `net drop N% for TIME` | The switch | N of 100 copies of frames are lost |
| `net-duplicate` | `net duplicate N% for TIME` | The switch | N of 100 are sent on twice |
| `net-reorder` | `net reorder N% for TIME` | The switch | N of 100 are held back, and later ones pass them |
| `net-delay` | `net delay TIME for TIME` | The switch | Every copy takes that much longer |
| `net-partition` | `net partition 0,2 for TIME` | The switch | Nothing passes between the cards named and the others |
| `disk-errors` | `disk K errors N% for TIME` | The block device | N of 100 reads and writes fail |
| `disk-slow` | `disk K slow N for TIME` | The block device | Each request takes N times as long |
| `disk-full` | `disk K full for TIME` | The block device | Every write fails. Reads go on |
| `clock-rate` | `clock rate A/B for TIME` | The clock, through the run loop | The clock runs A nanoseconds for every B |
| `clock-jump` | `clock jump TIME` | The clock, through the run loop | The clock jumps forward |
| `kill` | `kill N` | The agent in the guest | Node N's processes are killed, and the node is started again |
| `pause` | `pause N for TIME` | The agent | They are stopped, and go on |
| `memory` | `memory N SIZE` | The agent | A limit on the memory they may hold |

A second fault of a kind takes the place of the first while both are on. The end of either turns the kind off.

## 4. The disk's cache

M6's disk had nothing to lose: a write was on it at once. A real drive keeps writes in a cache that needs power, and so does this one now.

**A write is in the cache first.** It can be read back at once. It is **durable**, sure to be there after a power cut, only when the disk has been told to make it so and has said that it did: a flush, which a kernel sends for `fsync`. The disk keeps a list of the writes that are not durable yet, oldest first, each with what its blocks held before it.

**A flush makes durable what was written before it, at the moment its answer is delivered.** Not when it is asked for: a disk request has a latency that the seed draws (M6), and until the answer is out the guest has been told nothing. A power cut between the flush's request and its answer finds those writes still in the cache.

**The cache holds 8 MiB.** A write that does not fit pushes the oldest ones out, which makes them durable. A real drive writes its cache out when it fills, asked or not.

**The disk's piece of the state hash is a hash over its history:** every write with where it went and what it held, every flush, every power cut with the fate of each write. Two runs that sent a disk the same things in the same order have the same piece, and one other byte is another piece. Section 20 comes back to this.

## 5. The power cut

When a power cut's time comes, the board says that its power is lost. The run loop sees that after the events of that moment, stops, and gives `Stop::PowerCut` to whoever owns the machine. The trace gets an event of the kind `power-cut`. A machine without power runs nothing: asked to go on, the run loop gives the same stop again.

Then every write in each disk's cache gets its **fate**:

- **One number decides how the cut goes for the cache as a whole.** One time in four nothing of it survives. One time in four all of it does. Otherwise each write survives or not by a number of its own, so any subset can be what is left.
- **The write the disk was working on is on its own.** That is the oldest request without an answer, when it is a write. It is lost, kept whole, or **torn**: its first sectors are on the disk and the rest is what was there before. Each of the three is as likely as the others. A write of one sector cannot be torn.
- **What was durable is there.** The model cannot lose it. It also cannot come back with a byte that nobody wrote: what is on the disk afterwards is the durable content with the kept writes on top, in the order they were made.

That is what a disk's contract allows and no more: a drive may have written any of what it was not asked to make durable, in any order, and a write of several sectors is not one step. The plan's first risk was a model that reports bugs no real disk can cause. Check 4 is the guard, and section 18 has its number.

The fates come from a row of numbers of the disk's own, drawn from the seed of the devices' timing. Another `--seed` or `--device-seed` with the same schedule is another set of fates.

## 6. A power cut is a boot

What comes after the cut is put together from two machines.

**A cold snapshot.** Before a guest that can lose its power runs its first instruction, the monitor takes a snapshot of it (M7). That costs one snapshot per guest, and a campaign's branches share the one of the first machine.

**The power cycle** (`Snapshots::power_cycle` in `detvm-snap`, `PcBoard::power_cycle` on the board):

| Part | After the cut |
|---|---|
| CPU and memory | The cold snapshot's. The guest begins again at its first instruction, and its work W is counted from zero again |
| Each disk | What section 5 left |
| Every device | What it is at power-on: interrupt controller, timer, the serial port's registers, the cards, the entropy device. A tick, a disk's answer or a frame that was on its way is gone |
| The clock | Goes on. It reads what it read when the power went, and the time the power stays off more (10 ms unless the line says) |
| The date | Follows the clock: the board's date chip reads 2026-01-01 and the guest's time. Before M9 it read a fixed date, and a second boot would have been at the same second as the first |
| Outside the machine | Goes on: the console's text, the journals, the trace, the generators at the places they have got to, the switch's table, what the guest left with the monitor (section 11), the faults that are on and those still to come |

So a run with a power cut is one run with two boots in it. Its trace and its state hashes run through the cut, and a twin check compares all of it. The exits are counted on. W is not: after a cut it is the second boot's.

Three callers go through a cut, and all use the same call: `record_through_power_cuts` for `boot` and `twin`, the campaign's machines in `detvm-explore`, and the sessions of `rewind` and `branch`. A snapshot from before a cut can be put back after it, and the machine then loses its power a second time at the same instruction.

**What it costs** is a boot: the kernel starts again and replays its journal. That is the point of a power cut, and no snapshot can stand in for it.

## 7. The network's faults

They are in the switch (`detvm-net`), where M6 decided when each copy of a frame arrives. While a fault is on, each copy meets its fate on the way in:

- **Partition.** The cards are on two sides, and no copy crosses.
- **Drop.** A share of the copies is lost. A lost copy gets no number and no arrival time. The journal of the switch says where it went.
- **Duplicate.** A share is sent on twice, and the second copy takes its own time.
- **Delay.** Every copy takes a fixed time longer.
- **Reorder.** A share is held back, by up to a millisecond, and is left out of M6's rule that frames on one path arrive in the order they were sent. A millisecond is longer than any frame is on its way, so a copy that is held back can be passed by several.

Which copies, a row of numbers of the switch's own decides, drawn from the run's seed. Nothing draws from it while no fault is on.

## 8. A disk's faults

They are in the block device. A request that fails comes back with virtio's verdict for an error, after its latency, and the disk's content is left alone: a failed write wrote nothing. `errors` fails a share of the reads and writes, `full` fails every write, and `slow` multiplies each request's latency. A flush is never failed. The guest's kernel sees an I/O error and passes it to the program: `EIO` from a `write` on a file opened past the kernel's cache.

## 9. The clock's faults

The board hands them to the run loop as orders, and the run loop gives them to the clock, the one place that knows how time follows work (M4).

- **`clock rate A/B`** changes what the guest's work is worth: with `8/1` the same instructions take eight times as much of the guest's time. The guest's timers come sooner in its own work. When the fault ends, the rate is one to one again.
- **`clock jump TIME`** moves the clock on at once. Timers that were due in between are due now.

**A jump is not time a campaign's run has spent.** A run has a budget of the guest's time. A menu may draw a jump of more than an hour, and counted against the budget that would end every such run as "did not end within its budget". So a machine says how far faults have made its clock jump, and the worker leaves that out.

One guest kernel has one clock. A clock that differs between nodes is not possible here, as the plan said.

## 10. Orders to the agent: kill, pause, memory

M8 moved "commands to the agent in a running guest" here, and this is them. The guest's first program is the agent (M6), which starts each node of a plan in namespaces of its own.

**The guest asks.** The DST port (M6) has a new command, `ORDERS`: the answer is the next order that is due, or nothing. The monitor cannot push into a guest at an instruction of its own choosing without that being an interrupt, and an order has no need to be one. So the agent asks, every millisecond of the guest's time while it waits for the test. When a fault's time comes, the board queues the order, and the next question takes it.

**Only when orders can come.** Asking takes the guest's time, so a run with no such fault must not do it. The monitor adds the word `detvm.orders=1` to the kernel's command line when the schedule or the menu has a `kill`, a `pause` or a `memory`, and without the word the agent sleeps in the kernel until a child ends, as before.

| Order | What the agent does |
|---|---|
| `kill N` | `SIGKILL` to every process of node N at once. Then it waits until they are gone and the node's network card is back in the agent's hands, and starts the node's program again. The kernel goes on, so what the node had written to a file is still written: this is not a power cut |
| `pause N`, `resume N` | `SIGSTOP` and `SIGCONT` to the node's processes |
| `memory N BYTES` | Writes the limit to `memory.max` of the node's control group |

A test is never killed, stopped or limited: it is what the run is for.

**For the memory limit the guest kernel was built again,** with `CONFIG_CGROUPS` and `CONFIG_MEMCG`. Each node is in a control group of its own from its start. A node that needs more than its limit is ended by the kernel, and the agent says so: `node hog ended early, with exit code 137: the kernel ended it, its memory was at the limit`.

## 11. What outlasts a power cut

A test of durability has to remember, across the cut, what it was promised. In the world a test stands for, the client is another machine. Here it is a process in the same guest, and the cut takes its memory with everything else.

**The monitor is the client's notebook.** Three more commands of the DST port:

| Command | |
|---|---|
| `KEEP` | Leaves up to 56 bytes with the monitor, in one of 16 slots |
| `KEPT` | Asks for a slot back |
| `BOOTS` | How many power cuts there have been |

What is kept is outside the machine, so a power cut does not touch it. It is in the state hash and in every snapshot. A successful `KEEP` leaves no line in the journal of what the guest said: the toy client keeps a number after every write, and a campaign takes every new line for news (M8).

**A plan runs once per boot.** After a cut the kernel boots, and the agent runs the same plan from its first line with the same `{seed}`, which it keeps in a slot of its own, and with `{boot}` one higher.

**A node gets its disk mounted only when the disk holds a file system.** A bare disk is left alone, and a program opens it by name. Two probes of section 13 need a disk with no file system between them and the block device.

## 12. Faults in a campaign: the fourth seed

M8's run had three seeds: what the guest takes for random, how long its devices take, where its threads are switched. With `--fault-kinds` a run has a **fourth: what breaks.**

**A menu** says what may be drawn: the kinds, the most faults in a run, a window of the guest's time, and how many cards, disks and nodes the machine has. From a seed and the time a run begins at, the menu draws a schedule:

| | |
|---|---|
| How many | 1 to `--faults-most` (default 3) |
| When | Within the window, from where the run begins (`--fault-window-ms`, default the run's budget) |
| How long, for a fault that lasts | From a sixteenth of the window to nine sixteenths |
| Network shares | 5 to 50 of 100. A delay of 0.1 to 10 ms. Any way to put the cards on two sides |
| Disk | Errors for 5 to 20 of 100 requests. 2 to 50 times as slow |
| Clock | Half, twice, an eighth or eight times the rate. A jump of 1 ms to 70 minutes, each power of two as likely as any other |
| Memory | A limit of 4 to 64 MiB |

**The faults of a run are planted when its machine is made:** a branch of a node, or a machine put back to one, gets what its fourth seed draws, from the node's time on. Faults that the node's own run had still to come stay in it.

**The recipe needs nothing new but the seed.** It has four seeds for each step where it had three, and the menu's four options among the machine's. A replay draws the same faults from them.

**A campaign without `--fault-kinds` draws no fourth seed.** Its plan is drawn as in M8, and its report and its recipes have three seeds for a run, as they had. The command's checks of M8 run on such recipes.

**Choosing faults by search** was in the plan's list of what M9 does not do. It came nearly for nothing: a schedule is a draw from a seed, and M8's search already hands out seeds and keeps the places where a guest said something new.

## 13. The guests

One new crate of guest programs, `guest/faulty`, with one binary and eight plans.

**The toy database.** A server keeps numbered writes in one file, sixteen bytes each. `PUT n` appends write `n` and answers `OK n`. `LAST` answers with the number of the last write the file holds. When it starts, it keeps the records at the file's beginning that are whole and in order, and cuts off what follows: a record that a power cut left half written.

Its promise is every database's: a write that was acknowledged is still there, whatever happens next. A file's bytes are safe only after `fsync`, so the order of two lines decides whether the promise holds:

- `--sync before`: write, `fsync`, then answer. This server keeps its promise.
- `--sync after`: write, answer, then `fsync`. **This one is the bug.** Between the answer and the end of the `fsync`, the client has an acknowledgement for bytes that are in the kernel's memory or in the disk's cache and nowhere else. Nothing but a power cut in that window shows the difference: the two servers answer the same to every request, and the buggy one is a little faster.

**The client** sends `PUT 1`, `PUT 2` and so on, and keeps the number of each acknowledged write with the monitor. Whenever it connects, the first time and after every loss of the connection or the power, it asks `LAST` and asserts the promise: `every write the server acknowledged is in its file`. Then it goes on from where the file ends, until the file holds all the writes.

**Probes,** which say on the console what they saw:

| Plan | What it does | What it shows |
|---|---|---|
| `net` | One node sends numbered datagrams, another sends each back | How many were answered, answered twice, answered out of order, and the slowest |
| `disk` | Writes, reads and flushes past the kernel's cache, on a bare disk | How many failed, whether a read gave other bytes than were written, the slowest write |
| `torn` | Writes one block of 64 sectors over and over, each time whole and with the next number. In the boot after a power cut it reads the block | Whether the block is one write, or the first sectors of one on top of another |
| `clock` | Times the same computation again and again by the guest's clock | A clock that runs fast or jumps makes the computation look slow |
| `memory` | A node holds 24 MiB and keeps writing to it | Under a limit of 8 MiB the kernel ends it |
| `all` | The toy database on a machine with three cards and two disks, and around it the probes | Every kind of fault in one run |
| `panic` | Tells the kernel to panic when it is out of memory, then holds more than the machine has | Section 20 |

**InfinityDB** is `guest/infinity`: a script that builds its server from a checkout as one static file, and a plan. Section 19.

## 14. The commands

No new command. `boot`, `twin`, `rewind`, `branch` and `explore` take faults:

    detvm boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --disk guest/out/disk.img --net 2 \
        --append "detvm.plan=toy detvm.sync=after" --fault "at 222ms power cut"

    detvm explore --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --disk guest/out/disk.img --net 2 \
        --append "detvm.plan=toy detvm.sync=after" --fault-kinds power-cut --faults-most 1 \
        --fault-window-ms 400 --out /tmp/campaign

| Option | Default | |
|---|---|---|
| `--fault LINE` | | One fault. Can be given more than once |
| `--faults FILE` | | A file with a fault on each line. Empty lines and what follows a `#` are left out |
| `--fault-kinds LIST` | | For `explore`: the kinds a run's fourth seed draws from, or `all` |
| `--faults-most N` | 3 | At most so many in a run, and at least one |
| `--fault-window-ms N` | the budget | Each begins within so much of the guest's time from where the run begins |
| `--fault-nodes N` | 1 | `kill`, `pause` and `memory` are for nodes 0 to N-1 |
| `--leak fault-host-time` | off | The planted leak |

What cannot happen is refused before anything runs, with exit status 2: a line that is no fault, a fault of the network on a machine with no card, a fault of a disk the machine does not have, a fault for a flat guest, a power cut together with `--leak host-time` or `--dirty-every-ms`.

A run's record has a line `faults:` with the schedule, and `detvm replay` of a recorded run plants it again. `detvm boot` prints at the end how many requests each disk failed, what the switch lost, doubled and held back, and the journal of what the monitor broke.

## 15. The planted leak and the planted faults

**The leak: `--leak fault-host-time`.** Every planted fault begins late by a number read from the host's clock. That is the mistake this milestone invites: a fault that happens "when the monitor gets to it". Two runs then part at their first state hash, in the pieces `event queue` and `faults`.

**The planted fault of a recipe: another fourth seed.** As in M8, one number of a recipe is changed, here the seed that draws the last stretch's faults. The power then goes at another moment, and the replay has to say `DIFFERENT`.

**The guest that proves the check can fail** is the toy server with `--sync after`. Check 3 is that the power cut finds it, and check 4 that it finds nothing in the same server with the two lines the other way round. For InfinityDB the same is done with a setting of its own (section 19).

**`--leak stale-machine`** is M8's, for the machines that are now used again (section 20).

Along the way the tests were tried against faults put in by hand and taken out again: a flush that makes writes durable when it is asked for and not when it is answered, a power cycle that keeps the timer chip, a power cycle that forgets the faults still to come, and a fourth seed that is drawn but not planted. Each turned a test or a check red.

## 16. Where the code is

| Crate | What M9 put there |
|---|---|
| `detvm-core` | `faults.rs` (new): a fault, a schedule, their text, the menu. `Stop::PowerCut`, and the run loop's handling of a board without power and of orders for the clock. `Seeds` has a fourth seed. `Clock::obey` |
| `detvm-devices` | `disk.rs`: the cache, durability, the fates of a power cut. `virtio/block.rs`: a flush that counts when it is answered, the three disk faults, the row of fates. `board.rs`: the faults as events, the journal, the power cycle. `dst.rs`: `ORDERS`, `KEEP`, `KEPT`, `BOOTS`. `rtc.rs`: a date that follows the clock |
| `detvm-net` | The five faults of the switch, and its row of fates |
| `detvm-snap` | A snapshot with faults planted in it as a value, `Snapshots::power_cycle`, `record_through_power_cuts`, a branch with faults of its own |
| `detvm-explore` | The fourth seed in a plan, a report and a recipe. A campaign's machine goes through power cuts. A run's budget leaves clock jumps out. A worker keeps the machine of a closed run for the next one (section 20) |
| `guest/dst`, `guest/agent` | The four commands for programs. The agent's orders, control groups, a plan once per boot, `{boot}`, a bare disk left alone |
| `guest/faulty` (new) | The toy database, the client for a database that speaks the Redis protocol, the probes, the plans |
| `guest/infinity` (new) | The build script and the plan for InfinityDB |
| `guest/kernel` | Control groups in the guest kernel's configuration |
| `bins/detvm` | The options, the record's lines, the report, the two leaks |
| `scripts/faults.sh` (new) | The milestone's six checks. `cli-checks.sh`, `explore.sh` and `test-kvm.sh` have parts for M9 |

The crates that decide what a guest sees still cannot read the host's clock. A fault's time is the guest's, the fates are a seed's, and the times in this document are taken by the command, around the run.

## 17. What it costs

All of this is on the reference box with nothing else running, on its eight fast cores, with the final code. The guests have 128 MiB of memory, two network cards and a disk.

**One run of the toy test,** 200 writes with an `fsync` each, on one core:

| | Exits | The guest's time | Real time |
|---|---|---|---|
| Nothing broken | 45,589 | 0.414 s | 0.42 s |
| A power cut at 200 ms | 69,417 | 0.515 s | 0.58 s |
| Orders can come, and none does | 46,090 | 0.418 s | 0.40 s |

**A power cut is a boot.** The second line has a kernel's boot more in it, the file system's recovery, and the part of the test that the cut interrupted: 24,000 exits and 0.16 s.

**Asking for orders costs a hundredth.** The agent asks every millisecond while the test runs: 500 exits and 4 ms of the guest's time in a test of 360 ms. A run that can have no order does not ask.

**Campaigns,** each run a branch of the snapshot where the guest's set-up is complete, eight workers:

| Guest | What is drawn for each run | Runs a minute |
|---|---|---|
| The toy database | Nothing | 3,135 |
| | One power cut | 1,365 |
| | One kill of the server | 2,646 |
| | One or two of drop, delay, duplicate, reorder | 2,997 |
| InfinityDB | Nothing | 2,805 |
| | One power cut | 623 |
| | One or two of power cut and kill (check 6) | 552 |

A run of the toy test takes 153 ms of a worker's time with nothing broken and 352 ms with a power cut. The 0.2 s between them is the boot. Check 4's ten thousand runs took 7 min 19 s. M8 guessed two minutes for them, from a test that was shorter and from runs that did not boot.

For InfinityDB a power cut costs three times that, 0.6 s of a worker's time, and the kernel's boot is the smaller part: section 19.

**A kill costs the guest a second and the host little.** The client's next connection waits for the kernel's timer (section 18). The clock skips that second, so the campaign is nearly as fast, and "61 s of the guest's time for one of ours" says nothing about work, as M8 found for preemption.

**The cold snapshot** is taken once for a guest, before its first instruction, and every branch of a campaign shares it.

## 18. What running it showed

On the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-48 with both parts of the detvm patch in its KVM modules, guest kernel 6.18.66, built again for this milestone with control groups. The box has not been rebooted since 2026-12-07, so that day's E1 and E2 stand. `scripts/test-kvm.sh` passes on the final code: 540 tests, 86 of them under KVM, 351 checks of the command, the same 351 again on other cores with every CPU busy, twenty seeds of preemption, ten seeds of the Redis workload under load, the snapshot script with three seeds, M8's script with three campaign seeds, and M9's script at a small size. The lint is clean for four targets, and `cargo doc` builds without a warning.

The milestone's run is `scripts/faults.sh target/release/detvm guest/out`, made on 2026-12-09 with the final code and the final scripts on the quiet box: 23 minutes. It was made twice on the final code, before and after the script's last correction. Every count in this section was the same both times but one, the number of the run that found the bug, which the script had wrong the first time (below).

| Check | Result |
|---|---|
| 1. Every fault kind has a test that shows it happened: a dropped packet never reaches the other node, a failed write returns an error in the guest | **Yes, all fourteen,** each seen from inside the guest by a probe, in a run with the one fault next to a run with nothing broken. The table below has what each probe said |
| 2. Same seed and schedule give an identical run, 100 of 100, with every fault kind on | **Yes, 104 of 104.** One schedule of fourteen faults, one of each kind, on a machine with three nodes and two disks, preempted by seed as well: thirteen runs on each of the eight fast cores, all at once. Every run is the first one: 1,249 state hashes each, the trace, the console, the journals, both disks, all of memory. Then campaigns that draw their faults: three campaign seeds, a hundred runs each with up to four faults of any kind, wrote the same report on eight cores and on one |
| 3. The power cut finds the bug. The server that acknowledges before `fsync` loses an acknowledged write under some seed, and that seed reproduces it 20 times out of 20 | **Yes.** A campaign with one power cut in each run, drawn from the run's fourth seed, found it in its run 4: `every write the server acknowledged is in its file` did not hold. Run 0 has no fault, so that is the fourth run that drew a power cut. Eleven of the 32 that drew one lost a write. The recipe of run 4 replayed 20 of 20 times from the boot, on one core after another, and in each the client says the same: `the server acknowledged write 8, and its file ends at write 7` |
| 4. The power cut does not invent bugs. The server that syncs first loses nothing over 10,000 seeds | **Yes: 0 of 10,000.** The same campaign against the server with its two lines the other way round. No run lost a write, and none failed in any other way |
| 5. A torn write is seen by the guest as a partly written block, and a test shows it | **Yes, in 11 of 40 runs,** and in each the guest read the tear the monitor made: the same write, after the same number of sectors. In the other 29 the block was one whole write. In none was it anything else |
| 6. InfinityDB runs as a guest under a schedule of kills and power cuts, with its own durability check. Results are written down, whatever they are | **It runs, and it lost nothing: 0 of 2,000 runs failed.** Section 19 |

**The planted leak was seen:** with `--leak fault-host-time` two runs of check 2's schedule differ at their first state hash, in the pieces `event queue` and `faults`. **The planted fault was seen:** the recipe of check 3 with another fourth seed does not replay as the run.

**Check 1, kind by kind.** Each line is what a probe printed in the guest. The network's faults were on for 200 ms of a probe that sends 800 datagrams, the partition for 100 ms. The disk's were on for 100 or 200 ms of 300 writes and 300 reads.

| Kind | Nothing broken | With the fault |
|---|---|---|
| `net drop 30%` | 800 of 800 datagrams answered | 578 answered |
| `net duplicate 30%` | none answered twice | 222 answered twice |
| `net reorder 30%` | no answer out of order | 194 answers came after the answer to a later datagram |
| `net delay 5ms` | the slowest answer after 450 µs | after 10,437 µs: 5 ms more each way |
| `net partition 0` | 800 answered | 592 answered |
| `disk 1 errors 20%` | no write and no read failed | 15 writes and 12 reads failed |
| `disk 1 slow 20` | the slowest write 145 µs | 2,013 µs |
| `disk 1 full` | no write failed | 25 writes failed, and no read |
| `clock rate 8/1` | one computation takes 226 µs of the guest's clock | 1,882 µs while the clock ran eight times as fast |
| `clock jump 10s` | the clock moves 300 ms while the probe runs for 300 | it moves 10,101 ms |
| `kill 0` | the client needs one connection | the agent killed the server and started it again, and the client needed two |
| `pause 0 for 80ms` | the slowest answer after 2,575 µs | after 81,253 µs |
| `power cut` | the client ends in boot 0 | the kernel boots a second time, and the client ends in boot 1 with 200 of 200 writes in the file |
| `memory 0 8M` | a node holds 24 MiB to the end | the kernel ends it when its limit becomes 8 MiB |

The run with the power cut ends with exit code 0: the file system replays its journal in the second boot, the server that syncs first has lost nothing, and the client goes on from where the file ends.

**What the bug looks like.** The replay of check 3's recipe prints when the power went and what the disk made of it, and the guest's console has the client's line:

    detvm: what the monitor broke in this run:
    detvm:   t=76002987 power cut for 10ms
    detvm:   t=76002987 disk 0: 2 writes were not durable: 2 kept, 0 lost
    FAULTY: the server acknowledged write 8, and its file ends at write 7 (boot 1, connection 1)

The power went 76 ms into the run. The disk kept both writes that it held and had not been told to keep, and write 8 is gone all the same: the server had answered for it, and its bytes were still in the kernel's memory and had not been sent to any disk. In other runs of that campaign the write was in the disk's cache, and the disk's line says that it was lost there. Either way it was acknowledged and not durable.

**The script named the wrong run at first.** It took the first recipe by the files' names, where `run-10` comes before `run-4`, and said that the campaign had found the bug in its run 10. Both runs fail, so no check was wrong, and the number was. It was found when the campaign was run by hand to check this write-up. The script now takes the recipe with the lowest number, and says how many runs failed.

**A torn block,** seed 39 of check 5. The guest: `TORN: the first 6 of 64 sectors are of write 901, and the rest of write 900`. The monitor: `256 writes were not durable: 255 kept, 0 lost, write 900 torn after 6 of its 64 sectors`. The probe counts its writes from 1 and the monitor counts a disk's from 0, so the two name the same write. 256 is the cache at its bound: writes of 32 KiB in 8 MiB.

**What fails under every kind of fault at once** is one thing. Check 2's last campaign had 19 failing runs of 100, and its tree had 48 nodes. All 19 have the verdict `the test did not end within its budget of time`, and in all 19 the kernel's console has the reason. A write to the disk under the server's file system failed, from `disk 0 errors` or `disk 0 full`. ext4 said `Aborting journal on device vda-8` and made the file system read-only. The toy server said `the server's file could not be written, and the server gives up`, and the client waited for a server until the budget was over. The 19 recipes were replayed by hand, and each is its run. So a disk that fails under a file system shows what a program does on a file system that has stopped, and not what it does with one failed write: the file system gives up first.

**What was found on the way.**

- **A campaign's budget and a clock jump.** A run that drew a jump of the clock ended as "did not end within its budget of time" although its test had all the time it needed: the menu draws jumps of up to 70 minutes, and the budget was 8 s (section 9).
- **Two hundred new things in every run.** The toy client keeps a number with the monitor after each write, and each kept value was a line of the journal: news to a campaign, a node for each (section 11).
- **`SYN` after a kill.** After `kill 0` the client's next connection takes about a second of the guest's time: the first packet meets a node with no listener, and the kernel sends the next after its one-second timer. A test of a kill has a budget for that, or a client that tries again sooner than the kernel does.
- **The plain run can say the news first.** M8's script compares campaigns on eight cores and on one. With this milestone's guest and the first machine's seed at 0, the plain run of those campaigns had two threads in the first section itself, so no later run's first clash was news and every tree stayed at its root. The script now picks the first seed whose plain run does not say that line, and fails when no tree grows (section 20).

## 19. InfinityDB

InfinityDB is a database that is not part of this repository: Rust, the Redis protocol, one thread for each core on `io_uring`, and namespaces that are in memory or durable. `guest/infinity/build.sh <checkout>` builds its server as one static file, 4.1 MB stripped, and `guest/redis/initramfs.sh` then packs a second guest, `infinity.cpio`. The run here is of commit `2aed432e879b`, and the script builds the same file bit for bit twice (sha256 `17744db0…`).

**The guest.** One node runs `infinityd --port 6379 --cells 1 --data-dir /data/infinity --device-probe off` with its data on the node's disk. A second node runs the client, `faulty kv`, which speaks the Redis protocol: it makes a namespace with `INF.NS CREATE orders MODE durable FSYNC always`, sets two hundred keys one at a time, and keeps the number of each acknowledged write with the monitor. Whenever it finds the server again, after a kill or a power cut, it reads every acknowledged key back and asserts `every write the database acknowledged can be read back`. While the server recovers it answers `LOADING`, and the client waits.

**Its own durability check** is in its simulator, `inf-sim`, which runs the server's code in one process over a simulated disk, and whose oracle checks three promises: a write acknowledged under `always` survives any power cut, `everysec` loses at most a second, and a write that was not acknowledged may be there or not. That oracle cannot be pointed at a server on a real kernel. What runs here is the first of its promises, checked from outside: the real binary, Linux's file system and block layer, `io_uring`, and a disk that loses what it was not told to keep.

**The result: nothing lost.**

| | |
|---|---|
| One run with a kill at 120 ms and a power cut at 250 ms, three times on three cores | The same run: 823 state hashes each |
| 2,000 runs, each with one or two faults drawn from power cuts and kills of the server, within 350 ms | **0 failed.** Every acknowledged write was read back in every run |
| The same client against `FSYNC everysec`, 33 runs with one power cut each | **10 lost an acknowledged write,** as that mode says it may: the test is shorter than a second. One of them, replayed: `the server acknowledged 67 writes, and asked for write 1 it answers that there is no such key` |

The third line is there to show that the check can fail. It is no finding against the database: `everysec` promises less, and the check does not know how much less.

**Its second start is what a power cut costs.** One run with nothing broken is 46,741 exits and 173 million instructions, the kernel's boot included, and 0.39 s of the guest's time. With a power cut at 250 ms the second boot alone is 1.1 billion instructions, and the run takes 1.05 s of real time where it took 0.50. A campaign does 2,805 runs a minute with nothing broken and 623 with a power cut in each. Where a billion instructions go before the server serves again, after two hundred small writes, was not looked into: the server's recovery, or the client that asks again while it waits. The server answers `LOADING` meanwhile, and what is read from the disk is small: 183 reads, 0.8 MB, in the whole run.

**What this says and what it does not.** In two thousand runs a power cut or a kill, or both, fell at a drawn moment in the 350 ms from where the test begins, and the test takes 0.32 s. Whatever the disk's cache held at a cut was lost, kept, or kept in part. InfinityDB's log, its group commit and its recovery came through each. It is one cell, one connection and two hundred small writes of one kind. Nothing here tried its checkpoints, its truncation, a full disk, a failed write, or more than one client.

## 20. What M8 left open

M8's write-up ended with a list of what it did not do and of things to try. This is what became of each.

| M8 said | Now |
|---|---|
| A run has a fixed cost, 27.5 ms with nothing in it, and eight workers do 4.9 times one | **A worker keeps its machine.** 5.9 ms, and 7.4 times. Below |
| The guest's time is not a measure of work once preemption is seeded | A campaign's speed line says the guest's instructions too |
| The fingerprint of a run does not cover a disk | It did, by the disk's history, and there is a test of it now. Below |
| The verdict "the guest stopped before the test ended" was never seen | Seen, on a guest whose kernel panics. Below |
| Commands to the agent in a running guest do not exist | Section 10 |
| Not tried: no barrier between generations | Not tried, and less to gain: below |
| No shrinking, no coverage, a campaign does not outlive its process, no second client | Still so |
| A Mac was not tried | Still so. There was none to try it on |

**A worker keeps its machine.** In M8 every run was a new machine: a VM made from a sealed snapshot, run, and taken apart. M8 found 70% of an empty run in the host's kernel, and named making and unmaking machines as the first thing in the way of more runs a minute. Now a worker keeps the machine of a run that was closed, and the next run's snapshot is put into it in place, which is M7's restore: the pages that differ are written, and nothing else of memory is touched. One machine is kept for each worker. The run that follows is the run of a new branch, exit for exit, and a test drives both and compares the records.

The planted program again, as in M8's section 15, with seeds from the root. First with the test cut down to one round, which is the fixed cost, then whole. M8's numbers are of M8's close, and its guest: the kernel and the agent are new since, so this compares two closes and not one change.

| Workers | Runs a minute, one round: M8 | Now | Against one worker: M8 | Now | Runs a minute, 5,000 rounds: M8 | Now |
|---|---|---|---|---|---|---|
| 1 | 2,179 | 10,228 | | | 780 | 1,077 |
| 2 | 3,606 | 20,119 | 1.7 | 2.0 | | |
| 4 | 6,269 | 39,447 | 2.9 | 3.9 | | |
| 8 | 10,627 | 75,371 | 4.9 | 7.4 | 5,159 | 8,265 |

An empty run costs one worker 5.9 ms where it cost 27.5 ms. With the whole test eight workers do 7.7 times one, where they did 6.6, and 11.4 billion of the guest's instructions a second, 1.4 billion a core, where they did 7.2 and 0.9. M8's script on the final code: 8,246 runs a minute where M8 had 5,287, and with a boot for every run 2,613 where it had 1,746.

**The planted leak for it is `--leak stale-machine`:** a machine that is used again keeps its timer chip as the run before left it. Which run a machine ran before depends on which worker took what, so a leaking campaign on eight cores is another campaign than on one. Three of three were.

**The barrier between generations** was the other thing M8 said to try. The workers wait at the end of a generation for its slowest run. With the machine kept they do 7.4 of a possible 8 at the empty run, so what a barrier costs is under a tenth, and nothing was built against it.

**Speed in instructions.** `detvm explore` now ends with a line such as `10001 runs in 72.8 s on 8 cores: 8246 runs a minute, 7.23 s of the guest's time and 11360 million of its instructions for one of ours`. The instructions are left out of a campaign with power cuts: a machine that lost its power counts its work from the boot again, and the sum would be of nothing.

**The disk in the fingerprint.** M8 wrote that a run's fingerprint has no disk in it. It has: a fingerprint is a hash over each piece of the machine's state at the end, a disk is a piece, and since M6 that piece is a hash over the disk's history, every write with where it went and what it held. What it is not is a hash of the disk's content, which would mean reading all of the disk for every run. From the same image the same history is the same content, so nothing is lost by that. M9 put the flushes and the fates of a power cut into the history, and a test now builds two runs that end alike in everything but one byte sent to a disk, another place, another order, a write less, or a flush: each is another fingerprint, and the disk's piece is the only one that differs.

**A guest whose kernel gives up.** The plan `panic` tells the kernel to panic when it is out of memory and then holds more memory than the machine has. A campaign calls that run failed, `the guest stopped before the test ended: reset requested by the guest`, and its recipe replays as that run with the kernel's own words on the console: `Kernel panic - not syncing: Out of memory: system-wide panic_on_oom is enabled`. That is part 7 of `scripts/explore.sh`.

**What running M8's script again found.** Its third part compares campaigns on eight cores and on one, and preempts the guest four times as often as the others so that the trees have a few nodes. With this milestone's guest the plain first run of those campaigns had two threads in the first section itself. What a campaign takes for news is what its plain run did not say, so every tree stayed at its root, and twenty campaigns compared equal that had little in them to compare. The check was green. The script now gives the first machine the first seed whose plain run does not say that line (seed 1 at that rate of preemption, seed 0 at the other), and fails when no tree grows. On the final code: 20 of 20 the same on eight cores and on one, with trees of 2 to 5 nodes, and the same again under load. The search found the race in 20 of 20 campaigns, after 65 to 1,089 runs, 209 in the middle, in 0.7 to 5.0 s. The program with the lock: 20 campaigns of 5,000 runs, nothing reported. 20 of 20 recipes replayed under load.

## 21. Other hosts

A fault needs nothing that only the box has. What differs elsewhere is when it begins: on a host that cannot stop a guest at a count of its work, a fault begins at the guest's first exit after its time, as a timer's tick does there (M4), and on a host that does not count work at all, time is exits. Both are the same in every run.

The rig was run three ways on the box, on the final code, one after the other:

| Host | What ran |
|---|---|
| The rig, emulated: an AMD CPU in QEMU, Linux 6.18 with both parts of the patch. `step: no`, `work: none`, `stops: exits` | 86 tests under KVM and 230 checks of the command pass. M9's five tests on real machines use the guest that a timer interrupts, which needs a stop at an exact count: they say there that they are left out. Of M9's checks: the seven refusals, a guest that loses its power 5 ms into its boot, boots again and runs the toy test to 200 of 200 writes, the record with its fault, and the replay of that record |
| The rig with stock KVM (`RIG_KERNEL=stock`). `counter: host` | 86 tests and 170 checks pass. Of M9's the same, without the replay: a kernel there reads the host's counter, and no two runs of it are the same run |
| The rig on the box's own CPU (`RIG_KERNEL=host RIG_ACCEL=kvm`): Ubuntu's 7.0.0-48 kernel in a virtual machine, with the patched modules. `step: yes`, `work: none`, `stops: exits` | 86 tests and 233 checks pass, on Intel's side of KVM. Of M9's the same as in the first row |
| A Mac | Not tried: there was none to try it on. The lint passes for its target |

The three runs took 21, 6 and 2 minutes.

**What the rig does not run of M9:** the faults that fall inside a test, the twin check with six faults, the campaigns with power cuts, and `scripts/faults.sh`. Their times are of a clock that the guest's work moves, and the rig's machine has no counter. That a schedule is one run on a host without a counter is shown there by one fault, the power cut during the boot, and its replay.

**The guest kernel has to be built again** on every machine that has one from before M9: `guest/kernel/build.sh`. An old kernel boots and runs the nodes as before. It has no control groups, so a `memory` fault does nothing there but a line on the console: `the limit could not be set`.

## 22. Decisions made while building

- **A fault is at a time of the guest's clock.** Not at a count of its work, and not "after the n-th write". A time is what a person writes in a schedule and what a seed can draw without knowing the guest. The run loop turns it into the instruction (section 2).
- **The power comes back to a snapshot, not to a new machine.** A machine that loses its power is put back to the snapshot from before its first instruction, which is M7's restore. The run stays one run with one recording, and a campaign's worker keeps its machine.
- **The clock goes on through a cut, and the work is counted again.** A second boot at the first boot's time would be a second boot at the same date, and a database that names its files by the time would write over them. W is the CPU's count, and the CPU is new.
- **How a cut goes is drawn first for the cache as a whole.** With one coin for each write, a cache of a hundred writes would nearly never be lost whole or kept whole, and those are the two things a real drive does most often.
- **Only the write the disk was working on can be torn,** and only after whole sectors. That is the plan's "one write in flight may be torn".
- **A flush counts when it is answered** (section 4). The other way round, a power cut between the request and the answer would keep writes that the guest was never told are safe. That is allowed, since a drive may keep anything, but then no run would ever lose them, and that case would not be tried.
- **The guest asks for its orders,** and only in a run that can have any (section 10). An order that the monitor pushed in would have to be an interrupt of a device the kernel knows, with a driver.
- **A killed node is started again.** The plan's list has kill, pause and resume. A database that is killed and stays down has nothing left to check, so `kill` is a crash and a restart, and a test finds the node again.
- **A campaign that draws faults draws at least one for each run.** A run without one is M8's run, and the campaign's first run, with the first machine's seeds, is that already.
- **A fault's clock jump is left out of a run's budget** (section 9).
- **A kept value leaves no line in the journal** (section 11). The first version wrote one, and a campaign against the toy client then saw two hundred new things in every run.
- **The agent mounts a disk only when it holds a file system.** M6's agent took every disk of a node for one with a file system, and two probes need a bare one.
- **The date follows the clock.** A kernel reads the date chip when it boots. With M6's fixed date a second boot would have begun at the same second as the first.
- **InfinityDB runs with one cell and without its probe of the device.** The guest has one CPU. The probe measures the disk for seconds at the first start, and what it would measure is a seed's draw.
- **A failing run of InfinityDB is a finding and not a failure of the script.** The milestone asks for results "whatever they are". What the script insists on is that such a run replays.

## 23. What M9 does not do

- **No shrinking.** A failing run's recipe has every fault its seeds drew. Which one mattered, and how exactly its time has to be met, is not asked. With one power cut in a run, as in checks 3 and 4, there is nothing to shrink.
- **It does not aim.** A fault's time is drawn evenly from a window. Nothing puts a power cut "just after an acknowledgement" on purpose. M8's tree would, for a guest that logs its acknowledgements, and the toy client does not log them.
- **A torn write is a prefix of whole sectors.** A real drive may write the sectors of one request in another order, and a sector itself is assumed to be written or not. Nothing is ever corrupted, misdirected, or lost after a flush that was answered: those are a drive that breaks its contract, and the plan kept them out.
- **A flush never fails.** `disk errors` fails reads and writes. What a database does when `fsync` itself returns an error is not tried.
- **The network's faults are the switch's.** They fall on every path alike, a partition has two sides, and nothing is lost in one direction only.
- **No clock that differs between nodes.** One kernel, one clock.
- **Orders are for whole nodes.** Not for one process of a node, and never for the test.
- **A power cut costs a boot,** and nothing was done about that (section 17).
- **InfinityDB was given one small test:** one node, one cell, one connection, two hundred writes of one kind in one namespace. Its documents, its indexes, its replication and its mode that syncs once a second were not checked, the last one only shown to lose what it says it may lose (section 19).
- **Still not, from M8's list:** coverage, a campaign that outlives its process, a second client.
- **A Mac was not tried.** The lint passes for its target. It has no KVM, and there was no Mac to run the tests that need none.

## 24. Things to try

- **Redis under power cuts,** with `appendfsync always`, then `everysec`. M6's guest is there, and its client already has a model of what the database must hold.
- **A power cut at a place the guest names.** Let the toy client log each acknowledgement, and M8's tree keeps the earliest machine at each. Whether that finds the unsynced write in fewer runs than a time drawn from a window is a thing to measure, not to guess.
- **Shrink a schedule:** drop faults from a failing recipe one at a time and replay.
- **A flush that fails,** and a drive that lies about one, as faults a schedule can ask for by name. The second is outside the contract, and some databases claim to notice.
- **InfinityDB's second promise:** with `FSYNC everysec` at most one second of acknowledged writes is lost. The guest's clock is the monitor's, so "one second" can be checked to the nanosecond, and a clock fault can be put next to the power cut.
- **A failed write that the file system outlives.** A fault that fails only the blocks of one file, or a database on a bare disk. As it is, ext4 stopped in every run that failed, and the server's own handling of an error was never what decided (section 18).
- **A one-way partition,** and faults for one path only.
- **Sectors of a torn write in any order.**
