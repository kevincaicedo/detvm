# M1: Linux boots

Written 2026-12-01. What milestone M1 built, how it works, and what running it showed. **Closed 2026-12-02,** when it passed on the Intel reference box. Sections 1 to 9 describe the build and the runs in the QEMU rig. Section 10 has the run on the box and what it showed.

## 1. What M1 is

A Linux 6.18 kernel that we built boots inside `detvm`, runs a shell script as its first program, and halts. The kernel's console, its interrupt controller, its timer and its date all come from our own code, in user space. The kernel is not modified.

Nothing is deterministic yet. M1 proves that a real kernel accepts our machine, and it measures how far two boots agree before they part. That number is the baseline for M2 and M3.

**Where it ran:** first in the QEMU rig, which emulates an AMD CPU, and on 2026-12-02 on the Intel reference box, which closes the milestone (section 10). The numbers in sections 8 and 9 are the rig's. The box's are in section 10.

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

An address with no memory behind it is treated the same way: it reads as all ones, a write is dropped, and `detvm boot` lists the addresses at the end. On an Intel host this kernel touches none. On an AMD host it touches one (section 10). The exceptions are the addresses of the two interrupt controllers this board leaves out, the local APIC and the I/O APIC. An access there ends the run, because it means the guest was told about a controller that does not exist (section 6).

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

**The same on Intel.** The answer above came from the rig, on AMD's side of KVM. On the box the kernel prints the same four lines and uses `XT-PIC`, with and without `noapic`. With the call that switches the APIC off taken out, the boot ends at the same read of `0xfee00020`. So the finding holds on VT-x too, on the host's Linux 7.0.

## 7. The guest

**The kernel** is Linux 6.18.66, built in a container (`guest/kernel/build.sh`, needs Docker). The configuration is the kernel's own smallest one (`tinyconfig`) plus a short list in `guest/kernel/config.fragment`: 64-bit, one CPU, a serial console, an initramfs, and the file systems a shell script needs. The build fails if any line of the list did not make it into the final configuration, which caught three mistakes while writing it. The source is checked against its published checksum, and the build stamp is fixed, so the same sources give the same kernel: two builds here gave the same bytes (sha256 `a6738f12...aaa0559`, printed by the build script). On 2026-12-02 two more machines built it, the Intel box and GitHub's runner, both x86-64 where the first builds were on an ARM Mac. Both got the same checksum.

**The initramfs** is busybox and one script, `guest/initramfs/init`. It is written by our own small archive writer (`scripts/mkcpio.sh`), because the usual tool records inode numbers and file times, and guest input has to be the same bytes on every build. The build script prints its checksum too: `b810fb83...09d4682d` on the box, with busybox-static 1.37.0-r32.

One limit: busybox comes from Alpine's current stable release, whatever that is on the day of the build. When Alpine replaces the package, the initramfs changes. The printed package name and checksum show when that has happened. Pinning the package is still to do, and it matters from M2, where "same input, same run" becomes the claim.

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

One boot in the rig, with the default command line. The same table for the box is in section 10, and it looks different.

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

**In the rig, two boots agree for their first 1,352 events, of about 18,200.** The number was the same in five twin runs. On the box it is 1,542 to 1,576 events, at the same place in the kernel (section 10). The first difference is a read of the timer's counter 2, in the kernel function `native_calibrate_cpu_early`: the kernel is timing the CPU against the timer, and the timer runs on host time. Up to that read the two boots are the same, event for event. After it they also take their timer interrupts at different instructions.

With `quiet` the boots agree for 1,158 events of about 5,800, and part at the same read.

This is expected, and it is the point of the measurement. M2 removes what differs in the CPU's identity. M3 gives the timer virtual time, which should remove this first difference and every one after it.

The planted leak of M0 (`twin tsc`) still turns its check red, and the three guests that touch no clock (`hello`, `mmio`, `hello64`) are identical over ten runs.

## 10. Where it ran, and the results

Three places, in this order:

- **2026-12-01, an ARM Mac and the QEMU rig.** QEMU emulates an x86-64 CPU with AMD's virtualization, Alpine's Linux 6.18.66 runs inside with its KVM modules, and detvm's static binaries run against that `/dev/kvm`.
- **2026-12-02, the reference box.** An Intel i7-13700KF with VT-x, microcode 0x133, Ubuntu's Linux 7.0.0-44. This is the run that closes the milestone.
- **2026-12-02, GitHub's Linux runner,** in the first run of the CI job. A real AMD CPU, an EPYC 9V74, on Linux 7.0.0-1020-azure.

| Check | Mac and rig | Reference box |
|---|---|---|
| `cargo test --workspace` | 74 tests pass: the run loop with a scripted CPU and a test board, the boot tables, the ELF loader, each device | 78 pass. The four new ones are for the rule about empty addresses (below) |
| `cargo fmt`, `cargo clippy` for Linux x86-64 (and for the Mac, on the Mac), `cargo doc` | No warnings | No warnings |
| `guests/check.sh` | The four hand-assembled guests match clang's assembler | The same, with clang 21 |
| KVM tests | 10 of 10 pass in the rig: 7 from M0, 3 for long mode | 10 of 10 |
| The `detvm` command | 23 of 23 checks pass in the rig | 23 of 23 |
| Linux boots, runs the script, halts. Exit status 0 | Pass | Pass. 1.12 seconds a boot, one of them the script's sleep |
| The date is 1 January 2026 | Pass | Pass |
| `sleep 1` returns, and IRQ 0 has a count | Pass: about 375 ticks in 1.5 seconds, which is 250 a second | Pass: 256 ticks in 1.06 seconds |
| A kernel with no initramfs panics, resets, and `detvm` exits 3 | Pass | Pass |
| Twin boots differ, and the report says where | Pass: 1,352 events (section 9) | Pass: 1,542 to 1,576 events, in 15 twin runs |
| Boots in a row | 12 of 12 halt cleanly | 100 of 100 halt cleanly. 170 more, pinned to one core or another, all ran the script to its end |
| Guest memory of 32, 64, 512 and 1024 MiB | All boot. 24 MiB is refused with a clear message: the kernel does not fit | The same |
| The rig itself | Passes on the Mac | Passes on the box too, once its `tar` call was made portable. It gives the Mac's baseline, 1,352 events |

`scripts/test-kvm.sh` was run twice on the box, once with every process kept on the fast cores (`taskset -c 0-15`) and once left to the host's scheduler. Both runs passed every check, in under 6 seconds each.

### The run on the box

The script's output, without the trace lines of the flat guests (they are in the M0 write-up) and with the kernel's log folded away:

```
=== host
7.0.0-44-generic
model name	: 13th Gen Intel(R) Core(TM) i7-13700KF
microcode	: 0x133
vmx
=== tests
test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
test result: ok. 26 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.13s
test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.17s
=== the detvm command
guest initramfs: guest/out/initramfs.cpio (busybox-static-1.37.0-r32, 1040292 bytes, sha256 b810fb8320ad7bfaafc373a2c4f5227a211347fdcc6611ca1fbe464909d4682d)
ok: hello runs, with its trace
ok: hello is identical over 10 runs
ok: tsc differs between runs
ok: a write above memory ends the run
ok: the mmio guest is identical over 10 runs
ok: hello64 runs in long mode
ok: hello64 printed its line
ok: hello64 is identical over 10 runs
--- Linux boots, runs a program and halts
(the kernel's log and the script's output: see below)
detvm: the guest ended: halted
ok: Linux boots, runs a program and halts
ok: the kernel printed its banner
ok: the kernel found no local interrupt controller
ok: init ran
ok: the guest's date is the fixed one
ok: a one-second sleep ended
ok: timer interrupts arrived
ok: the script reached its end
ok: the kernel halted the machine
ok: detvm saw the halt
--- a kernel with no file system panics and resets
detvm: the guest ended: reset requested by the guest
ok: a kernel with no file system panics and resets
ok: the kernel panicked
ok: detvm saw the reset
--- two boots differ, as expected before M3
detvm: run 1: halted after 33981 events, rip=0xffffffff8121c9e4, 8020 bytes of serial output, fingerprint 47e6f1db58fc1136
detvm: run 2: halted after 33857 events, rip=0xffffffff8121c9e4, 8020 bytes of serial output, fingerprint 1e0a53aefef566b4
DIFFERENT: run 2 is not run 1. First difference: exit 1550: rip=0xffffffff8121b752 in port=0x42 size=1 data=e1  vs  rip=0xffffffff8121b752 in port=0x42 size=1 data=e0
The runs agree for their first 1550 events, of 33981 and 33857.
ok: two boots differ, as expected before M3
ok: the report counts the events the boots share
=== all checks passed
```

