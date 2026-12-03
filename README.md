# detvm

A deterministic virtual machine monitor in Rust, built on Linux KVM.

A normal computer gives a program three things it cannot predict: the time, random numbers, and the moment outside events arrive. `detvm` is a virtual computer where all three come from the monitor. The same disk image, configuration and seed then give the same run, instruction for instruction, so a bug found once can be replayed for ever.

> **Status: milestone M5, a stop at an exact instruction. Nothing here is usable yet.** `detvm` boots an unmodified Linux 6.18 kernel to a shell script, on its own serial port, interrupt controller and timer. The guest sees one fixed CPU on every host and every core, gets no hardware randomness, and reads its time from the monitor. **Two boots with the same seed are the same run:** every exit, every injected interrupt, the registers, the console and all of memory. The guest's clock follows the guest's own work, the number of instructions it has finished, counted by the CPU. Since M5 the monitor can stop the guest at an exact count of that work, at the same instruction in every run, so a timer's interrupt goes in where it is due and not at the guest's next exit, and a guest that spins without an exit is interrupted like any other. On the Intel reference machine (an i7-13700KF) experiment E2 stopped guests 8,520,000 times at counts a seed drew, with the machine quiet and with every CPU busy, and every stop landed on the instruction the guest's listing names for that count. The counter's interrupt came at most 285 instructions late, and 512 are allowed for. **A seed chooses where the guest's threads are switched:** a program of two threads with a race ends differently for each seed and the same way for the same seed, on any core. M0 to M5 are done.
>
> **It needs a small patch to KVM,** in two parts: one hands the guest's reads of the time-stamp counter to the monitor, the other lets the monitor run the guest one instruction at a time without the guest being able to tell (Intel CPUs only). [`host/`](host/README.md) has the patch and how it gets under detvm. On stock KVM detvm refuses to run a guest and says why.

## What works today

