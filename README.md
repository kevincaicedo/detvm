# detvm

A deterministic virtual machine monitor in Rust, built on Linux KVM.

A normal computer gives a program three things it cannot predict: the time, random numbers, and the moment outside events arrive. `detvm` is a virtual computer where all three come from the monitor. The same disk image, configuration and seed then give the same run, instruction for instruction, so a bug found once can be replayed for ever.

> **Status: milestone M9, faults. Nothing here is usable yet.** `detvm` boots an unmodified Linux 6.18 kernel on its own serial port, interrupt controller and timer, and since M6 on its own disk, network cards and source of random bytes. The guest sees one fixed CPU on every host and every core, gets no hardware randomness, and reads its time from the monitor. The guest's clock follows the guest's own work, the number of instructions it has finished, counted by the CPU, and the monitor can stop the guest at an exact count of that work, at the same instruction in every run. **A database runs inside:** one kernel plays two machines, a Redis server with a disk on one and a seeded client on the other, with a switch inside the monitor between them. The client checks every reply against a model, and the run ends with the client's exit code. **Two runs with the same seed are the same run:** every exit, every packet with its time, every byte of the disk at the end, and all of memory. On the Intel reference machine (an i7-13700KF) that held for a hundred seeds with the machine quiet and for the same hundred with every CPU busy and the second run on another core. Another seed gives other latencies and another order of packets. After a reboot of the machine a hundred recorded runs replay to their fingerprints. **Since M7 a running machine can be saved and put back:** a snapshot under the database's workload copies the 660 pages the guest wrote since the last one in half a millisecond, with 128 MiB of memory or with 3 GiB, and a run with hundreds of snapshots and restores in it is the run without. One snapshot starts many branches that run at once, each with a seed of its own, and each is the same run again alone. **Since M8 one program searches:** `detvm explore` boots a guest once and runs a campaign from a tree of snapshots on eight cores at once, 5,300 runs a minute of a test of 82 million instructions. A run in which the guest reports something new leaves a snapshot that later runs begin at. A race planted in a guest program, which ten thousand runs with ten thousand seeds showed once, was found by each of twenty campaigns, after 209 runs in the middle and 2,593 at most. The same campaign seed is the same campaign on one core and on eight, quiet and under load, and each failing run has a recipe that replays it from the boot on another core. **Since M9 the monitor breaks things on purpose,** at times of the guest's clock that a schedule names or a seed draws: frames in the switch, requests to a disk, the clock, a node's processes, and the power. A power cut takes the machine's memory and what its disks had not been told to keep, and the guest boots again on the same clock. One schedule with a fault of every kind is one run, 104 times of 104. A campaign with one power cut in each run found a toy database that acknowledges a write before the write is durable in its fourth such run, and the recipe replayed twenty times of twenty. The same database without the bug lost nothing in ten thousand such runs, and neither did InfinityDB in two thousand. M0 to M9 are done.
>
> **It needs a small patch to KVM,** in two parts: one hands the guest's reads of the time-stamp counter to the monitor, the other lets the monitor run the guest one instruction at a time without the guest being able to tell (Intel CPUs only). [`host/`](host/README.md) has the patch and how it gets under detvm. On stock KVM detvm refuses to run a guest and says why.

## What works today