<details>
<summary>The whole console of that boot: the kernel's log, then the script</summary>

```
[    0.000000] Linux version 6.18.66 (detvm@detvm) (x86_64-linux-gnu-gcc (Debian 14.2.0-19) 14.2.0, GNU ld (GNU Binutils for Debian) 2.44) #1 PREEMPT Thu Jan  1 00:00:00 UTC 2026
[    0.000000] Command line: console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=unstable random.trust_cpu=off panic=-1
[    0.000000] Disabled fast string operations
[    0.000000] x86/CPU: Running old microcode
[    0.000000] BIOS-provided physical RAM map:
[    0.000000] BIOS-e820: [mem 0x0000000000000000-0x000000000009fbff] usable
[    0.000000] BIOS-e820: [mem 0x0000000000100000-0x0000000007ffffff] usable
[    0.000000] printk: legacy bootconsole [earlyser0] enabled
[    0.000000] NX (Execute Disable) protection: active
[    0.000000] APIC: Static calls initialized
[    0.000000] tsc: Fast TSC calibration using PIT
[    0.000000] tsc: Detected 3417.707 MHz processor
[    0.000097] last_pfn = 0x8000 max_arch_pfn = 0x400000000
[    0.000417] x86/PAT: PAT support disabled because CONFIG_X86_PAT is disabled in the kernel.
[    0.000925] x86/PAT: Configuration [0-7]: WB  WT  UC- UC  WB  WT  UC- UC
[    0.010521] Using GB pages for direct mapping
[    0.010785] Incomplete global flushes, disabling PCID
[    0.010834] RAMDISK: [mem 0x07f02000-0x07ffffff]
[    0.011441] Zone ranges:
[    0.011599]   DMA32    [mem 0x0000000000001000-0x0000000007ffffff]
[    0.011969]   Normal   empty
[    0.012143] Movable zone start for each node
[    0.012402] Early memory node ranges
[    0.012617]   node   0: [mem 0x0000000000001000-0x000000000009efff]
[    0.012993]   node   0: [mem 0x0000000000100000-0x0000000007ffffff]
[    0.013370] Initmem setup node 0 [mem 0x0000000000001000-0x0000000007ffffff]
[    0.013806] On node 0, zone DMA32: 1 pages in unavailable ranges
[    0.015374] On node 0, zone DMA32: 97 pages in unavailable ranges
[    0.015751] No local APIC present
[    0.015948] APIC: disable apic facility
[    0.016193] APIC: Switched APIC routing to: noop
[    0.016487] CPU topo: Max. logical packages:   1
[    0.016762] CPU topo: Max. logical dies:       1
[    0.017038] CPU topo: Max. dies per package:   1
[    0.017318] CPU topo: Max. threads per core:   1
[    0.017597] CPU topo: Num. cores per package:     1
[    0.017887] CPU topo: Num. threads per package:   1
[    0.018177] CPU topo: Allowing 1 present CPUs plus 0 hotplug CPUs
[    0.018547] [mem 0x08000000-0xffffffff] available for PCI devices
[    0.018914] clocksource: refined-jiffies: mask: 0xffffffff max_cycles: 0xffffffff, max_idle_ns: 7645519600211568 ns
[    0.019576] Kernel command line: console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=unstable random.trust_cpu=off panic=-1
[    0.020264] tsc: Marking TSC unstable due to boot parameter
[    0.020614] printk: log buffer data + meta data: 131072 + 458752 = 589824 bytes
[    0.021147] Dentry cache hash table entries: 16384 (order: 5, 131072 bytes, linear)
[    0.021656] Inode-cache hash table entries: 8192 (order: 4, 65536 bytes, linear)
[    0.022130] Built 1 zonelists, mobility grouping on.  Total pages: 32670
[    0.022517] mem auto-init: stack:all(zero), heap alloc:off, heap free:off
[    0.023203] SLUB: HWalign=64, Order=0-1, MinObjects=0, CPUs=1, Nodes=1
[    0.023697] rcu: Preemptible hierarchical RCU implementation.
[    0.024022] rcu: RCU calculated value of scheduler-enlistment delay is 25 jiffies.
[    0.024460] NR_IRQS: 4352, nr_irqs: 24, preallocated irqs: 16
[    0.025011] rcu: srcu_init: Setting srcu_struct sizes based on contention.
[    0.025455] clocksource: jiffies: mask: 0xffffffff max_cycles: 0xffffffff, max_idle_ns: 7645041785100000 ns
[    0.026065] printk: legacy console [ttyS0] enabled
[    0.026065] printk: legacy console [ttyS0] enabled
[    0.026615] printk: legacy bootconsole [earlyser0] disabled
[    0.026615] printk: legacy bootconsole [earlyser0] disabled
[    0.027246] APIC disabled by BIOS
[    0.027480] APIC: Keep in PIC mode(8259)
[    0.027739] Calibrating delay loop (skipped), value calculated using timer frequency.. 6835.41 BogoMIPS (lpj=13670828)
[    0.028451] [Firmware Bug]: CPU   0: APIC ID mismatch. CPUID: 0x0009 APIC: 0x0000
[    0.028900] Disabled fast string operations
[    0.029181] Last level iTLB entries: 4KB 0, 2MB 0, 4MB 0
[    0.029509] Last level dTLB entries: 4KB 0, 2MB 0, 4MB 0, 1GB 0
[    0.029857] CPU: Intel 06/b7 (family: 0x6, model: 0xb7, stepping: 0x1)
[    0.030244] mitigations: Enabled attack vectors: SMT mitigations: off
[    0.030623] Speculative Store Bypass: Vulnerable
[    0.030895] Spectre V2 : Vulnerable
[    0.031103] Register File Data Sampling: Vulnerable
[    0.031392] VMSCAPE: Vulnerable
[    0.031750] Spectre V1 : Vulnerable: __user pointer sanitization and usercopy barriers only; no swapgs barriers
[    0.032352] x86/fpu: Supporting XSAVE feature 0x001: 'x87 floating point registers'
[    0.032835] x86/fpu: Supporting XSAVE feature 0x002: 'SSE registers'
[    0.033232] x86/fpu: Supporting XSAVE feature 0x004: 'AVX registers'
[    0.033635] x86/fpu: Supporting XSAVE feature 0x800: 'Control-flow User registers'
[    0.034105] x86/fpu: Supporting XSAVE feature 0x1000: 'Control-flow Kernel registers (KVM only)'
[    0.034656] x86/fpu: xstate_offset[2]:  576, xstate_sizes[2]:  256
[    0.035041] x86/fpu: xstate_offset[11]:  832, xstate_sizes[11]:   16
[    0.035444] x86/fpu: xstate_offset[12]:  848, xstate_sizes[12]:   24
[    0.035744] x86/fpu: Enabled xstate features 0x1807, context size is 872 bytes, using 'compacted' format.
[    0.036745] pid_max: default: 32768 minimum: 301
[    0.037072] Mount-cache hash table entries: 512 (order: 0, 4096 bytes, linear)
[    0.037538] Mountpoint-cache hash table entries: 512 (order: 0, 4096 bytes, linear)
[    0.038425] Performance Events: unsupported CPU family 6 model 183 no PMU driver, software events only.
[    0.039059] signal: max sigframe size: 1360
[    0.039355] rcu: Hierarchical SRCU implementation.
[    0.039743] rcu: 	Max phase no-delay instances is 1000.
[    0.040148] Memory: 117612K/130680K available (3517K kernel code, 742K rwdata, 560K rodata, 524K init, 752K bss, 12188K reserved, 0K cma-reserved)
[    0.041032] devtmpfs: initialized
[    0.041360] posixtimers hash table entries: 512 (order: 0, 4096 bytes, linear)
[    0.041819] futex hash table entries: 256 (6144 bytes on 1 NUMA nodes, total 6 KiB, linear).
[    0.042517] clocksource: Switched to clocksource refined-jiffies
[    0.043072] Unpacking initramfs...
[    0.043781] platform rtc_cmos: registered platform RTC device (no PNP device found)
[    0.044370] workingset: timestamp_bits=62 max_order=15 bucket_order=0
[    0.044781] Serial: 8250/16550 driver, 1 ports, IRQ sharing disabled
[    0.045269] serial8250: ttyS0 at I/O 0x3f8 (irq = 4, base_baud = 115200) is a 16550A
[    0.046017] Freeing initrd memory: 1016K
[    0.046340] microcode: Current revision: 0x00000001
[    0.048081] Freeing unused kernel image (initmem) memory: 524K
[    0.048284] Write protecting the kernel read-only data: 6144k
[    0.048894] Freeing unused kernel image (text/rodata gap) memory: 576K
[    0.050217] Freeing unused kernel image (rodata/data gap) memory: 1488K
[    0.050451] Run /init as init process
DETVM-GUEST: init is running
Linux (none) 6.18.66 #1 PREEMPT Thu Jan  1 00:00:00 UTC 2026 x86_64 Linux
DETVM-GUEST: date 2026-01-01
DETVM-GUEST: sleeping one second
DETVM-GUEST: awake
DETVM-GUEST: interrupts
           CPU0
  0:        256   XT-PIC      timer
  2:          0   XT-PIC      cascade
  4:         27   XT-PIC      ttyS0
NMI:          0   Non-maskable interrupts
LOC:          0   Local timer interrupts
SPU:          0   Spurious interrupts
PMI:          0   Performance monitoring interrupts
IWI:          0   IRQ work interrupts
RTR:          0   APIC ICR read retries
ERR:          0
MIS:          0
DETVM-GUEST: done
[    1.055830] reboot: Power off not available: System halted instead
```

