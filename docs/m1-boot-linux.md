# M1: Linux boots

Written 2026-12-01. What milestone M1 built, how it works, and what running it showed.

## 1. What M1 is

A Linux 6.18 kernel that we built boots inside `detvm`, runs a shell script as its first program, and halts. The kernel's console, its interrupt controller, its timer and its date all come from our own code, in user space. The kernel is not modified.

Nothing is deterministic yet. M1 proves that a real kernel accepts our machine, and it measures how far two boots agree before they part. That number is the baseline for M2 and M3.

**Where it ran:** in the QEMU rig only, which emulates an AMD CPU. The run on the Intel reference box is open, so the milestone is built but not closed (section 10).

## 2. What a kernel needs before its first instruction

A PC's firmware and boot loader do a lot before a kernel runs. `detvm` has neither, so it leaves guest memory and the CPU exactly as a boot loader would. This is the "64-bit boot protocol" of Linux. The code is the `detvm-boot` crate.

**Guest memory**, for a guest with 128 MiB:

| Address | What | Why |
|---|---|---|
| `0x500` | A descriptor table (GDT) with three entries | Long mode still needs a code segment marked "64-bit", a data segment and a task segment |
| `0x7000` | The boot parameters, one page, called the zero page | The memory map, where the command line is, where the initramfs is |
| `0x8ff0` | The first stack | The kernel's first instructions use it |
| `0x9000`, `0xa000`, `0xb000` | Three page tables | They map the first gibibyte of addresses to itself, in 2 MiB pages |
| `0x20000` | The command line, a text string | |
| `0x1000000` (16 MiB) | The kernel | Each loadable piece of the `vmlinux` file goes to the address the file names |
| the last pages | The initramfs | The kernel is told its address and length |

**The CPU.** A CPU starts in 16-bit real mode. A boot loader walks it up to 64-bit mode in three steps. `detvm` sets the end state directly, because KVM lets us write any register:

| Register | Value | Meaning |
|---|---|---|
| `CR0` | `0x80000011` | Protected mode on, paging on |
| `CR4` | `0x20` | Page tables use the wide (PAE) format, which long mode requires |
| `EFER` | `0x500` | Long mode enabled and active |
| `CR3` | `0x9000` | The top page table |
| `CS` | selector `0x10`, 64-bit | Code is 64-bit |
| `RIP` | the entry address in `vmlinux` | The kernel's first instruction |
| `RSI` | `0x7000` | The one argument: where the boot parameters are |
| `RFLAGS` | `0x2` | Interrupts off |

KVM checks these against the CPU's CPUID table. A CPU with no table claims no features, long mode included, and `KVM_SET_SREGS` then fails with "invalid argument". So the table is set first.

**A test with no kernel.** The `hello64` guest is 30 bytes of 64-bit code. It runs on exactly this CPU set-up, prints a line, and leaves a 64-bit constant in `r15`, a register that exists only in long mode. It took the first bug of M1 (the missing CPUID table) before any kernel was involved.

## 3. The machine

The `detvm-devices` crate. Four chips and a reset line, all at fixed I/O ports, as on a PC of 1990. There is no bus to discover devices on, no disk, no network, no screen, no keyboard.

| Device | Ports | What the kernel uses it for | Our model |
|---|---|---|---|
| Serial port (16550) | `0x3f8`-`0x3ff`, IRQ 4 | The console | Sends every byte at once. Never receives. Raises "transmitter empty", which the kernel's driver needs to send more than one byte |
| Interrupt controllers (two 8259) | `0x20`, `0x21`, `0xa0`, `0xa1` | Which device wants the CPU | Requests, masks, priorities, the chain from the second chip to the first |
| Timer (8254) | `0x40`-`0x43`, `0x61`, IRQ 0 | The 250 Hz tick, and a stopwatch to time the CPU | Nothing counts. A counter remembers when it was loaded, and its value is computed from the time handed in |
| Clock (CMOS) | `0x70`, `0x71` | The date at boot | Always 1 January 2026, 00:00:00 |
| Reset | write `0xfe` to `0x64` | Reboot, and the end of a panic | Ends the run |

A port nothing answers reads as all ones and is remembered. `detvm boot` lists those ports at the end. This kernel touched none.

