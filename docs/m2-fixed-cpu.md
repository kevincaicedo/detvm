# M2: a fixed CPU

Written 2026-12-02. What milestone M2 built, how it works, and what running it showed. **Closed 2026-12-02** on the Intel reference box. Section 10 goes through the milestone's six checks one by one.

## 1. What M2 is

The guest now sees the same CPU on every run, on every core and on every host: one fixed description, fixed answers from the registers that tell the truth about the machine, no hardware random numbers, no performance counters. The kernel's own random numbers start from a seed that we give it.

M2 also makes determinism measurable. `detvm twin` hashes the whole machine every 100 exits, keeps both traces, and reports what differs and where.

Two boots are still not identical. Time is the host's until M3. What M2 claims is narrower, and section 10 shows it: **everything that still differs between two boots comes from time.**

One real bug was found on the way, by the new harness, and fixed: an interrupt could be lost when it met a fault (section 9).

## 2. What a CPU tells a program about itself

Four ways, and what each showed the guest in M1:

| Way | What it is | What M1's guest saw |
|---|---|---|
| `CPUID` | An instruction that answers questions about the CPU: maker, model, features, caches, cores | The host's own answers, as KVM offers them |
| Model-specific registers (MSRs) | Thousands of numbered registers, read with `rdmsr` and written with `wrmsr`. Some belong to the program. Many report the machine: clock, temperature, microcode, power | KVM's defaults, some of them the host's values |
| Performance counters | Counters of instructions, cache misses and more, read with `rdpmc` | None. KVM offers none on a CPU with two kinds of core |
| `RDRAND`, `RDSEED` | Instructions that return random numbers from a hardware source | Real random numbers |

**Step 1 of the milestone: what differs between cores.** `detvm cpu --host` prints the table KVM offers. On this CPU it depends on the core that asks:

| Leaf | Fast core 0 | Fast core 2 | Small core 16 | What it is |
|---|---|---|---|---|
| `1`, `ebx` top byte | `0x00` | `0x08` | `0x40` | The number of the core's interrupt controller |
| `0xB` and `0x1F`, `edx` | `0x00` | `0x08` | `0x40` | The same number again |
| `4`, sub-leaves 0 to 2 | 48 KiB data cache, 2 MiB second level | the same | 32 KiB data cache, 4 MiB second level | Cache sizes |
| `0x80000006`, `ecx` | `0x08007040` | the same | `0x10008040` | The second-level cache again |

So with the host's table a guest can tell which core it started on, and which kind. A Linux guest booted that way on core 0 and on core 16 (`--leak host-cpuid`) differed in 9 of the 77 lines of `/proc/cpuinfo` and its CPUID dump: the measured speed, the interrupt controller number and the caches. The dumps of a fast and a small core are kept as test data in `crates/detvm-boot/testdata/`.

## 3. The fixed CPUID table

The code is `crates/detvm-boot/src/cpuid.rs`. `detvm cpu` prints the table and everything in section 4.

**Who the CPU says it is.** The reference CPU, minus what cannot be made the same everywhere:

| Field | Value |
|---|---|
| Maker | `GenuineIntel` |
| Family, model, stepping | 6, `0xB7`, 1 (Raptor Lake) |
| Name | `13th Gen Intel(R) Core(TM) i7-13700KF` |
| Logical CPUs | 1. Interrupt controller number 0 |
| Caches | Those of a fast core, shared with nobody |
| Addresses | 39 bits physical, 48 bits virtual |
| Clock | 1 GHz. Leaf `0x15` says ratio 1/1 of a 1,000,000,000 Hz crystal, leaf `0x16` says 1000 MHz |
| Last basic leaf | `0x20`, as on the real CPU. Last extended leaf `0x80000008` |

**Features.** The table is built from a list of 73 named features, so every bit has a name and a test:

```
fpu vme de pse tsc msr pae cx8 sep pge cmov pat pse36 clflush mmx fxsr sse sse2 ss
pni pclmulqdq ssse3 fma cx16 pcid sse4_1 sse4_2 movbe popcnt aes xsave avx f16c
fsgsbase bmi1 avx2 fdp_excptn_only smep bmi2 erms invpcid zero_fcs_fds adx smap
clflushopt clwb sha_ni umip gfni vaes vpclmulqdq rdpid movdiri movdir64b fsrm serialize
avx_vnni fsrs xsaveopt xsavec xgetbv1 lahf_lm abm 3dnowprefetch syscall nx pdpe1gb
rdtscp lm, the three XSAVE register sets (x87, SSE, AVX), and "invariant TSC"
```