</details>

### The three things the rig could not show

**Intel.** The boot works on VT-x. The kernel names the CPU (`CPU: Intel 06/b7`), says `No local APIC present`, and runs on `XT-PIC`. Nothing in `detvm` had to change for Intel.

**Timing the CPU.** It succeeds. Early in boot the kernel measures the speed of the CPU's time-stamp counter against our timer:

```
tsc: Fast TSC calibration using PIT
tsc: Detected 3417.707 MHz processor
```

The host's own figure for this CPU is 3417.600 MHz. Over 100 boots pinned to the fast cores the guest measured between 3416.3 and 3417.9 MHz, so our timer, running on host time, is right to within 0.04%. In the rig this measurement failed (`tsc: Unable to calibrate against PIT`), because every look at the timer is an exit and exits are slow in an emulator.

The kernel has a fast way and a slow way to take this measurement, and which one it ends up with is decided by host timing:

| What happens | How often, in 100 boots pinned to fast cores | Events in the boot |
|---|---|---|
| The fast way succeeds: about 17,000 reads of the timer's counter 2 (port `0x42`) | 95 | about 34,000 |
| The fast way gives up at its first step. The slow way follows: about 11,000 reads of the stopwatch bit (port `0x61`) | 5 | about 29,000 |
| The fast way runs its full course and fails, then the slow way | 0. It happens when the boot is traced, 6 times in 30 | about 43,000 |

