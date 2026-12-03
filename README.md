# detvm

A deterministic virtual machine monitor in Rust, built on Linux KVM.

A normal computer gives a program three things it cannot predict: the time, random numbers, and the moment outside events arrive. `detvm` is a virtual computer where all three come from the monitor. The same disk image, configuration and seed then give the same run, instruction for instruction, so a bug found once can be replayed for ever.

> **Status: milestone M4, counting guest work. Nothing here is usable yet.** `detvm` boots an unmodified Linux 6.18 kernel to a shell script, on its own serial port, interrupt controller and timer. The guest sees one fixed CPU on every host and every core, gets no hardware randomness, and reads its time from the monitor. **Two boots with the same seed are the same run:** every exit, every injected interrupt, the registers, the console and all of memory. Since M4 the guest's clock follows the guest's own work: the number of instructions it has finished, read from a counter of the CPU that runs in guest mode only. On the Intel reference machine (an i7-13700KF) that count was checked against a guest's listing over 30 trillion instructions with no round wrong, and 510 boots were identical, on a quiet machine and under load, on eight cores. M0 to M4 are done. Events still reach the guest only at its own exits, so a guest that spins without one cannot be interrupted (M5).
>
> **It needs a small patch to KVM,** which hands the guest's reads of the time-stamp counter to the monitor. [`host/`](host/README.md) has the patch and how it gets under detvm. On stock KVM detvm refuses to run a guest and says why.

## What works today