**What is hidden, and why.** Everything the host's table has and the fixed one has not:

| Hidden | Why |
|---|---|
| `rdrand`, `rdseed` | Hardware randomness. Section 6 |
| `hypervisor`, and the leaves at `0x40000000` | They name KVM and offer its clock and other services, which run on host time |
| `apic`, `x2apic`, `tsc_deadline_timer`, the topology leaves `0xB` and `0x1F` | The board has no local interrupt controller (M1) |
| `tsc_adjust` | A register that shifts the time-stamp counter. Time is M3 |
| `mce`, `mca`, `mtrr` | Machine-check and memory-type registers describe the host's hardware |
| `vmx` | No virtual machines inside the guest |
| The thermal and power leaf (`6`), the performance-counter leaf (`0xA`) | Read zero. Temperature and counters are the host's |
| The leaf for two kinds of core (`0x1A`) | Reads zero. The guest has one kind |
| Speculation controls (`spec_ctrl`, `stibp`, `ssbd`, `md_clear`, `flush_l1d`, `arch_capabilities`) | Each is backed by a register that is not the guest's own. The kernel falls back to its software protections. See section 13 |
| `pku`, `waitpkg`, `cet_ss`, `cet_ibt`, `xsaves` | Not needed, and each brings registers or state to keep the same |
| TSX | The 13700KF has none |

**A leaf the CPU does not have.** An Intel CPU answers a question about a leaf beyond its last one as if the last basic leaf had been asked. `cpuid::answer` models that rule, and a test compares it with what a guest really reads. The first version of the table ended at leaf `0x16`, the speed. A guest that asked for a hypervisor's leaf (`0x40000000`) or for the two-kinds-of-core leaf then read `1000, 1000, 100`: the speed. The table now runs to leaf `0x20` like the real CPU, with zero in every leaf after `0x16`, so each of those questions reads zero.

**What KVM changes afterwards.** KVM rewrites a few answers while the guest runs. So the test compares the table with what a guest reads, not with what was set. The flat guest `cpuid` prints every leaf right after reset, and a program in the Linux guest (`/cpuid`, built from `bins/guest-cpuid`) prints the same lines once the kernel is up. They differ in three numbers, all of which follow the guest's own registers:

| Leaf | After reset | Under Linux | Why |
|---|---|---|---|
| `1`, `ecx` | `0x36da3203` | `0x3eda3203` | Bit 27, "the system uses XSAVE", follows the guest's `CR4` |
| `0xD` sub-leaf 0, `ebx` | `0x240` | `0x340` | The size of the area for the register sets switched on now: the kernel switched AVX on |
| `0xD` sub-leaf 1, `ebx` | `0x240` | `0x340` | The same, for the compact layout |

**Another host.** A host may lack a feature of the fixed CPU. `fit_to_host` takes such features out and `detvm` says which, once, on standard error. On the reference CPU nothing is missing, and a test fails if that changes. Section 11 has what the emulated AMD CPU lacks.

## 4. Model-specific registers

**The mechanism.** `KVM_X86_SET_MSR_FILTER` gives KVM a list of registers the guest may reach, with everything else denied. `KVM_CAP_X86_USER_SPACE_MSR` then turns each denied access into an exit to the monitor (`KVM_EXIT_X86_RDMSR`, `KVM_EXIT_X86_WRMSR`). The monitor answers with a value or with a fault, and a fault reaches the guest as the same exception a real CPU raises for a register it does not have.

**Reached directly: 13 registers.** Each is a pure function of the guest's own writes. The reason for each is one line in `crates/detvm-core/src/msr.rs`:

| Number | Name | Why it is the guest's own |
|---|---|---|
| `0x174`-`0x176` | `IA32_SYSENTER_CS`, `_ESP`, `_EIP` | Where the `SYSENTER` instruction goes. The guest writes them, the CPU uses them |
| `0x277` | `IA32_PAT` | How page-table bits choose a caching type. A fixed value after reset |
| `0xc0000080` | `IA32_EFER` | Long mode and no-execute. A kernel cannot enter 64-bit mode without it |
| `0xc0000081`-`0xc0000084` | `IA32_STAR`, `_LSTAR`, `_CSTAR`, `_FMASK` | Where the `SYSCALL` instruction goes, and the flags it clears |
| `0xc0000100`-`0xc0000102` | `IA32_FS_BASE`, `_GS_BASE`, `_KERNEL_GS_BASE` | Where two segments start. Thread pointers and the kernel's per-CPU data live there |
| `0xc0000103` | `IA32_TSC_AUX` | A number the kernel stores for `RDTSCP` and `RDPID` to return |