| Crate | What it holds |
|---|---|
| `detvm-core` | The seams (`Vcpu`, `Board`, `Clock`), the run loop (deliver, aim at the work the next event is due at, run, handle), the virtual clock (time from the guest's work at a fixed pace, and the way back from a time to the work) and the event queue, the exit trace with the work in front of every event, the state hash and the twin-run comparison, the rules for model-specific registers, the seed and the rows of numbers drawn from it, seeded preemption, a scripted CPU for tests, the built-in flat guests, and loops whose registers are known for every count of work. No system calls |
| `detvm-boot` | What a kernel needs before its first instruction: page tables and long mode, a loader for `vmlinux`, the Linux boot parameters with the random-number seed, the fixed CPUID table. No system calls |
| `detvm-devices` | The board: a 16550 serial port, two 8259 interrupt controllers, an 8254 timer whose ticks are events in the queue, a clock with a fixed date. No system calls |
| `detvm-kvm` | KVM by hand: request numbers and structures in `sys`, then the system, VM and vCPU objects, guest memory, the register filter, the counter exit of the detvm patch, interrupt injection, reading the CPU's whole state, pinning to a core, a guard against a guest that never exits, the single step of the detvm patch, the stop at an exact count of work, and the two experiments that check the count and the stop against a listing. Linux x86-64 only |
| `detvm-progress` | The count of a guest's work: a hardware counter that runs in guest mode only (`perf_event_open` by hand), a second one that interrupts the guest after a set amount of work, how a guest is brought to an exact count, which CPU this is, and what the experiments found on the CPUs they were run on. Linux x86-64 only |
| `detvm` | The command: `run`, `boot`, `twin`, `replay`, `count`, `stops`, `step`, `cpu`, `host`, `cores`, `guests`, `image` |
| `detvm-guest-cpuid` | A program for the inside of a guest: it prints what `CPUID` answers there |
| `detvm-guest-race` | Another: two threads add to one number with no lock, and it prints what is left |

One write-up per milestone says what was built and what running it showed: [M0, the first guest](docs/m0-first-guest.md), [M1, Linux boots](docs/m1-boot-linux.md), [M2, a fixed CPU](docs/m2-fixed-cpu.md), [M3, virtual time](docs/m3-virtual-time.md), [M4, counting guest work](docs/m4-guest-work-counter.md) and [M5, a stop at an exact instruction](docs/m5-precise-stop.md).

## Try it

Build the guest once, on any machine with Docker:

```sh
guest/kernel/build.sh       # Linux 6.18 with a minimal configuration -> guest/out/vmlinux
guest/initramfs/build.sh    # busybox, one script, two programs   -> guest/out/initramfs.cpio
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
cargo run --release -p detvm -- cpu                  # the CPU every guest gets, and its registers
cargo run --release -p detvm -- run cpuid            # the same CPU, as a guest reads it
cargo run --release -p detvm -- run rand             # RDRAND and RDSEED in the guest: both fault
scripts/host-check.sh target/release/detvm           # the host's settings, read and reported, never changed
scripts/e1.sh target/release/detvm                   # E1 in full: quiet, disturbed, under load, the planted leak
scripts/e2.sh target/release/detvm guest/out         # E2 in full: every loop, quiet and under load, a kernel, the planted leak
scripts/preempt-seeds.sh target/release/detvm guest/out   # a hundred seeds, two boots each on different cores, the host under load
scripts/test-kvm.sh                                  # every test and check, then all checks again under load
```

`twin` runs a guest several times, each time on another core, and compares every exit and injected interrupt, a hash of the machine's state every 100 exits, the registers, the serial output and all of memory. When two runs differ it says where: the events around the first difference, the pieces of state that differed while the traces still agreed, the console lines, and the registers that differ at the end. `--out DIR` keeps each run's record, trace, console and hashes as files. The record names the CPU model and microcode of the machine that made the run, and `replay` refuses to run it on another: whether a count of guest work is exact is known for the CPU it was measured on.

**The guest's clock follows its work.** `W` is the number of instructions the guest has finished in guest mode, and stands in front of every line of a trace. Time is W at a nanosecond for every eight instructions, plus a microsecond for every exit. `--clock exits` runs the clock of M3 instead, which exits alone move. It needs no counter, so it is what runs in a virtual machine and in the test rig. Without a counter, detvm refuses the default clock and names that option.

**What the guest does not cause itself arrives at an exact count of its work.** A timer's interrupt is due at a time, the time is a count of work, and the monitor stops the guest at that count: a counter's interrupt a little before it, then one instruction at a time. `--events exits` delivers at the guest's next exit instead, as before M5, and is what runs on a host that cannot step a guest. `--preempt N` adds points of the guest's work, drawn from the seed and N instructions apart on average, at which the guest's timer fires at once: a kernel then switches its threads where that seed says. `--max-work N` ends a run at exactly N instructions.

A sleeping guest costs little real time: the clock jumps to the next tick. Add `detvm.sleep=3600` to the kernel command line (`--cmdline`) and the guest sleeps an hour in 22 seconds.

`--leak` puts one source of difference back, to prove that the comparison can fail: `no-step` for what M5 closed (a stop is made where the counter's interrupt leaves the guest), `host-work` for what M4 closed (the counter then also runs while the host works for the guest), `host-time` and `host-tsc` for M3, `rdrand` and `host-cpuid` for M2. On a machine with stock KVM, `--leak host-tsc` is the only way a guest runs at all.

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
crates/detvm-devices   the devices of the board. No system calls
crates/detvm-kvm       the virtual CPU on KVM
crates/detvm-progress  the count of a guest's work, from a hardware counter
bins/detvm             the command
bins/guest-cpuid       a program that runs inside the guest and prints its CPUID
bins/guest-race        a program that runs inside the guest: two threads and a race
guest/                 the Linux guest: kernel configuration and build, initramfs
host/                  the KVM patch (GPL-2.0), the rig's kernel, and the modules for a real machine
guests/                assembly sources of the built-in flat guests
scripts/               test-kvm.sh (Linux), qemu-rig/ (anywhere), cli-checks.sh (shared), hostile-twin.sh,
                       host-check.sh (the host's settings), e1.sh (is the count exact?), e2.sh (does a
                       stop land on its count?), preempt-seeds.sh (a hundred seeds)
docs/                  one write-up per milestone
```

`detvm-core` never depends on `detvm-kvm`. It sees the CPU, the devices and the clock through traits, so everything the monitor does between two runs of the guest can be tested without a CPU that virtualizes.

There are two dependencies outside this repository: `libc`, for the system calls, and `blake3`, the hash. `blake3` is built from Rust alone (its `pure` feature), and brings four small crates of its own.

## Rules for the code

- **Nothing reaches the guest unless it is a function of the image, the configuration, the seed, the fault schedule and the guest's own past.** No wall clock, no host randomness, no second thread.
- **The crates that decide what a guest sees cannot read the host's clock.** A lint forbids the calls in the whole workspace, and a test reads the source of `detvm-core`, `detvm-devices` and `detvm-boot`.
- **One thread runs the virtual CPU and every device.** The types that hold KVM state cannot be sent to another thread. A second thread exists for one purpose: it ends a run whose guest has stopped causing exits, and touches no guest.
- **Every determinism check has a planted leak that turns it red.** A check that has never failed proves nothing.
- **A guest runs on one core, a fast one.** On a CPU with two kinds of core the kinds are not the same CPU to a guest (M2 measured it), and the small cores of the reference CPU do not count instructions exactly (M4 measured it).
- **A count that was measured and found wrong is refused.** So is a clock that needs a count on a machine that has none, and a stop at a count on a machine that cannot step. Nothing falls back quietly.
- **A stop that misses its count ends the run.** The monitor never hands the guest something a few instructions late and carries on.
- **`unsafe` only in `detvm-kvm`,** and every block says why it is sound.

## Road map

| # | Milestone | State |
|---|---|---|
| M0 | A few bytes of machine code in a VM, printing through a port | Done 2026-12-02 |
| M1 | Boot Linux to the serial console, with the interrupt controller and timer in user space | Done 2026-12-02 |
| M2 | A fixed CPU identity, filtered registers, no hardware randomness. Twin runs with a state hash | Done 2026-12-02 |
| M3 | Virtual time: the guest's clock reads come to the monitor. Two boots are the same run | Done 2026-12-02 |
| M4 | Time counted from the guest's own instructions | Done 2026-12-02 |
| M5 | Stop the guest at an exact instruction. A seed chooses where threads are switched | Done 2026-12-03 |
| M6 | virtio disk and network. A database running inside, identical on every run | Next |
| M7 | Snapshots, and many branches from one snapshot | |
| M8 | A control socket, so a test orchestrator can drive it | |
| M9 | Faults: packet loss, disk errors, power cuts at an exact instruction | |
| M10 | An own VT-x kernel module in place of KVM | |

## License

Apache-2.0. See [LICENSE](LICENSE). The kernel patch in `host/patches/` is kernel code and is GPL-2.0, like the kernel.