So on the box a boot is not "about 18,200 events" as in the rig. It is one of three sizes, and more than half of a boot's events are the kernel looking at the timer. With `quiet` a boot is 15,400 to 30,300 events.

One traced boot on a fast core, with the fast way succeeding:

| Events | Kind |
|---|---|
| 34,642 | all |
| 17,096 | reads of the timer's counter 2, while the kernel times the CPU (port `0x42`) |
| 7,937 | writes to the console's data port (`0x3f8`), one per byte |
| 7,032 | "is the transmitter free?" before each byte (port `0x3fd`) |
| 1,369 | interrupt controller: masks, and "done" after each interrupt |
| 337 | interrupts injected: 258 timer, 79 serial |
| 252 | halts, each one a wait for the next tick |
| 85 | "the guest can take an interrupt now" |

Tracing itself changes these numbers. A traced exit costs one more system call, which slows the guest's looks at the timer, and that is why the third row of the table above appears only in traced boots. Until time is virtual, the trace disturbs what it measures.

**Speed.** One boot takes 1.12 seconds of wall time, and the script sleeps for one second of that. The kernel starts the script 0.05 seconds into its own clock. The whole boot uses about 0.12 seconds of CPU time, the guest's included. The complete `scripts/test-kvm.sh`, with four Linux boots in it, takes under 6 seconds.