The timer never drifts: tick number *n* is due at exactly *n* periods after the counter was loaded, computed in one division, not by adding up periods.

## 4. An interrupt, end to end

No interrupt controller is created inside KVM. So an interrupt is ours from start to finish, and so is the decision of when the guest gets it. One timer tick:

1. **The device raises a line.** At the top of the run loop the board is told the time. The timer's counter 0 has expired, so line 0 of the interrupt controller pulses.
2. **The controller decides.** The line is not masked, and nothing more urgent is being served. The controller now "wants the CPU".
3. **Can the guest take it?** After every return from `KVM_RUN`, a byte in the shared page says whether the guest can take an interrupt right now.
4. **If yes: inject.** The controller is asked which interrupt. It answers with a vector number (`0x30` for the timer, because the kernel told the controller to start at `0x30`) and marks the line as being served. `KVM_INTERRUPT` hands the vector to the CPU.
5. **If no: ask to be told.** The guest has interrupts off, perhaps for a few instructions. We set another byte in the shared page, and KVM exits the moment the guest turns interrupts back on. Then step 4.
6. **The kernel's handler runs,** and tells the controller it is done (a write to port `0x20`). The line can fire again.

| Byte in the shared page | Written by | Meaning |
|---|---|---|
| `ready_for_interrupt_injection` | KVM | The guest can take an interrupt now |
| `if_flag` | KVM | The guest has interrupts enabled |
| `request_interrupt_window` | us | Exit as soon as the guest can take one |

**Idle.** When the kernel has nothing to do it executes `hlt`. That comes to us as an exit. We sleep until the timer's next tick, then inject it. If the guest halts with interrupts off, or with the timer masked, nothing can ever wake it, and that is the end of the run. A kernel that is told to power off on a board with no power switch does exactly this.

## 5. Time in M1: the one leak

The timer has to tick on something, and virtual time does not exist before M3. So in M1 the board is told the **host's** time.

There is a second problem. `KVM_RUN` returns only when the guest exits, and a guest that spins in a loop never does. So a host timer sends the CPU's thread a signal a thousand times a second. A signal makes `KVM_RUN` return early. The run loop looks at the clock and injects a tick if one is due.

This is the only nondeterminism M1 adds on purpose. All of it is in one file, `crates/detvm-kvm/src/host_clock.rs`, behind the two-method `Clock` trait of `detvm-core`. M3 replaces the file. The tests of the run loop already use a clock that moves only when told to.

## 6. Experiment E3: a 64-bit kernel with no local interrupt controller

**Question.** Every modern CPU has a second interrupt controller built in, the local APIC, and Linux prefers it. It has its own timer, which we would have to model as well. Does a 64-bit kernel boot without one, using only the 8259 pair?

**Answer: yes.** The kernel says so itself:

```
No local APIC present
APIC: disable apic facility
APIC disabled by BIOS
APIC: Keep in PIC mode(8259)
```

and `/proc/interrupts` shows the timer and the serial port on `XT-PIC`, the kernel's name for the 8259. The fallback in the design (KVM's in-kernel APIC) is not needed.

**What it took.** Clearing the APIC bit in the CPUID table is not enough. On the first boot the kernel read the local APIC's memory at `0xfee00020` anyway, and the run ended there. The reason: a real CPU reports the local APIC in CPUID for as long as it is switched on in a register (the APIC base register, bit 11), and KVM does the same. KVM rewrites that one CPUID bit from the register, whatever the table says, even when it has no APIC of its own (`kvm_update_cpuid_runtime` in `arch/x86/kvm/cpuid.c`). A new CPU has the bit on. So `detvm` now also switches the APIC off in that register, which is what firmware does on a board without one.

**`noapic` is not needed.** The design puts it on the command line. A boot without it gives the same result, because the kernel has no table in which to find the other kind of APIC. It stays on the default command line as a statement of intent.

## 7. The guest

**The kernel** is Linux 6.18.66, built in a container (`guest/kernel/build.sh`, needs Docker). The configuration is the kernel's own smallest one (`tinyconfig`) plus a short list in `guest/kernel/config.fragment`: 64-bit, one CPU, a serial console, an initramfs, and the file systems a shell script needs. The build fails if any line of the list did not make it into the final configuration, which caught three mistakes while writing it. The source is checked against its published checksum, and the build stamp is fixed, so the same sources give the same kernel: two builds here gave the same bytes (sha256 `a6738f12...aaa0559`, printed by the build script).

