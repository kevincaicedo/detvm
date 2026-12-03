# M3: virtual time, first cut

Written 2026-12-02. What milestone M3 built, how it works, and what running it showed. **Closed 2026-12-02** on the Intel reference box. Section 12 goes through the milestone's eight checks one by one.

## 1. What M3 is

Time in the guest now comes from the monitor and from nothing else. Two boots of Linux with the same seed are the same run: every exit, every injected interrupt, every state hash on the way, the registers, the console and all 128 MiB of memory.

On the reference box that held for 510 boots: on a quiet machine and under load, on all eight fast cores, with one fingerprint, `8b54553aec5d3c50`.

Four things made it so:

- **A patch to KVM,** about 130 lines, that hands the guest's reads of the time-stamp counter to the monitor (section 3).
- **A virtual clock** that only the guest's own doing moves: a fixed step at every exit, and a jump when the guest is idle (sections 4 and 6).
- **One queue for everything timed.** The timer's ticks are events in it (section 5).
- **No host clock anywhere a guest can feel it.** A lint and a test keep it that way (section 10).

This is level 1 of the design's three levels of time: events reach the guest at its own exits. It is repeatable and it is not precise. Section 15 says what that costs.

## 2. Where time reached a guest before

After M2, four doors were still open:

| Door | What it is | After M3 |
|---|---|---|
| `rdtsc`, `rdtscp` | Instructions that read the CPU's time-stamp counter. The CPU answers by itself, and the monitor never hears of it | They exit to the monitor, which answers from its clock |
| Register `0x10` | The same counter, read with `rdmsr` | Answered from the same clock. In M2 it faulted |
| The timer chip | Ticks, and a counter the guest can read. Both followed the host's clock | Both follow the virtual clock |
| When an interrupt arrives | A tick was injected when the host's clock said so, wherever the guest happened to be | A tick is injected at the exit where the virtual clock reaches it |

The date clock was already fixed in M1.

## 3. The KVM patch

### Why KVM has to change

A CPU can be told to stop at `rdtsc`. Intel calls the switch "RDTSC exiting". AMD has one intercept for `rdtsc` and one for `rdtscp`. KVM knows them, and uses them only to pass the choice on to a hypervisor that runs inside a guest. Nothing in mainline KVM hands that stop to the program that runs the VM, so no program can answer the instruction.

### What the patch adds

One capability and one exit. The numbers are `0x64760001`, far from the ones mainline hands out, so that mainline can never collide with them.

- `KVM_CAP_X86_RDTSC_EXIT`, switched on per VM, before the first vCPU exists.
- `KVM_EXIT_X86_RDTSC`. The guest's `rdtsc` or `rdtscp` ends `KVM_RUN`. The monitor writes a value into the run page, and the next `KVM_RUN` finishes the instruction with it: the value in `edx:eax`, and for `rdtscp` the CPU's number in `ecx`, which KVM supplies because it is a register the guest owns.

| File | Change |
|---|---|
| `include/uapi/linux/kvm.h` | The capability, the exit reason, the exit's place in the run page |
| `arch/x86/include/asm/kvm_host.h` | One flag per VM |
| `arch/x86/kvm/x86.c` | Switching the capability on, making the exit, finishing the instruction |
| `arch/x86/kvm/vmx/vmx.c` | Intel: "RDTSC exiting" on, and handlers for the two exit reasons |
| `arch/x86/kvm/svm/svm.c` | AMD: the two intercepts on, and their handlers |
| `Documentation/virt/kvm/api.rst` | The interface, in the kernel's own manual |

128 lines added and 2 removed, in six files. The patch is kernel code and so GPL-2.0. It lives in `host/` with its own licence note.

Register `0x10` needs no patch. KVM already lets a program deny a register (`KVM_X86_SET_MSR_FILTER`), and M2 built that. The register now has a rule: a read returns the clock, a write faults.

### Two kernels, one change

