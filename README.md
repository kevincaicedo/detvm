# detvm

A deterministic virtual machine monitor in Rust, built on Linux KVM.

A normal computer gives a program three things it cannot predict: the time, random numbers, and the moment outside events arrive. `detvm` is a virtual computer where all three come from the monitor. The same disk image, configuration and seed then give the same run, instruction for instruction, so a bug found once can be replayed for ever.

> **Status: milestone M1, Linux boots. Nothing here is usable yet.** `detvm` boots an unmodified Linux 6.18 kernel to a shell script, on its own serial port, interrupt controller and timer, and compares runs. M0 and M1 are done: both pass on the Intel reference machine (an i7-13700KF). `detvm` controls no source of nondeterminism yet (M2 onwards): on that machine two boots agree for their first 1,550 events or so, of about 34,000, and that number is what the next milestones raise.

## What works today

| Crate | What it holds |
|---|---|
| `detvm-core` | The seams (`Vcpu`, `Board`, `Clock`), the run loop with interrupt delivery, the exit trace, the twin-run comparison, a scripted CPU for tests, and the built-in flat guests. No system calls |
| `detvm-boot` | What a kernel needs before its first instruction: page tables and long mode, a loader for `vmlinux`, the Linux boot parameters, the CPUID table. No system calls |
| `detvm-devices` | The board: a 16550 serial port, two 8259 interrupt controllers, an 8254 timer, a clock with a fixed date. No system calls |
| `detvm-kvm` | KVM by hand: request numbers and structures in `sys`, then the system, VM and vCPU objects, guest memory, interrupt injection, and the host clock. Linux x86-64 only |
| `detvm` | The command: `run`, `boot`, `twin`, `guests`, `image` |

One write-up per milestone says what was built and what running it showed: [M0, the first guest](docs/m0-first-guest.md) and [M1, Linux boots](docs/m1-boot-linux.md).

## Try it

Build the guest once, on any machine with Docker:

```sh
guest/kernel/build.sh       # Linux 6.18 with a minimal configuration -> guest/out/vmlinux
guest/initramfs/build.sh    # busybox and one script              -> guest/out/initramfs.cpio
```

On Linux x86-64 with KVM:

```sh
cargo run --release -p detvm -- boot --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- twin --kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio
cargo run --release -p detvm -- run hello --trace    # a flat guest: every exit, then its output
cargo run --release -p detvm -- twin hello --runs 10 # ten runs, compared: identical
cargo run --release -p detvm -- twin tsc             # reads the real clock: the runs differ
scripts/test-kvm.sh                                  # every test and check
```

`twin` runs a guest several times and compares every exit and injected interrupt, the registers, the serial output and all of memory. On a Linux boot it reports the first event at which two boots part. The `tsc` guest reads the CPU's time-stamp counter, so its runs differ. It is there on purpose: it proves the comparison can fail, and it is the first leak the monitor has to close.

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
guest/                 the Linux guest: kernel configuration and build, initramfs
guests/                assembly sources of the built-in flat guests
scripts/               test-kvm.sh (Linux), qemu-rig/ (anywhere), cli-checks.sh (shared)
docs/                  one write-up per milestone
```

`detvm-core` never depends on `detvm-kvm`. It sees the CPU, the devices and the clock through traits, so everything the monitor does between two runs of the guest can be tested without a CPU that virtualizes.

There is one dependency outside this repository: `libc`, for the system calls.

## Rules for the code

- **Nothing reaches the guest unless it is a function of the image, the configuration, the seed, the fault schedule and the guest's own past.** No wall clock, no host randomness, no second thread. Not true yet: until M3 the timer ticks on the host's clock, and all of that is in one file, `crates/detvm-kvm/src/host_clock.rs`.
- **One thread runs the virtual CPU and every device.** The types that hold KVM state cannot be sent to another thread.
- **Every determinism check has a planted leak that turns it red.** A check that has never failed proves nothing.
- **`unsafe` only in `detvm-kvm`,** and every block says why it is sound.

## Road map

| # | Milestone | State |
|---|---|---|
| M0 | A few bytes of machine code in a VM, printing through a port | Done 2026-12-02 |
| M1 | Boot Linux to the serial console, with the interrupt controller and timer in user space | Done 2026-12-02 |
| M2 | A fixed CPU identity, filtered registers, no hardware randomness. Twin runs with a state hash | Next |
| M3 | Virtual time: the guest's clock reads come to the monitor | |
| M4 | Time counted from the guest's own instructions | |
| M5 | Stop the guest at an exact instruction | |
| M6 | virtio disk and network. A database running inside, identical on every run | |
| M7 | Snapshots, and many branches from one snapshot | |
| M8 | A control socket, so a test orchestrator can drive it | |
| M9 | Faults: packet loss, disk errors, power cuts at an exact instruction | |
| M10 | An own VT-x kernel module in place of KVM | |

## License

Apache-2.0. See [LICENSE](LICENSE).