**Answered by the monitor: 4 registers.**

| Number | Name | A read gives | A write | Why |
|---|---|---|---|---|
| `0x17` | `IA32_PLATFORM_ID` | `0x4000000000000` | faults | Linux reads it before it looks for a microcode update. The host's value names the host's board |
| `0x3a` | `IA32_FEATURE_CONTROL` | `1`: locked, nothing enabled | faults | Linux reads it on every Intel CPU. A locked register faults on a write on real hardware too |
| `0x8b` | `IA32_BIOS_SIGN_ID` | microcode revision `0x133` | is ignored | Shown in `/proc/cpuinfo`, and used to decide which CPU bugs apply. The kernel writes zero before it reads, as the manual says to |
| `0x1a0` | `IA32_MISC_ENABLE` | `0x1801`: fast strings on, two debug features absent | faults | Linux reads it on every Intel CPU. The host's value shows how its firmware set the machine up |

**Everything else faults,** read or written. That includes the time-stamp counter read as a register (`0x10`), the registers that count time at two speeds (`0xe7`, `0xe8`), the temperature (`0x19c`), the speed in use (`0x198`), the interrupt controller's base (`0x1b`) and the clock KVM offers its guests (`0x4b564d01`).

**What Linux touched.** Step 3 of the milestone: boot with everything denied and decide on each register the kernel asks for. `detvm boot` lists them at the end. One boot:

| Register | Accesses | Outcome |
|---|---|---|
| `0x17` | 2 reads | fixed value |
| `0x3a` | 1 read | fixed value |
| `0x8b` | 4 writes, 4 reads | write ignored, fixed value |
| `0x1a0` | 5 reads | fixed value |
| `0x1b` interrupt controller base | 1 read | fault. The CPU says it has no such controller |
| `0x34` count of system-management interrupts | 1 read | fault |
| `0x140` | 1 read | fault |
| `0x64e` a measure of work done | 1 read | fault |

The kernel reads the last four in a way that expects a fault, and prints nothing about it. So they have no rule: a rule would be one more number to keep fixed. That is 16 reads and 4 writes a boot, of about 23,150 exits.

What the fixed values changed in the kernel's log, against M1's boot on the same box:

| M1 | M2 |
|---|---|
| `tsc: Fast TSC calibration using PIT`, `Detected 3417.707 MHz` | `tsc: Detected 1000.000 MHz processor`. The kernel reads its speed from CPUID and measures nothing |
| `[Firmware Bug]: CPU 0: APIC ID mismatch. CPUID: 0x0009 APIC: 0x0000` | gone |
| `x86/CPU: Running old microcode`, and PCID switched off | `microcode: Current revision: 0x00000133`, PCID in use |
| `Disabled fast string operations` | gone |
| `CPU: Intel 06/b7` | `CPU: 13th Gen Intel(R) Core(TM) i7-13700KF` |

The measuring was most of M1's boot: about 17,000 reads of the timer's counter. Without it a boot is one size, where M1's had three.

## 5. No performance counters

`KVM_CAP_PMU_CAPABILITY` with `KVM_PMU_CAP_DISABLE` switches the virtual counters off for the VM. On the reference box there is nothing to switch off: KVM gives guests no counters on a CPU with two kinds of core (`kvm.enable_pmu` reads `N`). `detvm` handles both and the test says which it met. Either way `rdpmc` faults in the guest, the counter leaf of CPUID reads zero, and the counter registers are denied like the rest.

M4 counts the guest's instructions from the host side. The guest never sees a counter.

## 6. Randomness

**The instructions.** `RDRAND` and `RDSEED` are not in the table. On an Intel host, KVM then makes both fault. The flat guest `rand` executes each with a fault handler installed, and prints what happened:

```
rdrand: fault
rdseed: fault
```

**On an AMD host this cannot be done.** AMD's virtualization has no way to intercept the two instructions. They stay hidden in CPUID, and a guest that executes them anyway gets hardware random numbers. `detvm` says so when it starts on such a host, and the tests name which case they met. AMD hosts are outside what detvm promises (DESIGN §3). The rig and the CI runner are AMD, which is why this matters for the tests.