The plan named Linux 6.18. The box runs Ubuntu's 7.0.0-44, which is upstream 7.0.14. So there are two patches, the same change on the lines of each release:

| Patch | Where it runs |
|---|---|
| `host/patches/kvm-rdtsc-exit-6.18.patch` | The test rig: Linux 6.18.66 with KVM built in, under QEMU, on AMD's side of KVM |
| `host/patches/kvm-rdtsc-exit-7.0.patch` | The box: the three KVM modules of 7.0.0-44, built again |

`host/patches/make-patch.py` makes both, and stops at the first line it does not find, which is how a third release would be done.

### Building modules for a kernel someone else built

`host/modules/build.sh` needs no root. It fetches the source package of the running kernel, lays the kernel's headers package over it, applies the patch, and builds the one directory `arch/x86/kvm`.

A module built with other source, another compiler or other options could load and then misbehave where no test looks. So the script has a second mode that proves the build before the patch is trusted: `build.sh --stock` builds the modules **without** the patch and compares their code and data, byte for byte, with the modules the kernel came with.

They are the same: 1,135,970 bytes of code and 168,610 bytes of data in the three modules. Getting there took three options that Ubuntu's build passes to `make` and no configuration file records:

| Option | What happens without it |
|---|---|
| `CONFIG_DEBUG_SECTION_MISMATCH=y` | The compiler puts more functions inside their callers, and the code differs everywhere |
| `CROSS_COMPILE=x86_64-linux-gnu-` | Another name for the same compiler, which the build records |
| `CFLAGS_MODULE=-DPKG_ABI=44` | A number that Ubuntu's own code reads |

So the patched modules differ from the shipped ones by the patch and by nothing else.

### Before the box: the same files in the emulator

`RIG_KERNEL=host scripts/qemu-rig/run.sh` boots the box's own kernel inside QEMU and loads the patched module files there. All 28 tests under KVM and all 80 command checks passed on them before they were loaded on the real machine. That covers the shared half of the patch and AMD's half. Intel's half cannot run in the emulator, which has no VT-x. Its first run was on the box.

### On the box

`host/modules/load.sh` swaps the modules. It needs root, refuses while any VM runs, puts the stock modules back if loading fails, installs nothing, and a reboot undoes it. `detvm host` then says:

```
counter: virtual. This KVM has the detvm patch: a guest's time-stamp counter is the monitor's clock.
```

Intel's half worked at the first run. It also does one thing the emulator cannot show: it tells `rdtscp` from `rdtsc` and returns the CPU's number (section 13).

## 4. The clock

```
now = exits × 1000 ns + time skipped while idle
```

- **An exit moves it by a fixed step,** `NS_PER_EXIT`, 1000 ns. How many exits a guest causes, and in which order, follows from its own instructions. So the time at every exit is the same in every run.
- **Being idle moves it to the next event** (section 6).
- **Nothing else moves it.** A host signal that interrupts the CPU is not an exit of the guest's, and is not counted.

The counter runs at 1 GHz, which the fixed CPU of M2 already states in CPUID. One tick is one nanosecond: the counter's value *is* the virtual time. Two reads never return the same value, because each read is itself an exit.

M0's `tsc` guest reads the counter and prints its low four bytes. It is the first thing a guest does, so the clock stands at one step:

```
     0 rip=0x1000 rdtsc value=1000
     1 rip=0x1008 out port=0x3f8 size=1 data=e8
     2 rip=0x1008 out port=0x3f8 size=1 data=03
     3 rip=0x1008 out port=0x3f8 size=1 data=00
     4 rip=0x1008 out port=0x3f8 size=1 data=00
     5 rip=0x1010 hlt
detvm: the guest's clock reads 0.000006000 s
```

`e8 03` is 1000. In M0 these four bytes were the planted leak. Now they are the same on every run.

### How large a step

Any fixed step is repeatable. Which one is a choice, and `--ns-per-exit` tries others. One boot each, on the box:

| Step | Exits in the boot | The guest's clock at the end | `sleep 1` ended at | Timer interrupts |
|---|---|---|---|---|
| 1 ns | 143,166 | 1.004 s | 1.00 | 250 |
| 100 ns | 27,298 | 1.009 s | 1.00 | 251 |
| 250 ns | 26,598 | 1.010 s | 1.00 | 251 |
| **1,000 ns** | **26,283** | **1.028 s** | **1.02** | **254** |
| 4,000 ns | 26,358 | 1.103 s | 1.08 | 266 |
| 20,000 ns | 27,036 | 1.502 s | 1.41 | 327 |
| 100,000 ns | 29,326 | 3.708 s | 2.96 | 549 |
| 1,000,000 ns | never ends | | | |

Two limits show. With a tiny step the kernel's delay loops get long, because they read the counter until enough time has passed: at 1 ns the boot has five times as many exits. With a step near a tick's length divided by the exits it takes to handle a tick, the guest has time for nothing but ticks: at 1 ms per exit a 4 ms tick is due every fourth exit, and the boot never ends.

An exit costs 2,000 ns of real time on the box (section 12, check 7), and a booting kernel computes for about as long again between two exits. So at 1,000 the guest's clock runs at about a quarter of real speed while the guest is busy. That is the right order, and a round number.

## 5. One queue for everything timed

`EventQueue` in `detvm-core` holds what will happen at a known virtual time, ordered by (time, sequence number). The sequence number only grows, so two events for the same time come out in the order they were scheduled. A tie never depends on anything but the run's own past. The queue's content and its next sequence number are part of the state hash.

Today it holds one kind of event, the timer's tick, and exactly one of them: the next expiration of the timer chip's counter 0. The board schedules it again whenever the guest writes to the chip, and after every tick. Disk and network completions and injected faults will be events in the same queue.

When the guest ran a long stretch without an exit and several ticks came due, they are one interrupt request. That is what the real chip does too: its output is one line, and a line that is already up cannot go up again.

**A tick arrives at the exit where its time has come.** The run loop tells the clock of every exit, lets the board catch up, and at the top of the next trip hands the guest the interrupt if it can take one. If it cannot, the CPU is asked to exit as soon as it can, as before.

## 6. Idle warp

A guest that halts with interrupts on is waiting for its timer. The run loop asks the board for the next deadline and the clock jumps there. No one waits.

```
DETVM-GUEST: sleeping 1 second(s) at 0.01
DETVM-GUEST: awake at 1.02
detvm: the guest's clock reads 1.027846131 s. The run took 0.11 s of real time.
```

| The guest sleeps | The guest's clock at the end | Real time | Exits |
|---|---|---|---|
| 1 second | 1.028 s | 0.11 s | 26,283 |
| 10 minutes | 600.030 s | 3.8 s | 1,373,835 |
| 1 hour | 3,600.029 s | 22 s | 8,123,993 |
| 1 day | 86,400.027 s | 530 s | 194,428,203 |

So a sleeping guest runs about 160 times faster than real time, and not infinitely fast. The guest kernel ticks 250 times a second whether it has work or not, and every tick is nine exits: the halt, four reads of the counter and four port accesses. A kernel that stops its tick while idle would jump in one step. That is a guest configuration to try (section 16).

## 7. The kernel's side

The command line lost `tsc=unstable` and gained `tsc=reliable`:

```
console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=reliable random.trust_cpu=off panic=-1
```

The plan expected to need `clocksource=tsc`, `tsc_early_khz=` and `lpj=` as well. None is needed. The fixed CPU says 1 GHz and says its counter is steady, and the kernel takes its word:

```
[    0.000000] tsc: Detected 1000.000 MHz processor
[    0.006491] Calibrating delay loop (skipped), value calculated using timer frequency.. 2000.00 BogoMIPS (lpj=4000000)
[    0.011027] clocksource: Switched to clocksource tsc-early
[    0.011452] clocksource: Switched to clocksource tsc
[    0.012622] sched_clock: Marking stable (9335000, 1155000)->(10310000, 180000)
```

M2 took the "invariant TSC" bit out of CPUID, because the counter was the host's and not ours to promise. With the counter virtual the promise is the monitor's to make, and the bit is back. `tsc=reliable` only switches off the kernel's watchdog, which compares the counter with a second clock. There is no second clock that could know better.

The time stamps in the kernel's log are now the same digits in every boot. In M2 one digit of them was the first difference between two boots.

## 8. A hang that the checks found, and a guard

The plan warned: "the kernel spins waiting for time somewhere we did not expect, and the boot hangs." It did, in one place, and the place is instructive.

A kernel that gets no seed collects randomness by itself. It reads the counter in a tight loop until a few ticks have passed.

- **On the virtual clock** every read is an exit, every exit moves the clock, the ticks come, and the loop ends: a million reads, one second of the guest's time, and a boot of 2.6 s of real time.
- **With the planted leak `--leak host-tsc`** the reads do not exit. The clock stands still, the tick the loop waits for is never due, and `KVM_RUN` never returns. The first run of the new checks sat there at full speed for ten minutes and said nothing.

That is the limit of level 1 in its purest form: **a guest that spins without an exit, waiting for an interrupt, waits for ever.** Stopping a guest at a chosen instruction is M5. Until then there is a guard.

`KvmVcpu::guard_against_stall` starts a thread that watches one number: how many times `KVM_RUN` has returned. When one `KVM_RUN` has lasted 60 seconds of real time (`--stall-seconds`), it marks the CPU as stalled and interrupts it with a signal. The run ends with an error and status 2:

```
detvm: the guest ran for 2 s of real time without one exit, and was stopped at rip=0x1000. The guest's
clock moves when the guest exits or halts, so a guest that spins while it waits for an interrupt waits
for ever. --stall-seconds sets how long detvm watches, and 0 means for ever
```

The guard reads host time, so it needs a rule: **it ends a run and does nothing else.** It never changes what a guest sees. A run it does not end is the run that would have happened without it, and a test compares the two. A run it does end is an error and no result.

## 9. Planted leaks, and a host without the patch

Every determinism check needs a leak that turns it red. M3 has two new ones, both options of the command, like M2's. The plan said "a build option". An option of the command can be tried by anyone without building twice, and it cannot be left on by accident in a build.

| Option | What it lets in | On the `tsc` guest | On a Linux boot |
|---|---|---|---|
| `--leak host-time` | Host time, added to the clock at every reading | First difference at exit 0: `rdtsc value=6092949` and `value=6028369` | At exit 8, the kernel's first read of the counter. The boots have 27,117 and 27,126 events |
| `--leak host-tsc` | The host's counter, as stock KVM gives it | At exit 0: the bytes the guest prints | At event 1,562: one digit of a time stamp in the log. The boots have 119,037 and 117,057 events |

The second one lands exactly where M2's two boots parted, at event 1,562. That is M2's remaining difference, put back with one option.

**Without the patch detvm refuses.** On stock KVM a guest would read the host's counter, and no run could be repeated. `detvm run`, `boot` and `twin` say so and exit with status 2:

```
detvm: this host's KVM cannot hand the guest's time-stamp counter to detvm: the patch is missing. A guest
would read the host's counter, and no run could be repeated. Load the patched KVM modules (host/README.md)
```

`--leak host-tsc` is the one way to run a guest there, and its name says what the run is worth. The tests and `scripts/cli-checks.sh` ask `detvm host` which kind of host they are on. On a stock one they run what can be run, check the refusal, and print what they left out. `scripts/test-kvm.sh` ends with a note that such a run does not count for a milestone.

## 10. No host clock where a guest can feel it