| Crate | What it holds |
|---|---|
| `detvm-core` | The seams (`Vcpu`, `Board`, `Clock`), the run loop with interrupt delivery, the virtual clock (time from the guest's work at a fixed pace) and the event queue, the exit trace with the work in front of every event, the state hash and the twin-run comparison, the rules for model-specific registers, the seed, a scripted CPU for tests, and the built-in flat guests. No system calls |
| `detvm-boot` | What a kernel needs before its first instruction: page tables and long mode, a loader for `vmlinux`, the Linux boot parameters with the random-number seed, the fixed CPUID table. No system calls |
| `detvm-devices` | The board: a 16550 serial port, two 8259 interrupt controllers, an 8254 timer whose ticks are events in the queue, a clock with a fixed date. No system calls |
| `detvm-kvm` | KVM by hand: request numbers and structures in `sys`, then the system, VM and vCPU objects, guest memory, the register filter, the counter exit of the detvm patch, interrupt injection, reading the CPU's whole state, pinning to a core, a guard against a guest that never exits, and the experiment that checks the count of guest work against a listing. Linux x86-64 only |
| `detvm-progress` | The count of a guest's work: a hardware counter that runs in guest mode only (`perf_event_open` by hand), which CPU this is, and what the experiment found on the CPUs it was run on. Linux x86-64 only |
| `detvm` | The command: `run`, `boot`, `twin`, `replay`, `count`, `cpu`, `host`, `cores`, `guests`, `image` |
| `detvm-guest-cpuid` | A program for the inside of a guest: it prints what `CPUID` answers there |

One write-up per milestone says what was built and what running it showed: [M0, the first guest](docs/m0-first-guest.md), [M1, Linux boots](docs/m1-boot-linux.md), [M2, a fixed CPU](docs/m2-fixed-cpu.md), [M3, virtual time](docs/m3-virtual-time.md) and [M4, counting guest work](docs/m4-guest-work-counter.md).

## Try it

Build the guest once, on any machine with Docker:

```sh
guest/kernel/build.sh       # Linux 6.18 with a minimal configuration -> guest/out/vmlinux
guest/initramfs/build.sh    # busybox, one script, one program    -> guest/out/initramfs.cpio
```

On Linux x86-64 with KVM, and the detvm patch in it ([`host/`](host/README.md)):

```sh
cargo run --release -p detvm -- host                 # what this machine can do: is the patch in? can it count?
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio --runs 10
cargo run --release -p detvm -- run hello --trace    # a flat guest: every exit with the work before it, then its output
cargo run --release -p detvm -- run tsc --trace      # reads the time-stamp counter: the monitor's clock
cargo run --release -p detvm -- twin tsc --runs 10   # ten runs, compared: identical
cargo run --release -p detvm -- twin tsc --leak host-time   # a leak put back on purpose: the runs differ
cargo run --release -p detvm -- twin hello --out /tmp/rec   # keep each run's record, trace, console and hashes
cargo run --release -p detvm -- replay /tmp/rec      # run a recorded run again and compare
cargo run --release -p detvm -- count --rounds 1000  # experiment E1: is the count of guest work exact here?
cargo run --release -p detvm -- cpu                  # the CPU every guest gets, and its registers
cargo run --release -p detvm -- run cpuid            # the same CPU, as a guest reads it
cargo run --release -p detvm -- run rand             # RDRAND and RDSEED in the guest: both fault
scripts/host-check.sh target/release/detvm           # the host's settings, read and reported, never changed
scripts/e1.sh target/release/detvm                   # E1 in full: quiet, disturbed, under load, the planted leak
scripts/test-kvm.sh                                  # every test and check, then all checks again under load
```

`twin` runs a guest several times, each time on another core, and compares every exit and injected interrupt, a hash of the machine's state every 100 exits, the registers, the serial output and all of memory. When two runs differ it says where: the events around the first difference, the pieces of state that differed while the traces still agreed, the console lines, and the registers that differ at the end. `--out DIR` keeps each run's record, trace, console and hashes as files. The record names the CPU model and microcode of the machine that made the run, and `replay` refuses to run it on another: whether a count of guest work is exact is known for the CPU it was measured on.

**The guest's clock follows its work.** `W` is the number of instructions the guest has finished in guest mode, and stands in front of every line of a trace. Time is W at a nanosecond for every eight instructions, plus a microsecond for every exit. `--clock exits` runs the clock of M3 instead, which exits alone move. It needs no counter, so it is what runs in a virtual machine and in the test rig. Without a counter, detvm refuses the default clock and names that option.

A sleeping guest costs little real time: the clock jumps to the next tick. Add `detvm.sleep=3600` to the kernel command line (`--cmdline`) and the guest sleeps an hour in 22 seconds.

`--leak` puts one source of difference back, to prove that the comparison can fail: `host-work` for what M4 closed (the counter then also runs while the host works for the guest), `host-time` and `host-tsc` for M3, `rdrand` and `host-cpuid` for M2. On a machine with stock KVM, `--leak host-tsc` is the only way a guest runs at all.

On any other machine, a Mac included:

```sh
cargo test --workspace     # the monitor's logic, against a scripted CPU and a scripted clock
scripts/qemu-rig/run.sh    # the real KVM code, inside an emulated x86-64 Linux (needs QEMU)
guests/check.sh            # the hand-assembled guests, against clang's assembler
```

The rig boots a Linux kernel with the detvm patch inside QEMU, which emulates AMD's virtualization instructions in software, and runs detvm's static Linux binaries against the `/dev/kvm` in there, the identical boots of Linux included. Build that kernel once with `host/rig-kernel/build.sh` (needs Docker). The rig checks that detvm drives KVM correctly and that the patch does what it says on AMD's side. It says nothing about Intel CPUs, hardware counters or speed: the emulator has no counters, so every guest there runs on the clock that exits move. `RIG_SCRIPT=my.sh scripts/qemu-rig/run.sh` runs a script of yours in that machine, `RIG_CPU='EPYC,+svm'` makes the emulated CPU a modern AMD one, and `RIG_KERNEL=stock` boots a kernel without the patch.

## Layout

```
crates/detvm-core      the run loop and its seams. No system calls: testable anywhere
crates/detvm-boot      memory layout, long mode, kernel loading. No system calls
crates/detvm-devices   the devices of the board. No system calls
crates/detvm-kvm       the virtual CPU on KVM
crates/detvm-progress  the count of a guest's work, from a hardware counter
bins/detvm             the command
bins/guest-cpuid       a program that runs inside the guest and prints its CPUID
guest/                 the Linux guest: kernel configuration and build, initramfs
host/                  the KVM patch (GPL-2.0), the rig's kernel, and the modules for a real machine
guests/                assembly sources of the built-in flat guests
scripts/               test-kvm.sh (Linux), qemu-rig/ (anywhere), cli-checks.sh (shared), hostile-twin.sh,
                       host-check.sh (the host's settings), e1.sh (is the count exact?)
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
- **A count that was measured and found wrong is refused.** So is a clock that needs a count on a machine that has none. Nothing falls back quietly.
- **`unsafe` only in `detvm-kvm`,** and every block says why it is sound.

## Road map

| # | Milestone | State |
|---|---|---|
| M0 | A few bytes of machine code in a VM, printing through a port | Done 2026-12-02 |
| M1 | Boot Linux to the serial console, with the interrupt controller and timer in user space | Done 2026-12-02 |
| M2 | A fixed CPU identity, filtered registers, no hardware randomness. Twin runs with a state hash | Done 2026-12-02 |
| M3 | Virtual time: the guest's clock reads come to the monitor. Two boots are the same run | Done 2026-12-02 |
| M4 | Time counted from the guest's own instructions | Done 2026-12-02 |
| M5 | Stop the guest at an exact instruction | Next |
| M6 | virtio disk and network. A database running inside, identical on every run | |
| M7 | Snapshots, and many branches from one snapshot | |
| M8 | A control socket, so a test orchestrator can drive it | |
| M9 | Faults: packet loss, disk errors, power cuts at an exact instruction | |
| M10 | An own VT-x kernel module in place of KVM | |

## License

Apache-2.0. See [LICENSE](LICENSE). The kernel patch in `host/patches/` is kernel code and is GPL-2.0, like the kernel.