**The seed.** `--seed N` (default 0) is where all of a run's randomness comes from. A use takes its bytes from the seed and a sentence that names the use, with BLAKE3's key derivation (`Seed::bytes_for`), so two uses never share bytes.

The kernel gets 32 bytes that way. They travel in the boot parameters, as a `setup_data` entry of type `SETUP_RNG_SEED` at guest address `0xc000`, linked from offset `0x250` of the zero page. The kernel mixes the entry into its pool, counts it as full entropy, and wipes it. The command line says `random.trust_cpu=off`.

With the entry the kernel's first log lines include:

```
[    0.000000] random: crng init done
```

Without it (`--no-rng-seed`) that line is nowhere in the log, and the boot still ends normally. That is check 3.

The kernel also stirs readings of the clock into its pool. So what it hands out cannot repeat before time is virtual, and the end of section 10 shows exactly that. "Same seed, same random bytes" is a check for M3. The virtio random-number device follows in M6.

**The date** is still 1 January 2026, 00:00:00, and a check reads it back from the guest.

## 7. One core for one guest

`detvm` now puts the thread that runs the guest on one CPU and keeps it there (`sched_setaffinity`). It chooses one CPU per physical core, and on a CPU with two kinds only fast cores, which the kernel lists in `/sys/devices/cpu_core/cpus`. `detvm cores` prints the choice. On the box: `0 2 4 6 8 10 12 14`.

Run *k* of a twin check goes to entry *k* of that list, so twin runs are on different cores by default. `--cpu 2,6` chooses by hand.

**A finding: the two kinds of core are not the same CPU to a guest.** The state hash covers the floating-point and vector registers as `KVM_GET_XSAVE2` returns them. For the 15-byte `hello` guest, which touches none of them:

| Runs on | Result |
|---|---|
| Two fast cores | identical, fingerprint `e6b55167f13171f6` |
| Two small cores | identical, fingerprint `cc9cac6f39223e7b` |
| A fast core and a small core | **different**: `floating-point and vector registers: XSTATE_BV, the groups of registers in use` |

`XSTATE_BV` is a word in the save area in which the CPU marks which groups of registers are in use. After the same guest it reads 0 on a fast core and 3 on a small core. A guest can read that word (`XGETBV` with `ecx` = 1, or the area that `XSAVEOPT` and `XSAVEC` write), so this is a difference a guest can see, and no table hides it. It is the reason behind the design's rule that guests run on fast cores only (DESIGN §19), found here by the hash and not by reading a manual.

The CPUID table and `/proc/cpuinfo` are the same on a small core (section 10, check 1). `detvm` prints a note when it is told to use one.

## 8. The twin-run harness

**The state hash.** Every 100 exits (`--checkpoint-every`), and at the end, the machine's state is read and hashed, one BLAKE3 hash per piece:

| Piece | From |
|---|---|
| general registers | `KVM_GET_REGS` |
| segment and control registers | `KVM_GET_SREGS` |
| debug registers | `KVM_GET_DEBUGREGS` |
| floating-point and vector registers | `KVM_GET_XCRS`, `KVM_GET_XSAVE2` |
| model-specific registers | `KVM_GET_MSRS`, for the 13 registers of section 4 |
| pending events | `KVM_GET_VCPU_EVENTS` |
| board clock, timer chip, interrupt controller, serial port, date clock | the devices |
| memory | all of guest memory. At the end only: hashing it at every point needs dirty tracking (M7) |

A test changes one register of each kind with one instruction and checks that exactly that piece's hash changes.

**Named fields.** A piece is a run of bytes with names for its parts. The names take no part in the hash. When two machines differ at the end, the report names the field: `cr3`, not "the control registers".

**The comparison.** `detvm twin` runs the guest N times and compares each run with the first: the traces, the state hashes, how the run ended, the registers, the serial output and memory. A state hash that differs while the traces still agree counts as the first difference. That is the new strength: it shows a difference that has not reached a device yet.

**The report.** For two boots of Linux, shortened:

```
DIFFERENT: run 2 is not run 1. First difference: state at checkpoint 0 (after 100 exits): board clock

The traces
The runs agree for their first 1564 events, of 23850 and 23858.
  Around the first difference, event 1564:
    both      1562  rip=0xffffffff81229b45 out port=0x3f8 size=1 data=31
    both      1563  rip=0xffffffff81229b33 in port=0x3fd size=1 data=60
    run 1 >   1564  rip=0xffffffff81229b45 out port=0x3f8 size=1 data=31
    run 2 >   1564  rip=0xffffffff81229b45 out port=0x3f8 size=1 data=35

The state hashes
  222 checkpoints in common, 15 of them taken while the traces still agreed.
  Pieces that differ at one or more of them: board clock.
  Pieces that are the same at all of them: general registers, segment and control registers, ...

The serial output
  The kernel's time stamps, such as [    0.123456], are left out of the comparison below.
  Apart from those stamps, every line is the same.

At the end
  Pieces of state that differ, and what differs in them:
    general registers: rdx, rsp, r9, r11, r12
    segment and control registers: fs, cr2, cr3
    model-specific registers: IA32_FS_BASE
    board clock: the time in nanoseconds
    timer chip: counter 0: the time it was started
    serial port: the bytes sent
    memory: 529 of 32768 pages of 4 KiB
```

A console line that both runs printed at different places is reported as moved, apart from a line that only one run printed.

`--out DIR` writes each run's trace, console and state hashes to `run-N.trace`, `run-N.console` and `run-N.checkpoints`. `--context N` sets how many events are shown around the first difference.

**When runs agree** there is one line, with one fingerprint over everything:

```
identical: 4 runs on CPUs 0, 2, 4, 6, 25 state hashes each, fingerprint 4b64b40149f207b6
```

## 9. A bug the harness found: an interrupt lost to a fault

**What was seen.** A Linux guest that stopped at `Run /init as init process` and stayed there, with `detvm` asleep. On the box it happened once in several hundred boots under `detvm twin`. In the QEMU rig it happened at the first or second twin run, every time.

**What had happened.** The guest was idle with interrupts on. The interrupt controller had the timer's line marked "being served". The trace showed the last interrupt the guest was ever given:

```
7966  rip=0xffffffff81222f12 rdmsr index=0x140 fault
7967  rip=0xffffffff81222f12 inject vector=0x30
```

The monitor had answered a register read with a fault and, in the same step, handed the CPU a timer interrupt. KVM turns the fault into an exception on the next `KVM_RUN` and delivers that. The interrupt it holds "for later", and at the next exit it clears it. No call fails. The guest never runs the timer's handler and never tells the controller it is done, so the controller lets no tick through again. The guest carries on until the first time it waits for a tick.

KVM's flag "the guest can take an interrupt now" is from the exit. The fault is our own answer, given after it. KVM cannot know.

**Why M2, and why twin runs.** Faults on register reads are new in M2: Linux causes four per boot. The window is one exit long. A state hash taken right there, or a slow host, gives a tick time to come due inside it. With a hash every 3 exits the box lost a tick in 4 of 57 twin runs.

**The fix.** A CPU with a fault to deliver is not ready for an interrupt (`ready_for_interrupt` in `crates/detvm-kvm/src/linux.rs`). The answer sits in the page shared with KVM until the CPU runs again, so the rule needs no memory of its own and holds across a pause in the run. The interrupt waits in the controller, and the monitor asks to be told when the guest can take it.

| Check | Before | After |
|---|---|---|
| Box: twin runs with a hash every 3 exits | 4 of 57 stalled | 0 of 150 |
| Rig: twin runs of Linux | stalled at the first or second, 4 times of 4 | 0 of 12 |

**Tests.** The scripted CPU now loses such an interrupt, as KVM does, and three tests of the run loop fail if the rule is taken out. A test under real KVM runs `sti; nop; rdmsr`, answers with a fault, and checks that the CPU says "not ready", and "ready" when the same exit is answered with a value.

**A second rule, so that this kind of failure cannot be silent again.** A timer tick that cannot get through the controller is not something to wait for. M1 had that rule for a masked line. It now also covers a line whose handler never finished. A halted guest cannot change either, so the run ends and reports `halted`, where it used to wait for ever.

## 10. What running it showed

Everything here is from the reference box: i7-13700KF, microcode 0x133, Linux 7.0.0-44, guest kernel 6.18.66.

`scripts/test-kvm.sh` passes: 161 tests, of which 20 run guests under KVM, then 61 checks of the `detvm` command, then the same 61 again on other cores with the host under load. It takes 15 seconds. One boot takes 1.11 seconds, one of them asleep in the guest's `sleep 1`.