M1's host clock was one file, `crates/detvm-kvm/src/host_clock.rs`. It is deleted. Two things keep it from coming back:

- **A lint.** `clippy.toml` forbids `Instant::now` and `SystemTime::now` in the whole workspace. Four places are allowed, each with a comment: the planted leak, the measurement of how long a run took that `detvm` prints for the person at the terminal, and two measurements in tests (the guard, and experiment E4).
- **A test.** `crates/detvm-core/tests/no_host_time.rs` reads the source of the three crates that decide what a guest sees (`detvm-core`, `detvm-devices`, `detvm-boot`) and fails on any word for host time or for the library that makes system calls. It runs wherever `cargo test` runs, and covers what the lint does not, such as sleeping.

Both were shown to fail: with one `Instant::now()` planted in the run loop, the lint names the line and the test names the line.

## 11. A bug the measurements found: the guard made every run slower

The first timings of a boot came in two sizes, 0.11 s and 0.21 s, with nothing between. The guard's thread slept 100 ms between looks, and a run waited for it to wake before it could end. Now the guard waits on a channel that closes when the run is over, and wakes at once. A boot takes 0.11 s.

No guest could see this. It is here because a clean-looking number, 0.21 s, was wrong by a factor of two, and only the spread gave it away.

## 12. What running it showed

Everything here is from the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-44 with the patched KVM modules, guest kernel 6.18.66.

`scripts/test-kvm.sh` passes: 193 tests, of which 28 run guests under KVM, then 84 checks of the `detvm` command, then the same 84 again on other cores with the host under load. It takes 47 seconds.

A boot is 26,283 exits and 696 injected interrupts, and takes 0.11 s of real time. In M2 it was 23,150 exits and 1.11 s, one second of it asleep.

### The eight checks

**1. M0's planted leak is closed.** `detvm twin tsc --runs 10` is identical on CPUs 0, 2, 4, 6, 8, 10, 12 and 14, and the guest prints `e8 03 00 00` every time. The test that asserted a difference since M0 now asserts identity, and the value.

**2. Two boots with the same seed give the same log and the same state hash: 10 of 10, then 100 of 100.**

| Run | Boots | Result |
|---|---|---|
| `detvm twin --runs 10` | 10, on all eight fast cores | Identical, 263 state hashes each |
| `detvm twin`, 100 times | 200, on CPUs 0 and 2 | 100 of 100 identical |
| `detvm twin --runs 100` | 100, on all eight fast cores | Identical |

All with the fingerprint `8b54553aec5d3c50`. "Identical" means every exit and every injection (26,979 events), every state hash on the way, the registers, the console and all of memory.

M2 ended with a list of what still differed between two boots: the board's clock, the time stamps, the number of events, the timer's state, the interrupt count, the order of two kernel threads in the log, where the first program's memory was placed, addresses the kernel handed out, and a few hundred pages of memory. **The list is empty.** The last two rows were traced to time "by elimination" in M2, with the note that M3's first identical boot would be their test. It was.

**3. The same, with the second boot on another fast core and the host under load.** 100 more twin runs on CPUs 12 and 14, with 24 busy loops and two loops that copy memory, 28 tasks wanting a CPU: 100 of 100 identical, the same fingerprint. `scripts/hostile-twin.sh` does every check of the command that way, as part of `scripts/test-kvm.sh`.

**4. The seed decides the kernel's random numbers.**

| Seed | `boot_id` | First 16 bytes of `/dev/urandom` |
|---|---|---|
| 0 | `f5d0ca3c-cd32-4ecf-af50-bebad13de1e6` | `c9413092cf30b63e806d7a8ae8e81492` |
| 1 | `8e93c5de-2f10-4394-ad29-e4d8993ba0d3` | `0b7bcb6fa2c1d2c2c066197731a493d0` |
| 2 | `e1e2e547-0b4b-496d-b335-ffe17448658c` | `0bdecec95bb25ed29c5a082b7e9482e8` |