**The initramfs** is busybox and one script, `guest/initramfs/init`. It is written by our own small archive writer (`scripts/mkcpio.sh`), because the usual tool records inode numbers and file times, and guest input has to be the same bytes on every build.

**The command line:**

| Word | Why |
|---|---|
| `console=ttyS0` | Messages go to the serial port |
| `earlyprintk=serial,ttyS0` | So do the ones from before the console driver starts. Without this a boot that dies early is silent |
| `noapic` | See section 6 |
| `tsc=unstable` | Do not keep time by the CPU's time-stamp counter. Until M3 that counter is the host's. The kernel then keeps time by counting ticks |
| `random.trust_cpu=off` | Do not credit the CPU's random-number instruction |
| `panic=-1` | After a panic, reset at once. The reset ends the run |

`tsc=unstable` differs from the design, which wants `clocksource=tsc tsc=reliable`. That becomes right in M3, when the counter is ours.

## 8. A boot in numbers

One boot in the rig, with the default command line:

| Events | Kind |
|---|---|
| about 18,200 | all |
| 7,521 | writes to the console's data port (`0x3f8`), one per byte |
| 6,615 | "is the transmitter free?" before each byte (port `0x3fd`) |
| 1,890 | interrupt controller: masks, and "done" after each interrupt |
| 755 | reads of the stopwatch, while the kernel times the CPU (port `0x61`) |
| 469 | interrupts injected: 390 timer, 79 serial |
| 252 | halts, each one a wait for the next tick |
| 162 | "the guest can take an interrupt now" |

More than three quarters of all exits are the console. With `quiet` on the command line a boot is about 5,800 events.

The counts move a little from boot to boot (18,205 to 18,285 in seven boots), because the number of ticks a boot sees depends on how fast the host ran it.

The guest's own clock says it ran for about 1.5 seconds, one of them asleep.

## 9. The twin check: the baseline

`detvm twin --kernel ...` boots twice and compares every event, then the registers, the console and all of memory.

```
DIFFERENT: run 2 is not run 1. First difference: exit 1352: rip=0xffffffff8121b748 in port=0x42 size=1 data=cd  vs  rip=0xffffffff8121b748 in port=0x42 size=1 data=cf
The runs agree for their first 1352 events, of 18227 and 18217.
```

**Two boots agree for their first 1,352 events, of about 18,200.** The number was the same in five twin runs. The first difference is a read of the timer's counter 2, in the kernel function `native_calibrate_cpu_early`: the kernel is timing the CPU against the timer, and the timer runs on host time. Up to that read the two boots are the same, event for event. After it they also take their timer interrupts at different instructions.

With `quiet` the boots agree for 1,158 events of about 5,800, and part at the same read.

This is expected, and it is the point of the measurement. M2 removes what differs in the CPU's identity. M3 gives the timer virtual time, which should remove this first difference and every one after it.

The planted leak of M0 (`twin tsc`) still turns its check red, and the three guests that touch no clock (`hello`, `mmio`, `hello64`) are identical over ten runs.

## 10. Where it ran, and the results

Checked 2026-12-01 on an ARM Mac. The KVM checks ran in the QEMU rig: QEMU emulates an x86-64 CPU with AMD's virtualization, Alpine's Linux 6.18.66 runs inside with its KVM modules, and detvm's static binaries run against that `/dev/kvm`.

| Check | Where | Result |
|---|---|---|
| `cargo test --workspace` | Mac | 74 tests pass: the run loop with a scripted CPU and a test board, the boot tables, the ELF loader, each device |
| `cargo clippy`, for the Mac and for Linux x86-64 | Mac | No warnings |
| `guests/check.sh` | Mac | The four hand-assembled guests match clang's assembler |
| KVM tests | rig | 10 of 10 pass: 7 from M0, 3 for long mode |
| The `detvm` command | rig | 23 of 23 checks pass |
| Linux boots, runs the script, halts. Exit status 0 | rig | Pass |
| The date is 1 January 2026 | rig | Pass |
| `sleep 1` returns, and IRQ 0 has a count | rig | Pass: about 375 ticks in 1.5 seconds, which is 250 a second |
| A kernel with no initramfs panics, resets, and `detvm` exits 3 | rig | Pass |
| Twin boots differ, and the report says where | rig | Pass (section 9) |
| Twelve boots in a row | rig | 12 of 12 halt cleanly |
| Guest memory of 32, 64, 512 and 1024 MiB | rig | All boot. 24 MiB is refused with a clear message: the kernel does not fit |
| **Everything above, on the reference box** | Intel box | **Open** |