### The six checks

**1. Two boots on different fast cores show identical CPUID output and identical `/proc/cpuinfo`.** `scripts/cli-checks.sh` boots twice, on CPUs 0 and 2, cuts both out of the consoles, and compares: 76 lines, the same. So do a fast core and a small core (CPUs 0 and 16). For flat guests the whole run is identical: `detvm twin cpuid --runs 4`, on CPUs 0, 2, 4 and 6, one fingerprint.

`/proc/cpuinfo` in the guest:

```
vendor_id   : GenuineIntel
cpu family  : 6
model       : 183
model name  : 13th Gen Intel(R) Core(TM) i7-13700KF
stepping    : 1
microcode   : 0x133
cpu MHz     : 1000.000
cache size  : 30720 KB
cpuid level : 32
bogomips    : 2000.00
address sizes : 39 bits physical, 48 bits virtual
```

**2. `rdrand` faults, and a denied register faults or returns its fixed value.** Section 6 for `rdrand` and `rdseed`. The flat guest `msr` reads 17 registers, writes 2 and executes `rdpmc`. A test compares its output line by line with the rules, and prints for every register which of the three it is: the guest's own, fixed at a value, or a fault.

```
msr 00000010 fault
msr 00000017 = 0004000000000000
msr 0000008b = 0000013300000000
msr 0000019c fault
msr 000001a0 = 0000000000001801
msr 4b564d01 fault
msr c0000080 = 0000000000000000
wrmsr 00000010 fault
wrmsr 0000008b ok
rdpmc fault
```

**3. The seed reaches the kernel.** Section 6: `random: crng init done` at `[    0.000000]` with the seed, and nowhere in the log without it.

**4. Planted leaks turn the twin check red.**

| Option | What it puts back | `detvm twin` says |
|---|---|---|
| `--leak rdrand` on the `rand` guest | The `RDRAND` bit in CPUID | `DIFFERENT`, first at exit 8. `run 1 only: rdrand: 4f76df8a`, `run 2 only: rdrand: 8e459551` |
| `--leak host-cpuid` on the `cpuid` guest | The host's table | `DIFFERENT`, first at exit 70: the interrupt controller number in leaf 1 |
| The `tsc` guest, from M0 | Nothing. It reads the clock | `DIFFERENT`, at exit 0 |

All three are in `scripts/cli-checks.sh` with exit status 1 as the expected result, and the first two are tests under KVM as well. The second needs two cores: with one, both runs read the same table.

**5. Every remaining difference between two boots, traced to time.** From 100 twin runs on a quiet box, on CPUs 0 and 2. All 100 ended `DIFFERENT`, as they must before M3.

*How far two boots agree:*

| | M1, on this box | M2 |
|---|---|---|
| Events before the first difference | 1,542 to 1,576 | 1,562 (73 runs), 1,564 (26), 1,684 (1) |
| What the first difference is | A read of the timer's counter, while the kernel times the CPU | One digit of a time stamp in the kernel's log |
| Events in a boot | 28,000 to 43,600 | 23,848 to 23,864 |
| State of the machine up to that point | not measured | The same at all 15 or 16 state hashes, except the board's clock. 100 runs of 100 |

No interrupt is injected that early, so "events" here are exits.

The count moved little, and for a plain reason: the kernel starts to print time stamps at about the point where it used to time the CPU. What changed is what is known about the stretch before it. General registers, control registers, debug registers, vector registers, the 13 model-specific registers, pending events, timer chip, interrupt controller, serial port and date clock: identical at every hash. The only piece that differs is the board's clock, which is the host's clock by definition.

*The list.* Every difference seen in those 100 runs:

| What differs | In how many runs | Traced to |
|---|---|---|
| The board's clock, at every state hash | 100 | The host's clock itself |
| The digits of the kernel's time stamps. This is the first trace difference | 100 | The time-stamp counter. It runs on the host's, at 3.4 GHz, while CPUID says 1 GHz |
| How many events a boot has (23,848 to 23,864) | 100 | Ticks arrive by host time, so the number of halts and injections varies |
| The timer chip: when counter 0 was started, how many ticks were handed on | 100, 93 | The host's clock |
| The serial port: the bytes sent | 100 | The time stamps above |
| The count of timer interrupts in `/proc/interrupts` | 90 | Ticks by host time |
| Where two kernel lines land among their neighbours: `Unpacking initramfs...` and `Freeing initrd memory`, around `platform rtc_cmos: registered ...` | 13 | A second kernel thread unpacks the initramfs and prints those two, while the first thread prints the lines around them. Which thread runs when is decided by where a tick lands. Six orders were seen |
| `fs`, `cr2`, `IA32_FS_BASE` | 100 | Where the first program's memory was placed. The kernel chooses that at random, and its random numbers mix the seed with clock readings. With `norandmaps` on the command line all three are the same, 20 runs of 20 |
| `cr3`, and `rsp`, `r9`, `r11`, `r12`, `rdx` | 99, 86, 38 | Addresses of pages and of a stack that the kernel handed out. The order of its allocations follows the order of events, which the ticks decide. With `norandmaps` they differ less often (8 and 11 runs of 20). This row is traced by elimination, see below |
| Memory: 359 to 608 pages of 32,768 | 100 | All of the above, written down |

**By elimination** means this. Up to the first time stamp, the machine is in the same state in both boots. After it, the guest takes these inputs from outside: port reads, register reads, `CPUID`, injected interrupts, and the time-stamp counter. The first three are in the trace or fixed by a table that tests check. That leaves when interrupts arrive and what the counter reads, and both are time. A direct test of the last row needs time to be virtual, and is M3's first check.

**6. The second boot on another core, with the host under load.** `scripts/hostile-twin.sh` starts one busy loop per CPU and two loops that copy memory, then runs every check of `cli-checks.sh` on the same cores in reverse order. It is part of `scripts/test-kvm.sh`. 27 tasks wanted a CPU while it ran.

For the list of check 5: 50 more twin runs under that load, on CPUs 14 and 12.

| | Quiet, CPUs 0 and 2 | Under load, CPUs 14 and 12 |
|---|---|---|
| Events before the first difference | 1,562 to 1,684 | 1,556 to 1,678 |
| Events in a boot | 23,848 to 23,864 | 23,889 to 24,016 |
| State before the first difference | only the board's clock differs | the same |
| Pieces and fields that differ at the end | the list above | the same list, nothing added |
| Console lines in other places | the lines above, in 13 runs of 100 | the same lines, in 40 runs of 50 |
| Console lines in one boot only | the interrupt count, in 90 runs of 100 | the interrupt count, in 41 runs of 50 |
| Memory pages that differ | 359 to 608 | 439 to 577 |

The list does not grow. One entry gets much more frequent: under load the two kernel threads change places in four runs of five.

The check in the script is stricter than a count. It fails if any piece other than the board's clock, the timer chip or the interrupt controller differs before the traces part, and if a console line appears in one boot only that is not an interrupt count.

## 11. Other hosts

The fixed CPU is an Intel one on every host. That has to work on AMD, because the rig and the CI runner are AMD.

**The QEMU rig** passes, on its default CPU and as an AMD Zen (`RIG_CPU='EPYC,+svm'`), in about 80 seconds each: 20 tests under KVM and 57 checks of the command, the Linux boot and the twin boot included. Two boots there agree for their first 1,560 events, of about 25,700.

On the rig's default CPU the fixed table loses 13 features that the emulated CPU cannot run (`vme`, `pcid`, `fdp_excptn_only`, `invpcid`, `zero_fcs_fds`, `gfni`, `vpclmulqdq`, `movdiri`, `movdir64b`, `serialize`, `avx_vnni`, `xsavec`, "invariant TSC"), and on the emulated Zen 21. `detvm` prints them, and says that such a run cannot be compared with one on the reference CPU. The Linux guest boots as a `GenuineIntel` CPU all the same. On the emulated Zen it no longer reads AMD's chipset register (M1, section 10), because it no longer takes itself for an AMD CPU.

Four checks are left out there, and the script says so: the three that need `RDRAND` and `RDSEED` to fault, and the host-table leak, which needs two cores.

**Not run:** the CI job. Nothing of M2 has been pushed. Its first run on a real AMD CPU is a test of its own, as it was for M1.

## 12. Decisions made while building