The same seed gives the same two lines on every boot, and another seed gives others. The kernel stirs readings of the counter into its pool, 928 of them in a boot. They are now a function of the run, so the pool is a function of the seed.

**5. A new planted leak turns the twin check red.** Section 9: two leaks, each on the flat guest and on the whole kernel, each with status 1 as the expected result in `scripts/cli-checks.sh`. `--leak host-time` is a test under KVM as well.

**6. The run loop reads no host clock, and a lint and a test enforce it.** Section 10.

**7. Experiment E4: how many reads of the counter, and what one costs.**

*How many.* 2,318 in a boot, of 26,283 exits: one exit in eleven.

| Who reads | Reads | Why |
|---|---|---|
| `random_get_entropy` | 928 | The kernel's random pool stirs in a clock reading at every interrupt and more |
| `sched_clock` | 688 | The scheduler's clock, and the time stamp of every log line |
| `read_tsc` | 570 | The clock behind `clock_gettime` and the kernel's timers. It uses `rdtscp` |
| `delay_tsc` | 129 | Short delays, which read until enough time has passed |
| Programs, through the vDSO | 2 | Time read without a system call. It reaches the monitor all the same |
| `tsc_enable_sched_clock` | 1 | |

*What one costs.* A loop of 200,000 reads in a flat guest, real time divided by the count:

| | Each |
|---|---|
| A read the CPU answers by itself (stock behaviour) | 18.5 ns |
| A read answered by the monitor | 2,007 ns |
| A port write, which has always gone to the monitor | 2,188 ns |

So a read costs what any exit to the monitor costs, about 110 times the instruction itself. In a boot that is 2,318 × 2 µs, or 4.6 ms of 110 ms. **The reads are 4% of a boot. Handling them inside the kernel is not needed now.** The plan's risk "exit count per RDTSC is high" did not come true for this guest. A guest that reads the clock in a loop is another matter: the kernel without a seed does it a million times (section 8), and two of that boot's 2.6 seconds go there.

**8. With the stock KVM modules detvm refuses, and says the patch is missing.** Section 9. Seen on the box before the modules were swapped, and checked in the rig on a stock kernel: three checks of the command and one test.

### One more check: looking must not change the run

M2 noticed that the monitor's own work shifted the guest's timing: when the state hash got slower, two kernel threads changed places in the log more often. With virtual time it must not. `scripts/cli-checks.sh` boots with a hash every 7 exits and with one every 100, and compares: 3,755 hashes against 263, and the same 26,979 events and the same console to the byte.

## 13. Other hosts

The rig passes in four set-ups: 28 tests under KVM, then 80 checks of the command where the patch is in, 61 where it is not.

| Rig | Host kernel | Emulated CPU | Three boots of Linux |
|---|---|---|---|
| Default | Linux 6.18.66, patched, KVM built in | QEMU's `max` | Identical, `722775b67d73b5b9` |
| `RIG_CPU='EPYC,+svm'` | the same | An AMD Zen | Identical, `db10c2446723e22a` |
| `RIG_KERNEL=host` | Ubuntu's 7.0.0-44 with the patched modules | `max` | Identical, `722775b67d73b5b9` |
| `RIG_KERNEL=stock` | Alpine's 6.18.66, no patch | `max` | Differ, as they must |

