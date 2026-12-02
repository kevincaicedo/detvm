# detvm

A deterministic virtual machine monitor in Rust, built on Linux KVM.

A normal computer gives a program three things it cannot predict: the time, random numbers, and the moment outside events arrive. `detvm` is a virtual computer where all three come from the monitor. The same disk image, configuration and seed then give the same run, instruction for instruction, so a bug found once can be replayed for ever.

> **Status: milestone M2, a fixed CPU. Nothing here is usable yet.** `detvm` boots an unmodified Linux 6.18 kernel to a shell script, on its own serial port, interrupt controller and timer. The guest sees one fixed CPU on every host and every core, gets no hardware randomness, and its kernel's random numbers start from a seed. `detvm twin` hashes the machine's state as it runs and reports what differs between two runs. M0, M1 and M2 are done: all three pass on the Intel reference machine (an i7-13700KF). Time is still the host's (M3), so two boots still differ: they agree for their first 1,560 events or so, of about 23,850, and everything that differs after that is traced to time.

## What works today

| Crate | What it holds |
|---|---|
| `detvm-core` | The seams (`Vcpu`, `Board`, `Clock`), the run loop with interrupt delivery, the exit trace, the state hash and the twin-run comparison, the rules for model-specific registers, the seed, a scripted CPU for tests, and the built-in flat guests. No system calls |
| `detvm-boot` | What a kernel needs before its first instruction: page tables and long mode, a loader for `vmlinux`, the Linux boot parameters with the random-number seed, the fixed CPUID table. No system calls |
| `detvm-devices` | The board: a 16550 serial port, two 8259 interrupt controllers, an 8254 timer, a clock with a fixed date. No system calls |
| `detvm-kvm` | KVM by hand: request numbers and structures in `sys`, then the system, VM and vCPU objects, guest memory, the register filter, interrupt injection, reading the CPU's whole state, pinning to a core, and the host clock. Linux x86-64 only |
| `detvm` | The command: `run`, `boot`, `twin`, `cpu`, `cores`, `guests`, `image` |
| `detvm-guest-cpuid` | A program for the inside of a guest: it prints what `CPUID` answers there |

One write-up per milestone says what was built and what running it showed: [M0, the first guest](docs/m0-first-guest.md), [M1, Linux boots](docs/m1-boot-linux.md) and [M2, a fixed CPU](docs/m2-fixed-cpu.md).

## Try it

Build the guest once, on any machine with Docker:

```sh
guest/kernel/build.sh       # Linux 6.18 with a minimal configuration -> guest/out/vmlinux
guest/initramfs/build.sh    # busybox, one script, one program    -> guest/out/initramfs.cpio
```

On Linux x86-64 with KVM:

```sh
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- run hello --trace    # a flat guest: every exit, then its output
cargo run --release -p detvm -- twin hello --runs 10 # ten runs, compared: identical
cargo run --release -p detvm -- twin tsc             # reads the real clock: the runs differ
cargo run --release -p detvm -- cpu                  # the CPU every guest gets, and its registers
cargo run --release -p detvm -- run cpuid            # the same CPU, as a guest reads it
cargo run --release -p detvm -- run rand             # RDRAND and RDSEED in the guest: both fault
cargo run --release -p detvm -- twin rand --leak rdrand   # a leak put back on purpose: the runs differ
scripts/test-kvm.sh                                  # every test and check, then all checks again under load
```

`twin` runs a guest several times, each time on another core, and compares every exit and injected interrupt, a hash of the machine's state every 100 exits, the registers, the serial output and all of memory. When two runs differ it says where: the events around the first difference, the pieces of state that differed while the traces still agreed, the console lines, and the registers that differ at the end. `--out DIR` keeps each run's trace, console and hashes as files.

The `tsc` guest reads the CPU's time-stamp counter, so its runs differ. It is there on purpose: it proves the comparison can fail. `--leak rdrand` and `--leak host-cpuid` do the same for what M2 closed.

On any other machine, a Mac included:

```sh
cargo test --workspace     # the monitor's logic, against a scripted CPU and a scripted clock
scripts/qemu-rig/run.sh    # the real KVM code, inside an emulated x86-64 Linux (needs QEMU)
guests/check.sh            # the hand-assembled guests, against clang's assembler
```

The rig boots a stock Linux kernel inside QEMU, which emulates AMD's virtualization instructions in software, and runs detvm's static Linux binaries against the `/dev/kvm` in there, the Linux boot included. It checks that detvm drives KVM correctly. It says nothing about Intel CPUs, hardware counters or speed. `RIG_SCRIPT=my.sh scripts/qemu-rig/run.sh` runs a script of yours in that machine, and `RIG_CPU='EPYC,+svm'` makes the emulated CPU a modern AMD one.

## Layout

```
crates/detvm-core      the run loop and its seams. No system calls: testable anywhere
crates/detvm-boot      memory layout, long mode, kernel loading. No system calls
crates/detvm-devices   the devices of the board. No system calls
crates/detvm-kvm       the virtual CPU on KVM, and the host clock
bins/detvm             the command
bins/guest-cpuid       a program that runs inside the guest and prints its CPUID
guest/                 the Linux guest: kernel configuration and build, initramfs
guests/                assembly sources of the built-in flat guests
scripts/               test-kvm.sh (Linux), qemu-rig/ (anywhere), cli-checks.sh (shared), hostile-twin.sh
docs/                  one write-up per milestone
```

`detvm-core` never depends on `detvm-kvm`. It sees the CPU, the devices and the clock through traits, so everything the monitor does between two runs of the guest can be tested without a CPU that virtualizes.

There are two dependencies outside this repository: `libc`, for the system calls, and `blake3`, the hash. `blake3` is built from Rust alone (its `pure` feature), and brings four small crates of its own.

## Rules for the code

- **Nothing reaches the guest unless it is a function of the image, the configuration, the seed, the fault schedule and the guest's own past.** No wall clock, no host randomness, no second thread. Not true yet: until M3 the timer ticks on the host's clock, in one file, `crates/detvm-kvm/src/host_clock.rs`, and the guest reads the host's time-stamp counter.
- **One thread runs the virtual CPU and every device.** The types that hold KVM state cannot be sent to another thread.
- **Every determinism check has a planted leak that turns it red.** A check that has never failed proves nothing.
- **A guest runs on one core, a fast one.** On a CPU with two kinds of core the kinds are not the same CPU to a guest (M2 measured it).
- **`unsafe` only in `detvm-kvm`,** and every block says why it is sound.

## Road map

| # | Milestone | State |
|---|---|---|
| M0 | A few bytes of machine code in a VM, printing through a port | Done 2026-12-02 |
| M1 | Boot Linux to the serial console, with the interrupt controller and timer in user space | Done 2026-12-02 |
| M2 | A fixed CPU identity, filtered registers, no hardware randomness. Twin runs with a state hash | Done 2026-12-02 |
| M3 | Virtual time: the guest's clock reads come to the monitor | Next |
| M4 | Time counted from the guest's own instructions | |
| M5 | Stop the guest at an exact instruction | |
| M6 | virtio disk and network. A database running inside, identical on every run | |
| M7 | Snapshots, and many branches from one snapshot | |
| M8 | A control socket, so a test orchestrator can drive it | |
| M9 | Faults: packet loss, disk errors, power cuts at an exact instruction | |
| M10 | An own VT-x kernel module in place of KVM | |

## License

Apache-2.0. See [LICENSE](LICENSE).