| Decision | Why |
|---|---|
| KVM stays hand-written. `kvm-bindings` is not adopted | The question M1 left for M2. M2 added 7 requests, 4 capabilities, 2 exit reasons and 8 structures: 240 lines in `sys.rs`, which is now 580. Each structure has its size and offsets checked at build time against numbers printed from this box's headers, 76 checks in all. Reading KVM's code for each one found a detail a binding would not have shown: the kernel copies a filter bitmap in units of 8 bytes, so a shorter one is read past its end. `virtio-queue` is weighed at M6, where the structures are no longer KVM's |
| The hash is the `blake3` crate, built with its `pure` feature | A real hash function, as the milestone asks. `pure` compiles no C and no assembly, so the static build for the rig needs no C compiler for another system. It is the second dependency after `libc`, and it brings four small crates of its own (`arrayvec`, `cfg-if`, `constant_time_eq`, `cpufeatures`) |
| The planted leaks are run-time options (`--leak`), where the milestone says build options | A build option needs a second binary, and the check then compares two programs. An option of the one binary is what the scripts run on every machine. The usage text lists them under "options that break determinism on purpose" |
| The fixed CPU is Intel on every host | One guest on every machine is the point. The cost is section 6's limit on AMD |
| The table ends at leaf `0x20`, with zeroes after `0x16` | Section 3. The milestone says the leaf for two kinds of core reads zero, and with a shorter table it read the speed |
| The four registers Linux probes with no complaint get no rule | A fault is a fixed answer already |
| A read of the time-stamp counter's register (`0x10`) faults | The instruction `RDTSC` still reads the host's counter until M3. The register is a second door to the same clock, and M3 opens both together |
| State pieces carry names for their fields | The first report said "segment and control registers differ". Finding out that it was `cr2` took an experiment. Now the report says it |
| The guest program that prints CPUID is built with its own profile: stripped, one unit, link-time optimisation | What runs in the guest is an input. Built that way its bytes are the same from another directory and after a change to code it does not run. Checked on the box, not yet across machines |
| busybox is pinned by version and checksum | M1's finding. The build stops when Alpine replaces the package |
| A twin check runs each copy on a thread of its own, on its own core | So that the two runs differ in where they ran, which is what a hostile twin is for |
| A halted guest whose timer cannot get through ends the run | Section 9. A wait that can never end is a failure, and has to look like one |

## 13. What M2 does not do

- **No virtual time.** The time-stamp counter is the host's and ticks arrive by the host's clock (M3). Two boots differ, and section 10 lists how.
- **The guest's clocks disagree with each other.** CPUID says the counter runs at 1 GHz, and it runs at the host's 3.4 GHz. The kernel is told not to use it for time (`tsc=unstable`, from M1), but its time stamps still show it. M3.
- **No memory hash along the way.** Memory is hashed at the end of a run. A difference in memory that reaches no register and no device before the end is found late (M7).
- **The speculation controls are hidden.** The kernel assumes the CPU has every known weakness and protects itself in software, which costs some speed. Giving the guest a fixed description of what the CPU is immune to is a question for when speed is measured (M6).
- **AMD hosts cannot hide `RDRAND`** (section 6).
- **Only what Linux 6.18 does was tried.** Another guest may ask for a register that has no rule yet. It gets a fault and `detvm boot` lists it.
- **One CPU,** always.

## 14. Things to try

On the box, with the guest in `guest/out` (`K='--kernel guest/out/vmlinux --initrd guest/out/initramfs.cpio'`).

1. `detvm cpu` and `detvm cpu --host`. Find three features the host has and the guest has not, and say what each would leak.
2. `detvm twin $K --out /tmp/t`, then `diff /tmp/t/run-1.console /tmp/t/run-2.console`. Which lines differ in more than their time stamp?
3. `detvm twin hello --cpu 2,16`. Read the last line of the report. Then `--cpu 16,18`.
4. `detvm twin cpuid --leak host-cpuid --cpu 0,2`, then `--cpu 0,16`. How many lines differ in each case, and which leaves?
5. `detvm boot $K --no-rng-seed | grep random`. Then with `--seed 7`.
6. Add `norandmaps` to the command line (`--cmdline`, with the default words from `detvm`'s source). Which lines of "At the end" are gone from the twin report?
7. In `crates/detvm-kvm/src/linux.rs`, make `ready_for_interrupt` return KVM's flag alone. Run `cargo test -p detvm-kvm` and see which test names the problem. Then `detvm twin $K --checkpoint-every 3` in a loop until a boot ends early, and read the last lines of its console.
8. Give register `0x34` a rule in `crates/detvm-core/src/msr.rs` that reads 0. Boot, and find what the kernel now prints that it did not before.
9. `detvm run msr --trace`. Which of the 17 reads cause no exit, and why?