Rows one and three have the same fingerprint: two host kernels a major version apart, two builds of the patch, and the guest ran the same boot to the last byte of memory. The box has another fingerprint, and so does the emulated Zen. That is M2's finding again: the fixed CPU loses the features a host's CPU cannot run (12 on the emulator's default CPU, since "invariant TSC" is no longer one of them), so these three hosts do not give the guest the same CPU. A result belongs to a CPU model.

**One quirk of the emulator.** On a real AMD CPU an intercepted `rdtscp` stops the guest with its own exit code. QEMU's emulator stops it with the code of `rdtsc`. KVM then finishes it as an `rdtsc`: the value is right, and the CPU's number is not written. Two assertions about that are left out in the emulator and say so. Both hold on the box. This is the emulator's doing, not the patch's. It is one more thing the rig cannot prove.

CI has a new job for the rig. The hosted runners have stock KVM, so the job that runs guests on the runner's own KVM cannot check time. The rig job can, in an emulator, slowly.

**Not run:** the CI jobs. Nothing of M2 or M3 has been pushed, so the new job is written and untried.

## 14. Decisions made while building

| Decision | Why |
|---|---|
| The patch against 7.0 as well as 6.18 | The box runs 7.0. Installing a second kernel on it to match a document would have been the larger change |
| Modules built from the distribution's source, with a proof that the build matches | A reboot undoes it, nothing is installed, and the difference from the shipped modules is the patch alone |
| The rig boots its own kernel with KVM built in | One file, no modules to match to a kernel, and the patch gets its first run in an emulator |
| Private numbers for the capability and the exit | Mainline can never hand out the same ones |
| The patch only makes the exit. The monitor does the rest | E4 says that is cheap enough. A smaller patch is easier to carry to the next kernel |
| Register `0x10` through the filter M2 built | No kernel change needed |
| Planted leaks stay options of the command | As in M2: anyone can try one without a second build |
| On stock KVM, refuse. No quiet fallback | A run that cannot be repeated must not look like one that can |
| "Invariant TSC" back in CPUID | With the counter virtual the promise is true, and the kernel then trusts the counter without being told |
| The command line needs `tsc=reliable` and nothing else for time | Tried without the others first, as M2's notes suggested. The kernel measured nothing |
| The clock's step is 1,000 ns | Section 4: any value from 1 to 100,000 boots. This one is of the order of an exit's real cost |
| A guard against a guest that never exits | Section 8. An error after a minute beats a monitor that spins for ever. It is a stopgap until M5 |
| The guard's thread is the one exception to "one thread" | It touches no guest state. It reads one counter and may send one signal |

## 15. What M3 does not do

- **Time stands still between two exits.** A guest that computes for a second without an exit sees no time pass. A tick that comes due in that stretch arrives at the next exit: late in instructions, on time by the clock. During a boot the guest's clock runs at about a quarter of real speed. M4 counts the guest's instructions.
- **A guest that spins without an exit while it waits for an interrupt hangs,** and the guard ends the run. M5 stops a guest at a chosen instruction.
- **A sleeping guest still costs nine exits per tick.** Section 6.
- **Memory is compared at the end of a run only.** The state hash on the way covers the CPU and the devices.
- **Two leaks are known in theory and were not seen.** The guest's page tables hold "accessed" bits that the CPU sets when it walks them, and when it walks them depends on the host. A guest that reads those bits after clearing them without flushing could see a difference. Linux does not do that during this boot: 510 boots agree on every byte of memory. And a pause-loop exit, where the CPU leaves a guest that spins on a lock, is handled inside KVM and never reaches the monitor, so it moves no clock. With one CPU in the guest there is no lock to spin on.
- **Nothing about Intel is proven in CI.** The box is the only place where Intel's half of the patch runs.

## 16. Things to try

- **A guest kernel that stops its tick while idle** (`NO_HZ_IDLE`). An hour of sleep should then cost a handful of exits. It changes the guest's configuration, so it changes every fingerprint.
- **Count what a boot's real time is made of.** 26,283 exits at 2 µs are half of it. The other half is the guest computing, mostly unpacking its file system.
- **Read the counter in a loop from a program** and watch the clock move 1,000 ns per read. It is the plainest demonstration of what level 1 is, and M4 should make that program see something closer to real time.
- **`--ns-per-exit` on a twin run.** Each value is another run, and each is identical to itself.
- **The kernel without a seed,** `--no-rng-seed`, with `--trace`: a million reads of the counter in one loop, and the tick that ends it.