| Crate | What it holds |
|---|---|
| `detvm-core` | The seams (`Vcpu`, `Board`, `Clock`), the run loop (deliver, aim at the work the next event is due at, run, handle), the virtual clock (time from the guest's work at a fixed pace, and the way back from a time to the work) and the event queue, the exit trace with the work in front of every event, the state hash and the twin-run comparison, the rules for model-specific registers, the seed and the rows of numbers drawn from it, seeded preemption, a scripted CPU for tests, the built-in flat guests, and loops whose registers are known for every count of work. No system calls |
| `detvm-boot` | What a kernel needs before its first instruction: page tables and long mode, a loader for `vmlinux`, the Linux boot parameters with the random-number seed, the fixed CPUID table. No system calls |
| `detvm-devices` | The board: a 16550 serial port, two 8259 interrupt controllers, an 8254 timer whose ticks are events in the queue, a date clock that follows the guest's time. Since M6 virtio over memory-mapped registers (the registers, the queues), a disk whose answers come at times the seed draws, a network card, a source of seeded random bytes, and the DST port, the guest's channel to the monitor. Since M9 the disk's cache and what a power cut leaves of it, the faults of a disk, the faults of a run as events on the board with a journal of what was broken, and the power cycle. No system calls |
| `detvm-net` | The network between a guest's cards: a switch inside the monitor that decides where each frame goes and when it arrives, and writes both down. Since M9 its faults: frames lost, doubled, held back, delayed, and a partition. No system calls |
| `detvm-kvm` | KVM by hand: request numbers and structures in `sys`, then the system, VM and vCPU objects, guest memory, the register filter, the counter exit of the detvm patch, interrupt injection, reading the CPU's whole state, pinning to a core, a guard against a guest that never exits, the single step of the detvm patch, the stop at an exact count of work, and the two experiments that check the count and the stop against a listing. Since M6 the list of pages written to, the guest's and the monitor's own, and one more try when an emulated AMD CPU makes KVM refuse a write to a device's register. Linux x86-64 only |
| `detvm-progress` | The count of a guest's work: a hardware counter that runs in guest mode only (`perf_event_open` by hand), a second one that interrupts the guest after a set amount of work, how a guest is brought to an exact count, which CPU this is, and what the experiments found on the CPUs they were run on. Linux x86-64 only |
| `detvm-snap` | Snapshots: the memory of a snapshot as a tree of page copies that snapshots share, a machine saved and put back in place by the pages that changed, and a snapshot sealed in a memory file that any number of new machines map privately and go on from, each on its own core with its own seeds. Since M9 the power cycle: a machine that lost its power becomes the machine from before its first instruction, with what its disks kept and the clock of the run. No unsafe code, and no system call of its own |
| `detvm-explore` | The orchestrator: what is asked of a machine as one type of commands, a worker thread for each core that serves them between bursts, a campaign planned in generations from one seed, the tree of snapshots that runs begin at, what counts as new, the verdict of a run, and the recipe that replays one from the boot. Since M9 a run's fourth seed, which draws what breaks in it, and a worker that uses the machine of one run for the next. Behind one seam real machines under KVM, and machines made of arithmetic for tests on any computer |
| `detvm` | The command: `run`, `boot`, `twin`, `replay`, `count`, `stops`, `step`, `cpu`, `host`, `cores`, `guests`, `image`. Since M6 `--disk`, `--net`, `--entropy`, and an exit status that follows the guest's exit code. Since M7 `rewind` and `branch`. Since M8 `explore`, and `replay` for a recipe. Since M9 `--fault`, `--faults` and `--fault-kinds` |
| `detvm-guest-cpuid` | A program for the inside of a guest: it prints what `CPUID` answers there |
| `detvm-guest-race` | Another: two threads add to one number with no lock, and it prints what is left |
| `detvm-guest-agent` | The first program of a guest that runs a test: one set of namespaces per node, each with a card and a disk, then the nodes' programs, then the report to the monitor. Since M9 it carries out the monitor's orders while a test runs: kill a node and start it again, pause one, limit its memory |
| `detvm-guest-dst` | What a guest program links to talk to the monitor through `/dev/dst`: set-up complete, a log line, an assertion, a random number, the exit code. Since M9 a few bytes left with the monitor that outlast a power cut, and how many power cuts there have been |
| `detvm-guest-workload` | A seeded client for a Redis server: four connections, a model of what the database must hold, a check of every reply |
| `detvm-guest-uring` | Writes to a disk and reads back through `io_uring`, several requests at once |
| `detvm-guest-planted` | A program with a race planted in it, for a search to find: two threads and a section that nothing guards, in one stage or two, and with a lock for the same program without its bug |
| `detvm-guest-faulty` | Programs for a guest in which things break: a toy database whose server acknowledges a write after it is durable or, with a bug planted, before; its client, which checks after every loss of the connection or the power that each acknowledged write is there; the same client for a database that speaks the Redis protocol; and probes that say what they saw of the network, of a disk, of a torn write, of the clock |

One write-up per milestone says what was built and what running it showed: [M0, the first guest](docs/m0-first-guest.md), [M1, Linux boots](docs/m1-boot-linux.md), [M2, a fixed CPU](docs/m2-fixed-cpu.md), [M3, virtual time](docs/m3-virtual-time.md), [M4, counting guest work](docs/m4-guest-work-counter.md), [M5, a stop at an exact instruction](docs/m5-precise-stop.md), [M6, devices and a database](docs/m6-devices-and-a-database.md), [M7, snapshots](docs/m7-snapshots.md), [M8, the orchestrator](docs/m8-orchestrator.md) and [M9, faults](docs/m9-faults.md).

## Try it

Build the guest once, on any machine with Docker:

```sh
guest/kernel/build.sh       # Linux 6.18 with a minimal configuration -> guest/out/vmlinux, and dst.ko
guest/initramfs/build.sh    # busybox, one script, two programs   -> guest/out/initramfs.cpio
guest/redis/build.sh        # Redis 7.2 as one static file         -> guest/out/redis-server
guest/disk/build.sh         # an empty ext4 file system of 64 MiB  -> guest/out/disk.img
guest/redis/initramfs.sh    # the agent, Redis, its client, plans  -> guest/out/redis.cpio
guest/infinity/build.sh ../infinitydb   # optional: another database, from a checkout of it -> guest/out/infinityd.
                            # guest/redis/initramfs.sh then also writes guest/out/infinity.cpio
```

On Linux x86-64 with KVM, and the detvm patch in it ([`host/`](host/README.md)):

```sh
cargo run --release -p detvm -- host                 # what this machine can do: is the patch in? can it count? can it stop a guest at a count?
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio --runs 10
cargo run --release -p detvm -- run hello --trace    # a flat guest: every exit with the work before it, then its output
cargo run --release -p detvm -- run tsc --trace      # reads the time-stamp counter: the monitor's clock
cargo run --release -p detvm -- twin tsc --runs 10   # ten runs, compared: identical
cargo run --release -p detvm -- twin tsc --leak host-time   # a leak put back on purpose: the runs differ
cargo run --release -p detvm -- twin hello --out /tmp/rec   # keep each run's record, trace, console and hashes
cargo run --release -p detvm -- replay /tmp/rec      # run a recorded run again and compare
cargo run --release -p detvm -- count --rounds 1000  # experiment E1: is the count of guest work exact here?
cargo run --release -p detvm -- run tick --trace     # a guest that spins and never calls the monitor: a timer interrupts it, at the same instruction every time
cargo run --release -p detvm -- step hello           # one instruction at a time, with the work and the registers after each
cargo run --release -p detvm -- stops --stops 1000   # experiment E2: does a stop land on its count, and how late is the counter's interrupt?
cargo run --release -p detvm -- run spin-incs --max-work 1000003   # a guest that never exits, ended at exactly that count
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio \
    --append detvm.race=300000 --preempt 100000 --seed 7   # two racing threads, switched where seed 7 says
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy      # Redis on one node, a seeded client on another: 1,600 commands, checked
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy --out /tmp/redis --disk-out /tmp/redis
                                                     # twice, compared: every exit, every packet, the disk. Then look yourself:
cmp /tmp/redis/run-1.disk-0.img /tmp/redis/run-2.disk-0.img && cmp /tmp/redis/run-1.journals /tmp/redis/run-2.journals
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy --device-seed 1   # the same commands, other latencies, another order of packets
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy --leak net-thread   # frames on a second thread, as an ordinary monitor has them: the runs differ
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --net 2 --append detvm.plan=ping                 # two nodes, each with its own network stack, and a ping through the switch
cargo run --release -p detvm -- cpu                  # the CPU every guest gets, and its registers
cargo run --release -p detvm -- run cpuid            # the same CPU, as a guest reads it
cargo run --release -p detvm -- run rand             # RDRAND and RDSEED in the guest: both fault
scripts/host-check.sh target/release/detvm           # the host's settings, read and reported, never changed
scripts/e1.sh target/release/detvm                   # E1 in full: quiet, disturbed, under load, the planted leak
scripts/e2.sh target/release/detvm guest/out         # E2 in full: every loop, quiet and under load, a kernel, the planted leak
scripts/preempt-seeds.sh target/release/detvm guest/out   # a hundred seeds, two boots each on different cores, the host under load
scripts/redis-seeds.sh target/release/detvm guest/out     # the Redis workload: a hundred seeds, two runs each, the host under load
scripts/e5.sh target/release/detvm guest/out         # under Redis: the speed, clock reads a second (E4), pages written in 100 ms (E5)
cargo run --release -p detvm -- rewind --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy --every-ms 10   # a snapshot every 10 ms: run ahead, put it back, run the same
                                                     # stretch again, compare. And the whole run against one without snapshots
cargo run --release -p detvm -- rewind --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy --leak snapshot-timer   # a snapshot that forgets the timer chip: found in round 1
cargo run --release -p detvm -- branch --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --entropy      # one snapshot when the database is up, eight machines from it at once,
                                                     # each with its own seed on its own core, then each again alone
cargo run --release -p detvm -- rewind tick --every-ms 0 --checkpoint-every 5   # a small guest, put back at every fifth exit
scripts/snapshots.sh target/release/detvm guest/out  # snapshots under Redis: what they cost, the planted leaks, rewind, branches
cargo run --release -p detvm -- explore --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --net 1 \
    --append "detvm.plan=planted detvm.rounds=5000" --preempt 10000000 --campaign-seed 12 \
    --most-runs 5000 --budget-ms 2000 --out /tmp/campaign   # a campaign: runs from a tree of snapshots, on every fast core,
                                                     # until one finds the race planted in the guest's program
cargo run --release -p detvm -- replay /tmp/campaign/run-*.recipe --cpu 6   # that run again, from the boot, on another core
cargo run --release -p detvm -- explore --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --net 1 \
    --append "detvm.plan=planted detvm.rounds=5000 detvm.guard=1" --preempt 10000000 --budget-ms 2000
                                                     # the same program with a lock: a thousand runs, and nothing found
scripts/explore.sh target/release/detvm guest/out    # campaigns on the planted race: how rare it is, one seed is one campaign,
                                                     # the search, the recipes, the planted leak
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --append detvm.plan=toy --fault "at 200ms power cut"
                                                     # a toy database loses its power in the middle of its test, boots
                                                     # again, and its client finds every acknowledged write in the file
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --net 2 --append detvm.plan=net --fault "at 100ms net drop 30% for 200ms"   # the switch loses frames, and a probe counts
cargo run --release -p detvm -- explore --kernel guest/out/vmlinux --initrd guest/out/redis.cpio \
    --disk guest/out/disk.img --net 2 --append "detvm.plan=toy detvm.sync=after" \
    --fault-kinds power-cut --faults-most 1 --fault-window-ms 400 --out /tmp/unsynced
                                                     # the same server with a bug: it acknowledges a write before the
                                                     # write is durable. Each run loses its power at a moment its fourth
                                                     # seed draws, until a run loses an acknowledged write
cargo run --release -p detvm -- replay /tmp/unsynced/run-*.recipe --cpu 6   # that run again, with when the power went
scripts/faults.sh target/release/detvm guest/out     # every kind of fault, one schedule is one run, the power cut and the
                                                     # unsynced write, ten thousand runs of the server without the bug, torn writes
scripts/test-kvm.sh                                  # every test and check, then all checks again under load
```

`twin` runs a guest several times, each time on another core, and compares every exit and injected interrupt, a hash of the machine's state every 100 exits, the registers, the serial output, what the guest told the monitor, every packet through the switch, the content of every disk and all of memory. When two runs differ it says where: the events around the first difference, the pieces of state that differed while the traces still agreed, the console lines, and the registers that differ at the end. `--out DIR` keeps each run's record, trace, console, hashes and journals as files, and `--disk-out DIR` each disk as an image. The record names the CPU model and microcode of the machine that made the run, and `replay` refuses to run it on another: whether a count of guest work is exact is known for the CPU it was measured on.

**The guest's clock follows its work.** `W` is the number of instructions the guest has finished in guest mode, and stands in front of every line of a trace. Time is W at a nanosecond for every eight instructions, plus a microsecond for every exit. `--clock exits` runs the clock of M3 instead, which exits alone move. It needs no counter, so it is what runs in a virtual machine and in the test rig. Without a counter, detvm refuses the default clock and names that option.

**What the guest does not cause itself arrives at an exact count of its work.** A timer's interrupt is due at a time, the time is a count of work, and the monitor stops the guest at that count: a counter's interrupt a little before it, then one instruction at a time. `--events exits` delivers at the guest's next exit instead, as before M5, and is what runs on a host that cannot step a guest. `--preempt N` adds points of the guest's work, drawn from the seed and N instructions apart on average, at which the guest's timer fires at once: a kernel then switches its threads where that seed says. `--max-work N` ends a run at exactly N instructions.

**A device answers at a time the seed draws.** A disk does its work the moment the guest asks and answers 20 µs to 1 ms later. A frame arrives 50 to 200 µs after it was sent. Both are events in the same queue as the timer's ticks, so they reach the guest at the same instruction in every run. Nothing waits for the host's disk or network: the disk is an image read before the run with the run's writes kept in memory, and the network is a switch inside the monitor. `--device-seed` moves the timing and holds everything else still.

**The guest ends the run.** A program in the guest writes to `/dev/dst`: "set-up is complete", an assertion that held or did not, and at the end an exit code. `detvm boot` exits with 0 for exit code 0 and with 4 for anything else, or for a failed assertion.

A sleeping guest costs little real time: the clock jumps to the next tick. Add `detvm.sleep=3600` to the kernel command line (`--cmdline`) and the guest sleeps an hour in 22 seconds.

**A machine can be saved and be that machine again.** A snapshot is the CPU, every device with what it has in flight, the clock, the queue of events, the generators, the count of work and all of memory. `rewind` puts snapshots back into the same machine: only the pages that changed are copied and written, half a millisecond each way under the database, whatever the size of memory. `branch` seals one snapshot's memory in a file and starts many machines from it, which share its pages until one of them writes. The hash of memory is kept up to date page by page and is part of every state hash, so two runs whose memories go apart are told in which hundred exits.

**A campaign searches for a run that fails.** `explore` boots the guest once, to where it says that its set-up is complete, and takes a snapshot there. Every run after that is a branch of a snapshot with three seeds of its own: what the guest takes for random, how long its devices take, and where `--preempt` switches its threads. The runs are planned 32 at a time from `--campaign-seed`, run on every fast core at once, and their results are taken in the order of the plan, so the same seed gives the same campaign whatever the cores do. Where a guest writes a line to its log or reports an assertion that no run before did, the run leaves a snapshot, and later runs begin there: a failure that lies behind a rare state is searched for from that state. A run fails when an assertion does not hold, when the test ends with another exit code than 0, when the guest stops, and when the test does not end within `--budget-ms` of the guest's time. `--out` writes the campaign's report and a recipe for each failing run, and `replay` takes a recipe from the boot to the failure again, on any core.

**The monitor breaks things on purpose.** A fault is a line, `at 120ms power cut` or `at 50ms net drop 10% for 200ms`, and happens at that time of the guest's clock, so the same guest with the same seeds and the same faults is the same run. The switch loses, doubles, delays and holds back frames, or parts the network in two. A disk fails requests, is slow, or is full. The clock runs at another rate or jumps. The guest's agent kills a node and starts it again, pauses it, or limits its memory. A power cut takes the machine's memory: each disk keeps what was flushed and, as the seed draws, some of the rest, one write perhaps torn, and the guest boots again on the same clock. With `--fault-kinds` a campaign draws faults for each run from a fourth seed, and a recipe replays them.

`--leak` puts one source of difference back, to prove that the comparison can fail: `fault-host-time` for M9 (every fault begins late, by the host's clock), `stale-machine` (a campaign's machine that is used for another run keeps its timer chip) and `arrival-order` for M8 (a campaign takes its results in the order its workers finish), `snapshot-timer`, `snapshot-registers` and `snapshot-device-pages` for M7 (a snapshot put back without its timer chip, without the CPU's registers, or by KVM's list of written pages alone), `disk-host-time` and `net-thread` for what M6 keeps out (a disk as slow as the host's clock says, and frames carried by a second thread), `no-step` for what M5 closed (a stop is made where the counter's interrupt leaves the guest), `host-work` for what M4 closed (the counter then also runs while the host works for the guest), `host-time` and `host-tsc` for M3, `rdrand` and `host-cpuid` for M2. On a machine with stock KVM, `--leak host-tsc` is the only way a guest runs at all.

On any other machine, a Mac included:

```sh
cargo test --workspace     # the monitor's logic, against a scripted CPU and a scripted clock
scripts/qemu-rig/run.sh    # the real KVM code, inside an emulated x86-64 Linux (needs QEMU)
guests/check.sh            # the hand-assembled guests, against clang's assembler
```

The rig boots a Linux kernel with the detvm patch inside QEMU, which emulates AMD's virtualization instructions in software, and runs detvm's static Linux binaries against the `/dev/kvm` in there, the identical boots of Linux included. Build that kernel once with `host/rig-kernel/build.sh` (needs Docker). The rig checks that detvm drives KVM correctly and that the patch does what it says on AMD's side. It says nothing about Intel CPUs, hardware counters or speed: the emulator has no counters, so every guest there runs on the clock that exits move, and nothing is stopped at a count. On an Intel machine `RIG_KERNEL=host RIG_ACCEL=kvm` runs the test machine on the real CPU with the box's own kernel and the modules built for it, which is how the single step was tried before it was loaded. `RIG_SCRIPT=my.sh scripts/qemu-rig/run.sh` runs a script of yours in that machine, `RIG_CPU='EPYC,+svm'` makes the emulated CPU a modern AMD one, and `RIG_KERNEL=stock` boots a kernel without the patch.

## Layout

```
crates/detvm-core      the run loop and its seams. No system calls: testable anywhere
crates/detvm-boot      memory layout, long mode, kernel loading. No system calls
crates/detvm-devices   the devices of the board, virtio and the DST port among them. No system calls
crates/detvm-net       the switch between a guest's network cards. No system calls
crates/detvm-kvm       the virtual CPU on KVM
crates/detvm-progress  the count of a guest's work, from a hardware counter
crates/detvm-snap      snapshots: taken, put back in place, sealed and branched
crates/detvm-explore   the orchestrator: commands, workers, campaigns, the tree, recipes
bins/detvm             the command
bins/guest-cpuid       a program that runs inside the guest and prints its CPUID
bins/guest-race        a program that runs inside the guest: two threads and a race
guest/                 the Linux guest: kernel configuration and build, the first initramfs. For the test
                       with a database: agent/ (its first program), dst-kmod/ (/dev/dst, GPL-2.0), dst/
                       (the library for it), workload/ (the client), uring/, redis/ (the server's build,
                       its configuration, the plans, the second initramfs), disk/ (the disk a node starts with),
                       planted/ (a program with a race in it, for a campaign to find), faulty/ (a toy database
                       with and without a bug, and probes, for a guest in which things break), infinity/ (the
                       build and the plan for InfinityDB as a guest)
host/                  the KVM patch (GPL-2.0), the rig's kernel, and the modules for a real machine
guests/                assembly sources of the built-in flat guests
scripts/               test-kvm.sh (Linux), qemu-rig/ (anywhere), cli-checks.sh (shared), hostile-twin.sh,
                       host-check.sh (the host's settings), e1.sh (is the count exact?), e2.sh (does a
                       stop land on its count?), preempt-seeds.sh (a hundred seeds), redis-seeds.sh (the
                       database over a hundred seeds), redis-replay.sh (recorded runs again), e5.sh (E4, E5
                       and the speed under the database), snapshots.sh (snapshots under the database), explore.sh
                       (campaigns on a planted race), faults.sh (faults, and what a power cut finds)
docs/                  one write-up per milestone
```

`detvm-core` never depends on `detvm-kvm`. It sees the CPU, the devices and the clock through traits, so everything the monitor does between two runs of the guest can be tested without a CPU that virtualizes.

There are two dependencies outside this repository: `libc`, for the system calls, and `blake3`, the hash. `blake3` is built from Rust alone (its `pure` feature), and brings four small crates of its own.

## Rules for the code

- **Nothing reaches the guest unless it is a function of the image, the configuration, the seed, the fault schedule and the guest's own past.** No wall clock, no host randomness, no second thread.
- **The crates that decide what a guest sees cannot read the host's clock.** A lint forbids the calls in the whole workspace, and a test reads the source of `detvm-core`, `detvm-devices`, `detvm-net`, `detvm-boot`, `detvm-snap` and `detvm-explore`.
- **One thread runs the virtual CPU and every device.** The types that hold KVM state cannot be sent to another thread. A second thread exists for one purpose: it ends a run whose guest has stopped causing exits, and touches no guest. A disk's answer and a frame's arrival are events at a virtual time, never something a thread or the host's kernel finishes when it gets to it.
- **A run never changes the files it starts from.** The kernel, the initramfs and every disk image are read before the run. What a guest writes to its disk stays in memory until it is asked for.
- **Every determinism check has a planted leak that turns it red.** A check that has never failed proves nothing.
- **A guest runs on one core, a fast one.** On a CPU with two kinds of core the kinds are not the same CPU to a guest (M2 measured it), and the small cores of the reference CPU do not count instructions exactly (M4 measured it).
- **A count that was measured and found wrong is refused.** So is a clock that needs a count on a machine that has none, and a stop at a count on a machine that cannot step. Nothing falls back quietly.
- **A stop that misses its count ends the run.** The monitor never hands the guest something a few instructions late and carries on.
- **`unsafe` only where the kernel is called:** `detvm-kvm` and `detvm-progress` on the host, the agent and the `io_uring` program in the guest. Every block says why it is sound.

## Road map

| # | Milestone | State |
|---|---|---|
| M0 | A few bytes of machine code in a VM, printing through a port | Done 2026-12-02 |
| M1 | Boot Linux to the serial console, with the interrupt controller and timer in user space | Done 2026-12-02 |
| M2 | A fixed CPU identity, filtered registers, no hardware randomness. Twin runs with a state hash | Done 2026-12-02 |
| M3 | Virtual time: the guest's clock reads come to the monitor. Two boots are the same run | Done 2026-12-02 |
| M4 | Time counted from the guest's own instructions | Done 2026-12-02 |
| M5 | Stop the guest at an exact instruction. A seed chooses where threads are switched | Done 2026-12-03 |
| M6 | virtio disk and network. A database running inside, identical on every run | Done 2026-12-03 |
| M7 | Snapshots, and many branches from one snapshot | Done 2026-12-03 |
| M8 | An orchestrator: many runs at once from one tree of snapshots, and a recipe that replays the run that fails | Done 2026-12-08 |
| M9 | Faults: packet loss, disk errors, power cuts at an exact instruction | Done 2026-12-09 |
| M10 | An own VT-x kernel module in place of KVM | Not scheduled |

## License

Apache-2.0. See [LICENSE](LICENSE). The kernel patch in `host/patches/` and the guest module in `guest/dst-kmod/` are kernel code and are GPL-2.0, like the kernel.