Three things the rig cannot show, to look at on the box:

- **Intel.** The rig exercises AMD's side of KVM. The APIC finding of section 6 is in code shared by both, but the boot has not run on VT-x.
- **Timing the CPU.** In the rig the kernel prints `tsc: Unable to calibrate against PIT`, because every look at the stopwatch is an exit, and exits are slow in an emulator. It then times its delay loop against the tick, which works. On a real CPU the calibration should succeed.
- **Speed.** A boot takes about 3 seconds in the rig, and the whole rig run 15. Those numbers mean nothing.

The rig's own kernel also logs `Unhandled WRMSR(0xc0010007)`: the guest kernel is probing for a performance counter, KVM refuses, and the guest goes on without (`Broken PMU hardware detected, using software events only`). Performance counters are M4's subject.

## 11. Decisions made while building

| Decision | Why |
|---|---|
| KVM stays hand-written. The rust-vmm crates are not used yet | The design composes detvm from `kvm-ioctls`, `kvm-bindings`, `vm-memory` and `linux-loader`, and M0 planned the move for M1. M1 needed three more calls and three bytes of the shared page, about 270 lines on top of M0's layer, which has build-time checks of every size and offset. The loader for `vmlinux` is under 200 lines and guest memory is one mapping. Swapping a working, tested layer for four dependencies would have cost more than it gave. **To revisit at M2,** where the lists of registers and structures get long and `kvm-bindings` starts to pay |
| The local APIC is switched off in the CPU, not only removed from CPUID | Section 6 |
| `tsc=unstable` on the M1 command line | Section 7 |
| The board has no power switch | "Halt with interrupts off" is a clean, unambiguous end, and it needs no device. A power-off device (ACPI) is a large thing to model for one bit |
| Exit status 3 for a guest that ended in another way | A script can tell "the guest panicked" (3) from "detvm could not run it" (2) and from "twin runs differ" (1) |
| The run loop takes its time from a `Clock` and its devices from a `Board` | Both are traits in `detvm-core`. The whole interrupt path is tested on a Mac, with a clock that moves only when told to |
| A halted CPU is never run again without an interrupt to deliver | Running it would make it continue past the `hlt` at a moment the host chose |
| The guest runs in bursts of 64 exits | Between bursts it is stopped. The console is copied out there, and snapshots and commands will go there later |
| The rig can run a script of ours inside the test machine (`RIG_SCRIPT`) | Every experiment in this write-up was one short script |

## 12. What M1 does not do

- **No determinism.** The CPU's identity is the host's (M2). Time is the host's (M3).
- **No input.** The serial port never receives.
- **No disk and no network** (M6).
- **No stopping a guest that spins without exits,** except by the 1 ms signal, which only exists to deliver ticks. Stopping at a chosen instruction is M5.
- **One CPU,** always.

## 13. Things to try

In the rig, with a script (`RIG_SCRIPT=my.sh scripts/qemu-rig/run.sh`). The guest is in `/rig/guest`, and `detvm` is `/rig/detvm`.

1. `detvm boot --kernel ... --initrd ... --trace 2> trace.txt`. Find the first `inject vector=0x30`. What did the kernel write to ports `0x20`, `0x21` and `0x43` before it?
2. Take `earlyprintk=serial,ttyS0` off the command line. How much of the log is gone, and where does the rest start?
3. Boot with no `--initrd`. Read the last lines. Which port does the kernel write to at the very end?
4. In `crates/detvm-kvm/src/machines.rs`, remove the call to `switch_off_local_apic`. Boot. This is the first failure of M1.
5. Boot with `--mem-mib 24`. Then find the address in the message in `guest/out/kernel-6.18.66/System.map`.
6. Change the date in `crates/detvm-devices/src/rtc.rs` and watch `date` in the guest follow.