### The baseline on the box

Two boots agree for their first **1,542 to 1,576 events**, of 28,000 to 43,600. In 15 twin runs: 1,542 once, 1,544 four times, 1,546 twice, 1,548 three times, 1,550 three times, 1,556 and 1,576 once each. With `quiet`: 1,350 to 1,362.

The first difference is in the same place as in the rig: a read of the timer's counter 2 in `native_calibrate_cpu_early`. The count is higher than the rig's 1,352 because this kernel prints a few more lines first on an Intel CPU, and every byte is two events.

It is a range and not one number for a reason that is itself about time. The counter counts down once every 0.84 microseconds. In the rig an exit is slow and uneven, so the very first read already differs between two boots. On the box an exit takes a few microseconds and they are very regular, so the first reads return the same bytes, and the two boots drift apart a few reads later.

### What else the box showed

None of these stops M1. Each one is a way the host still shows through, and a line of work for M2.

- **The guest takes a different path on a small core.** The i7-13700KF has eight fast cores and eight small ones. On a small core the kernel's fast timing never succeeded (0 of 20 boots), it always fell back to the slow way, and it measured a slightly lower speed (3415.2 to 3416.8 MHz). An exit costs more there: two million port writes from a flat guest, traced, took 5.0 seconds on a fast core and 13.5 on a small one. M1 does not choose a core: the host's scheduler does. The design keeps virtual CPUs on fast cores (DESIGN §19). Until `detvm` does that itself, `taskset -c 0-15` does.
- **The guest can tell which core it started on.** The kernel logs `[Firmware Bug]: CPU 0: APIC ID mismatch. CPUID: 0x0009 APIC: 0x0000`, with a different number on each core: `0x00`, `0x08`, `0x09`, `0x18`, `0x40` and `0x48` were all seen. KVM's list of supported CPUID answers carries the number of the core that asked for it, and M1 hands that list to the guest unchanged.
- **The guest reads microcode revision 1,** where the host has `0x133`. That is KVM's default answer. The kernel takes it seriously: it logs `x86/CPU: Running old microcode`, and it turns one CPU feature off (`Incomplete global flushes, disabling PCID`), a workaround it applies to this CPU model below a certain microcode version.
- **`Disabled fast string operations`.** A new KVM CPU has the "fast strings" bit of a configuration register off. The kernel then stops using the CPU's quick memory-copy instructions.
- **No performance counters.** `Performance Events: unsupported CPU family 6 model 183 no PMU driver`. KVM offers a guest no counters on a CPU with two kinds of core (`kvm.enable_pmu` reads `N` on this host). M4 counts guest instructions from the host side, so this is expected, and it is one thing less to hide.

The last three are each a register M2 has to decide on: a fixed value, or the guest's own writes.

### A real AMD CPU, and one change it forced

The CI job's first run was also detvm's first run on a real AMD CPU. The KVM tests and the flat-guest checks passed. The Linux boot did not:

```
detvm: the guest ended: read from unmapped address 0xfed803c0
```

**Cause.** M1's guest sees the host's CPUID, so on that runner the kernel saw an AMD Zen CPU. Late in boot, the kernel's AMD code reads a register of AMD's chipset that holds the reason for the last reset (`print_s5_reset_status_mmio`). Our board has no such chipset, and `detvm` ended the run at any access to an address with nothing behind it. The rig never showed this, because the CPU it emulates by default is an older AMD model (family 6) that the kernel does not treat as Zen.

**Reproduced** in the rig, which can now emulate other CPUs: `RIG_CPU='EPYC,+svm' scripts/qemu-rig/run.sh` failed in the same way.

**The change.** On the board that boots Linux, an address with no memory and no device now behaves as it does on a PC, and as an I/O port already did here: a read gives all ones, a write is dropped, and the address is remembered and listed at the end of the boot. The kernel takes all ones to mean "no such register" and carries on. With the change the rig passes on the emulated Zen CPU, 10 of 10 and 23 of 23, and `detvm` reports:

```
detvm: addresses outside memory the guest touched, which read as all ones: 0xfed803c0
```

Two things stay as they were. A flat guest still ends its run at such an access: that is what M0's `mmio` guest is for. And the two interrupt controllers the board leaves out on purpose (the local APIC's page and the I/O APIC's) still end the run, because a guest that reaches for them was told by the CPU that they exist, and that is a mistake in the monitor. Section 6's failure still looks the same: checked on the box, by taking out the call that switches the APIC off.

**Not yet shown:** the boot on the real AMD CPU itself. The next run of the CI job is that test. AMD hosts are outside the design's goals, but the rig and the CI runner are both AMD, so the boot has to keep working there.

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
| An address nothing answers reads as all ones and is remembered. The run goes on (2026-12-02) | Until then any such access ended the run, which stopped the boot on every AMD Zen host (section 10). All ones is what a PC returns, it is what the board already did for ports, and kernels read it as "not there". The cost: a guest that probes for hardware no longer stops at the probe, so the list at the end of the boot is the place to look |
| The local APIC's and the I/O APIC's addresses still end the run | These two are left out on purpose: the CPU reports no local APIC, and no table describes an I/O APIC. A guest that goes there anyway shows a mistake in the monitor, and ending the run names it. This is how E3's finding was made |
| A flat guest still ends its run at an access outside memory | M0's board is a CPU, memory and one port. Nothing changed for it, and M0's check 6 reads as before |
| The rig takes the CPU to emulate (`RIG_CPU`) | The default CPU is not one a kernel treats as modern AMD. `EPYC,+svm` is, and it reproduced the CI failure on the box in half a minute |

## 12. What M1 does not do

- **No determinism.** The CPU's identity is the host's (M2). Time is the host's (M3).
- **No input.** The serial port never receives.
- **No disk and no network** (M6).
- **No stopping a guest that spins without exits,** except by the 1 ms signal, which only exists to deliver ticks. Stopping at a chosen instruction is M5.
- **No choice of core.** The virtual CPU runs wherever the host's scheduler puts it, and the guest's path depends on it (section 10). Keeping it on a fast core is the design's rule, and is not in `detvm` yet.
- **One CPU,** always.

## 13. Things to try

On the box, run `target/release/detvm` directly, with the guest in `guest/out`. On any other machine, use the rig with a script (`RIG_SCRIPT=my.sh scripts/qemu-rig/run.sh`): there the guest is in `/rig/guest`, and `detvm` is `/rig/detvm`.

1. `detvm boot --kernel ... --initrd ... --trace 2> trace.txt`. Find the first `inject vector=0x30`. What did the kernel write to ports `0x20`, `0x21` and `0x43` before it?
2. Take `earlyprintk=serial,ttyS0` off the command line. How much of the log is gone, and where does the rest start?
3. Boot with no `--initrd`. Read the last lines. Which port does the kernel write to at the very end?
4. In `crates/detvm-kvm/src/machines.rs`, remove the call to `switch_off_local_apic`. Boot. This is the first failure of M1, and it looks the same on Intel and on AMD.
5. Boot with `--mem-mib 24`. Then find the address in the message in `guest/out/kernel-6.18.66/System.map`.
6. Change the date in `crates/detvm-devices/src/rtc.rs` and watch `date` in the guest follow.
7. On the box, boot with `taskset -c 16` in front, then with `taskset -c 0`. Compare the lines that start with `tsc:` and the count of timer interrupts.
8. `RIG_CPU='EPYC,+svm' scripts/qemu-rig/run.sh`. Read the last line `detvm` prints before "the guest ended". Which register is at that address on a real AMD board?
