# M4: counting guest work

Written 2026-12-02. What milestone M4 built, how it works, and what running it showed. **Closed 2026-12-02** on the Intel reference box, with one step left for after the next reboot (section 5), which was done the same day: see the note there. Section 14 goes through the milestone's six checks one by one.

## 1. What M4 is

The monitor now knows how much work the guest has done. **W** is the number of instructions the guest has finished, read from a counter in the CPU that runs only while the CPU is in guest mode. The guest's clock follows W. In M3 it followed the number of exits, and stood still while the guest computed.

Three things had to be true for that, and each was measured on the reference box:

- **The count is exact.** A guest whose work is known from its listing, to the instruction, ran for 30 trillion instructions on the fast cores, quiet and with the host doing everything detvm can make it do to the guest's core. Every one of 2,000,000 rounds came to the listing's count, for instructions and for conditional branches (section 5).
- **W is the same at every exit of two boots.** 100 boots of Linux on the old clock with W recorded, 510 on the new clock, 100 counted in branches: every boot of a setting has the same W at each of its 27,000 events (section 14).
- **Time from W changes nothing about repeatability.** M3's checks pass on the new clock: 510 boots of 510 identical, on eight cores, quiet and under load. The fingerprint changed once, to `f4846b21d2820079`, because every time the guest reads is now another number.

The experiment also found two things nobody had planned for:

- **The small cores of this CPU cannot count instructions for detvm.** They count one too many every time the guest leaves guest mode and comes back, and the host decides how often that happens. Their count of conditional branches is exact. detvm refuses to run a clock on the wrong one (section 6).
- **KVM was changing the instruction count by itself.** It takes a guest that spins on `pause` out of guest mode when the spin has lasted long enough by the host's clock, and the `pause` it stops at is then not counted. A loop of two million came to 5,999,962 or 5,999,981 instructions where the listing says 6,000,001. detvm now switches that off for every guest (section 7).

Still missing after M4: the monitor knows W only when the guest exits. A tick that comes due while the guest computes is delivered at the next exit, and a guest that never exits is never interrupted. Stopping the guest at a chosen W is M5.

## 2. What W counts

W counts what the guest finished **in guest mode**. That needs one decision, which the milestone asked for: what about an instruction that the host finishes for the guest?

An `out` to a port, a `hlt`, a read of the time-stamp counter, a `cpuid`: each takes the CPU out of guest mode in the middle of the instruction. The host does what the instruction asks and moves the guest's instruction pointer past it. The CPU's counter never sees that instruction retire in guest mode.

**W does not include them.** There are two reasons.

- **The monitor cannot count them all.** It sees the exits that KVM passes on (`out`, `hlt`, the counter reads). KVM answers others in the kernel and tells nobody: `cpuid`, a write to a control register, an access to a register KVM keeps. Adding one for the exits the monitor happens to see would make W depend on which exits KVM forwards, and that changes between kernel versions.
- **Nothing needs them.** W has to be the same in every run of the same guest, and it has to grow while the guest computes. Both hold without them. What an exit costs in time is a separate term of the clock (section 8).

The test `an_instruction_the_host_finishes_is_not_in_the_count` runs seven instructions, `nop cpuid nop out nop nop hlt`. The trace shows two exits, at W = 2 and W = 4. The `cpuid`, which never reached the monitor, the `out` and the `hlt` are not counted.

For `hello` the count can be checked by hand:

```
mov si, text ; mov dx, 0x3f8      2 instructions, once
lodsb ; test al, al ; jz done     3 a letter, and the jz is a conditional branch
out dx, al                        the exit: the host finishes it
jmp back                          1
```

Five instructions before the first `out`, then four from each exit to the next. `detvm run hello --trace` prints `w=5`, `w=9`, `w=13` and on to `w=85` at the last `out` and `w=89` at the `hlt`. In conditional branches it prints 1 to 22. A test asserts both lists (check 4 of the milestone).

## 3. The counter

The crate `detvm-progress` holds it. The kernel's interface is `perf_event_open`, written out by hand like the KVM interface: one structure of 64 bytes and a handful of constants in `sys.rs`.

| Setting | Why |
|---|---|
| `exclude_host` | Count in guest mode only. On Intel the CPU itself switches the counter on at the entry into the guest and off at the exit, as part of the same step that switches everything else (KVM hands it a list of registers to load on the way in and on the way out). No instruction of the host runs with the counter on |
| For one thread, on whatever CPU it runs | The thread that runs the virtual CPU. Nothing another thread does is counted |
| `pinned` | The counter must always be on real hardware while the thread runs. If the kernel cannot keep it there, a read fails. Without the flag the kernel would share the hardware counter out by time, and the count would have holes |
| The counting unit of the thread's kind of core | A CPU with two kinds of core has two sets of counters (`cpu_core` and `cpu_atom` under `/sys/bus/event_source/devices`). A counter of one set counts nothing on the other kind of core |

**The two events.** Instructions are the event the kernel names `instructions` (`0xc0`). Conditional branches have no name that all CPUs share, so the number is looked up by model: `0x11c4` on the fast cores and `0x7ec4` on the small ones, the numbers `rr` uses. detvm knows them for Intel's 12th to 14th generation and refuses elsewhere.

**Read as a change.** The hardware counter is 48 bits wide and starts wherever it starts. Each read takes the difference from the read before and adds it to a 64-bit sum, so W never wraps and starts at zero.

**A hole is an error.** The kernel keeps two times for a counter: how long it was switched on while its thread ran, and how long it sat on real hardware. For a pinned counter they are equal. They differ when the thread ran on the other kind of core, where the kernel counts nothing and reports nothing. detvm compares the two at every read and ends the run when they differ. A test moves a thread from a fast core to a small one and checks that.

> **Note, 2026-12-03 (M5).** "For a pinned counter they are equal" is true of the kernel's sums and not of every read of them. The kernel hands the two times to a reader one after the other, without the lock that guards them, and it can take the CPU from the reading thread in between. The second time then includes a moment the first does not. M5 reads the counter after every single step, some thousands of millions of times in one run of its experiment, and saw it: about one read in a thousand million, the time on hardware 2,480 ns *ahead* of the time switched on. The check as M4 built it ended the run on that read. Now a pair that disagrees is read once more, and only a second disagreement is the error: a real hole is in the kernel's sums and stays. See [the M5 write-up](m5-precise-stop.md), section 8.

**What a read costs.** One system call at every exit.

| | Each |
|---|---|
| An exit to the monitor and back, no count | 2,254 ns |
| The same with W read | 2,681 ns |
| One read of the counter by itself | 248 ns |

So 0.43 µs an exit, or 11 ms of a boot's 0.13 s. The kernel can also map the counter into the program's memory so that a read is one instruction. That is left for when it matters.

**The guest's own counters stay off.** M2 switched the guest's performance counters off (`KVM_CAP_PMU_CAPABILITY`). That is also what leaves all of the CPU's counters to the host, and so to this one.

## 4. Where the count reaches the monitor

The seam between the run loop and the CPU changed in one place. `Vcpu::run` used to return an exit. It now returns W and the exit:

```rust
fn run(&mut self) -> Result<(u64, Exit<'_>), Self::Error>;
```

The run loop hands W to the clock (`Clock::exit_taken(work)`) and writes it in front of the event in the trace. Nothing else in `detvm-core` knows where W comes from. The scripted CPU of the tests has a step `Work(n)`, "the guest computes n units", so the whole path from a count to a delivered tick is tested on any machine.

**One exit does not come with a new W.** When the host interrupts the guest (a signal for the monitor's thread), `KVM_RUN` returns and the guest has done part of its work. How much is the host's timing. The KVM layer does not read the counter there, the run loop does not tell the clock, and the guest is simply run again. A test interrupts a scripted guest in the middle of a stretch of work and checks that the trace is the same as without.

## 5. Experiment E1: is the count exact?

### The guest

`guests/count.s` is 189 bytes of 64-bit code. One round of it:

- **A loop around a branch that cannot be predicted.** A pseudo-random number decides it, so the CPU guesses wrong about half the time. Wrong guesses make the CPU start instructions it then throws away, and a counter must not count those.
- **Two long string instructions,** `rep stosb` and `rep movsb` over a megabyte. Each is one instruction that the host can interrupt in the middle thousands of times.
- **A first write to each of 512 pages.** When the host has taken the page away, the write ends in the host and is done again.
- **One call to the monitor,** an `out` to port `0x80`.

The listing gives the count of a round as a formula: `13 + 15·spins + 4 + (2 + 4·pages)` instructions and `4 + 2·spins + pages` conditional branches. With a million spins that is 15,002,067 instructions and 2,000,516 branches. The image's bytes are checked against an assembler's (`guests/check.sh`). The formula was counted by hand from the listing, and the counters are its check: a wrong formula would make every round wrong by the same amount, in a quiet run as in a disturbed one.

### The harness

`detvm count` runs that guest with **both** counters open at once, reads both after every round, and compares each with the formula. It also reads what KVM counted for the virtual CPU (its statistics file), so every round has next to it what the host did during the round: how often the guest left guest mode, and why.

It can make the host disturb the guest's own core in three ways:

| Option | What it does |
|---|---|
| `--storm CYCLES` | A second counter on the same CPU that interrupts every so many cycles. Each interrupt is an NMI, and throws the guest out of guest mode wherever it is |
| `--neighbour HZ` | A second thread pinned to the same CPU that wakes up so many times a second and works a little, so the scheduler takes the CPU away from the guest and gives it back |
| `--forget-every N` | Every N rounds the guest's memory is handed back to the host (`madvise(MADV_DONTNEED)`). The next round's writes each end in the host |

`scripts/e1.sh` runs the whole experiment: quiet, disturbed, under load, on a small core, and with the planted leak.

### What it found on the fast cores

| Condition | Guests on | Rounds | Instructions | Conditional branches | Times the host took a guest out of guest mode | Wrong rounds |
|---|---|---|---|---|---|---|
| Quiet | All eight fast cores at once | 1,200,000 | 18,002,480,400,000 | 2,400,619,199,984 | 6,373,773: the host's own timer, a thousand times a second on each core | 0 and 0 |
| Disturbed on the guest's own core: storm every 50,000 cycles, neighbour at 2,000 Hz, memory taken away every 3 rounds | Four fast cores at once | 600,000 | 9,001,240,200,000 | 1,200,309,599,992 | 436,878,189: 222.5 million counter interrupts, 204.8 million page faults, 9.5 million other interrupts. The scheduler took the core away 6,146,064 times | 0 and 0 |
| Loaded: a busy loop on each of the 24 CPUs and two loops that copy memory | CPUs 0, 4, 8, 12 | 200,000 | 3,000,413,400,000 | 400,103,199,996 | 1,350,535. The scheduler took the core away 255,885 times, and the guests got about half of their cores | 0 and 0 |
| **All** | | **2,000,000** | **30,004,134,000,000** | **4,001,031,999,972** | **444,602,497** | **0 and 0** |

Every round is 15,002,067 instructions and 2,000,516 conditional branches. The quiet and the disturbed rows each add up two sets of runs: one started by hand with 100,000 rounds a core, and one by `scripts/e1.sh` with 50,000. The loaded row is the script's. Shorter runs made while the harness was built are not in the table. The CPU reported no system-management interrupt in any of them.

The "counter interrupts" are the storm. A run with the storm alone shows it: the kernel counted 735,754 NMIs on the guest's CPU during the run, and KVM counted 734,826 exits of the guest that were neither an interrupt of the ordinary kind nor a page fault. The rest of the NMIs arrived while the CPU was in the host.

In words: **no round of either counter was wrong, in any condition.** The host took the guests out of guest mode 444,602,497 times that they did not ask for, up to 1,608 times in one round, in the middle of string instructions and mispredicted branches, and the counts did not move by one.

**Is that enough to see one miscount in a trillion?** Antithesis reports about that rate for the instruction counter on their machines. At that rate the 30 trillion instructions here would hold about 30 miscounts, and the chance of seeing none would be about one in ten trillion. So this CPU, with this microcode and this guest, does not have that rate. What the experiment cannot say is that the rate is zero: a rate of one in 10^14 would have passed.

### What it did not cover

- **After a reboot.** The milestone asks for it. A reboot puts the stock KVM modules back, and loading the patched ones needs root, which was not at hand a second time on the day M4 was closed. The command is `scripts/e1.sh target/release/detvm`, after `host/modules/load.sh`. **This step is open.**

  > **Note, 2026-12-03.** Done. After a reboot of the box on 2026-12-02 the patched modules were loaded again and `E1_ROUNDS=50000 scripts/e1.sh` was run: 800,000 rounds on the fast cores (eight cores quiet, then four with the host disturbing the guest's own core, then four with every CPU busy), 12 trillion instructions and 1.6 trillion conditional branches, and no round wrong in either counter, on the same microcode 0x133. The small core was wrong in every round as before, and the planted leak was seen.
- **System-management interrupts.** The CPU reported none during any run. The host is set to freeze counters inside them (`freeze_on_smi`), which is the CPU's own answer, and nothing here tested it.
- **A guest that takes interrupts and faults of its own.** The counting guest has interrupts off and never faults inside the guest. The boots of Linux cover that from the other side: W agrees at every event of 710 boots, with 697 injected interrupts in each, and of two boots that sleep an hour, with 900,396 in each (section 14). That shows the count is the same every time. It does not check it against a listing.
- **Other microcode, other kernels.** A result belongs to both.

## 6. The small cores, and the choice of counter

### What the small cores do

`hello` on a small core counted 112 instructions where the listing says 89. The counting guest shows the rule. Over 40,000 disturbed rounds on two small cores (`scripts/e1.sh` adds 2,000 more, with the same result):

| Counter | Rounds wrong | By how much |
|---|---|---|
| Instructions (`cpu_atom` event `0xc0`) | 40,000 of 40,000 | In every one, over by exactly the number of times the guest left guest mode in the round: 17,479,853 in all, against 17,479,853 exits |
| Conditional branches (`cpu_atom` event `0x7ec4`) | 0 of 40,000 | 16,020,639,998 counted, as the listing says |

**A small core counts one instruction too many at every entry into guest mode.** A round that the host left alone is over by one, for the guest's own call. A round in which the host fetched 1,028 pages is over by 1,130. Since the host decides how often it interrupts the guest, the count is not a function of the guest, and a clock that followed it would leak the host's timing.

The fast cores do not do this: 444,602,497 entries that the host caused, and no round over.

### The choice: instructions

On the cores guests run on, both counters were exact. So the choice goes by what each is like to use.

| | Instructions | Conditional branches |
|---|---|---|
| Exact on the fast cores | Yes | Yes |
| Exact on the small cores | **No** | Yes |
| Names a point of a run | One number is one point, apart from the instruction an exit is in the middle of | One number is a stretch of code. A point needs the instruction pointer too, and inside a loop without branches more than that |
| Follows time | Ordinary programs differ about 5 times in instructions per nanosecond (section 9) | They differ 60 times. A hash runs 60 instructions per branch, and a clock in branches would nearly stand still in it |
| Who uses it | Antithesis, Bedrock | `rr` |

**detvm counts instructions.** M5 has to stop the guest at a chosen W, and "the instruction after which W is N" is one place. Time is the other reason: a guest's timeouts should not depend on whether its code happens to branch.

**Conditional branches stay as the second choice,** behind the same option (`--work branches`) and the same tests. If instructions turn out wrong on another CPU or after a microcode update, the other counter is one word away. On this CPU's small cores it is already the only exact one.

### How the code holds the result

- **A table of what was measured.** `detvm_progress::measured` answers "exact", "not exact" or "not measured" for a CPU model, stepping, microcode, kind of core and counter. It has two rows, for the two kinds of core of the reference box.
- **A counter that was measured and found wrong is refused.** `detvm run hello --cpu 16` ends with status 2 and says why, and that `--work branches` or a fast core is the way out.
- **A CPU nobody measured gets a note,** once per run, that names `detvm count`.
- **`detvm host` says it:** `exact: instructions exact, branches exact`.

"Fast cores only" was a rule of speed in the design, then a rule of correctness in M2 (a guest can read a difference between the kinds). It now has a third reason.

## 7. KVM's pause-loop exits

M3's write-up listed pause-loop exits as a leak known in theory. M4 made it visible.

A CPU can be told to leave guest mode when a guest executes `pause` in a tight loop for long enough, measured by the CPU's own clock. KVM uses that to take the CPU away from a guest that spins on a lock. It handles the exit in the kernel and the monitor never hears of it. But the `pause` that the CPU stopped at is finished by the host, and by section 2 it is then not in the count.

| Loop of 2,000,000 × (`pause`, `dec`, `jnz`) | W at the end |
|---|---|
| By the listing | 6,000,001 |
| With KVM's pause-loop exits on, six runs | 5,999,962, then 5,999,981 five times |
| With them off | 6,000,001 every time |

Twenty to forty instructions short, and not the same number each run. detvm switches the exits off for every VM (`KVM_CAP_X86_DISABLE_EXITS` with the `pause` bit, before the first virtual CPU exists). With one virtual CPU there is nobody to give the core to anyway. A test runs the loop on four cores and asserts the listing's count.

## 8. The clock

```
time = (W × pace + exits × step) × rate + warp
```

- **`pace`** is what work is worth: a nanosecond for every eight instructions. It is a fraction of two whole numbers, and the whole of W is converted in one step, never piece by piece. With pieces, the rounding would depend on where the exits fall, and two runs could differ by a nanosecond for no reason a person could find. There is no floating-point number anywhere in the clock.
- **`step`** is what an exit costs: 1,000 ns, as in M3.
- **`rate`** is 1. Changing it is the clock-speed fault of M9. `set_rate` exists and is tested: time goes on from where it is, at the new speed.
- **`warp`** is the time skipped while the guest was idle. It also has a `jump` now, for faults that move the clock.

The design's formula has no `exits × step`. It was added for two reasons.

- **Two reads of the clock must not show the same time.** An instruction the host finishes is not in W (section 2). A guest that reads its counter twice in a row has done no counted work in between. With no step, both reads return the same number, and a loop that waits for the counter to move never ends. That is M3's hang again, in a new place.
- **An exit takes real time on a real machine.** A write to a serial port's register takes about a microsecond on real hardware. Without the step, a guest that prints a megabyte would see no time pass for it.

The exits that count are the ones the guest causes and the monitor sees. They are the same in every run, so the term is as repeatable as W.

The clock of M3 is still there, as `--clock exits`. It needs no counter, so it is what runs in the test rig and on a machine without hardware counters. It is also the plan's fallback, had the count not been exact.

## 9. What one instruction is worth

The milestone asks for a pace at which a guest that only computes sees about real speed. No single number does that: programs differ in how many instructions they finish in a nanosecond. Ten ordinary programs on a fast core of the reference box, measured with `perf stat` (turbo is off on this machine, so the core runs at 3.4 GHz):

| Program | Instructions per ns | Conditional branches per ns | Instructions per branch |
|---|---|---|---|
| `sha256sum`, 300 MB | 3.70 | 0.06 | 59.6 |
| `gzip`, 80 MB of text | 4.53 | 0.65 | 6.9 |
| `xz -1`, 40 MB | 5.10 | 0.50 | 10.2 |
| `grep` with a regular expression | 5.59 | 0.83 | 6.7 |
| `rustc`, checking one crate | 6.46 | 0.92 | 7.0 |
| `sort`, 2 million numbers | 12.73 | 1.59 | 8.0 |
| A shell loop, 1 million times | 13.24 | 2.02 | 6.5 |
| `awk`, summing 2 million numbers | 14.71 | 2.38 | 6.2 |
| `wc`, 80 MB | 16.19 | 3.71 | 4.4 |
| A Python loop, 20 million times | 20.18 | 2.94 | 6.9 |
| **Geometric mean** | **8.7** | **1.0** | |

**The pace is a nanosecond for every 8 instructions, or for every conditional branch.** Round numbers near the means. A program at the slow end of the table sees time run at half speed, one at the fast end at two and a half times. `--pace` sets another.

The table is also the second reason for the choice of counter: the first column spans a factor of 5.5, the second a factor of 60.

**The boot, again.** M3 ended with "a boot is 26,283 exits and 0.11 s of real time, and the guest's clock moves 0.028 s in it".

| | M3, exit clock | M4, work clock |
|---|---|---|
| Exits | 26,283 | 26,315 |
| W at the end | not counted | 34,102,543 instructions |
| Real time | 0.11 s | 0.13 s |
| The guest's clock at the end | 1.027846131 s | 1.032811260 s |
| Of that, the guest busy | 0.026 s | 0.031 s: 4.3 ms of work and 26.3 ms of exits |

The boot is still mostly exits. Its 34 million instructions are worth 4.3 ms at the chosen pace. Measured with the CPU's own cycle counter, the guest spent 22 ms of real time in guest mode for them: 1.5 instructions per nanosecond, less than a fifth of the mean above. Code that runs in stretches of a thousand instructions between two exits never gets up to speed. So during a boot the guest's clock still runs at about a quarter of real time, as in M3. What changed is the part that matters from here on: **a guest that computes now sees time pass,** at a steady rate per instruction, and M5 can stop it.

## 10. W in the trace, in the state hash and in the comparison

- **The trace.** Every event starts with W: `w=5 rip=0x100b out port=0x3f8 size=1 data=68`. An injected interrupt carries the W of the exit before it, since the guest has not run in between.
- **The state hash.** The clock is a piece of the machine's state now, with W, the exits, the warp and the time in it. Every checkpoint hashes it and carries W in the clear.
- **The comparison.** Two runs whose events agree in everything but W are reported as that: "the same exit in both runs, after different amounts of work: w=195247 and w=165385, 29862 apart". That is what a counter that is not exact looks like, and what the planted leak shows.
- **The fingerprint** covers W at the end and at every checkpoint.

Running on the exit clock with `--work instructions` counts W without letting it move the clock. Then time cannot spread a wrong count into the rest of the run, and a W that differed would show as itself. Check 2 of the milestone was run that way too.

## 11. A run's record, and running it again

`--out DIR` now writes a fourth file for every run, `run-N.record`:

```
format: detvm run record 1
command: twin
host cpu: GenuineIntel family 6 model 183 stepping 1 (13th Gen Intel(R) Core(TM) i7-13700KF)
host microcode: 0x133
host core: fast
host kernel: 7.0.0-44-generic
ran on cpu: 0
counter: virtual
clock: work
work: instructions
work counter: instructions retired in guest mode only (cpu_core event 0xc0)
pace: 1/8
ns per exit: 1000
kernel: guest/out/vmlinux
kernel hash: 66f78649e591eeac…
initrd: guest/out/initramfs.cpio
initrd hash: 18706519683813fc…
cmdline: console=ttyS0 earlyprintk=serial,ttyS0 noapic tsc=reliable random.trust_cpu=off panic=-1
memory mib: 128
rng seed: yes
seed: 0
leaks: none
max exits: 100000000
checkpoint every: 100
stop: halted
exits: 26315
work at end: 34102543
clock at end ns: 1032811260
fingerprint: f4846b21d2820079…
```

`detvm replay DIR` reads it, runs the same guest the same way and compares the fingerprint. When they differ it reads the saved trace, state hashes and console and names the first line that differs.

**A replay on another CPU is refused.** Before anything runs, the record's CPU model, microcode and kind of core are compared with the machine's. Any difference ends the command with status 2 and both descriptions. The reason is section 5: whether a count is exact is known for the CPU it was measured on. A replay elsewhere that came out different would say nothing about the monitor. The guest's files are checked the same way, by hash: a kernel of the same name with other bytes is refused.

Tried on the box, by editing a saved record:

| Record | Replay |
|---|---|
| As written, on another fast core | Identical, status 0 |
| `host microcode: 0x134` | Refused: "the same CPU model with another microcode" |
| As written, on a small core (`--cpu 16`) | Refused: "another kind of core of the same CPU" |
| One W changed in the saved trace, and the saved fingerprint | "DIFFERENT … the trace, line 99", with both lines |

## 12. The planted leak

`--leak host-work` opens the counter without `exclude_host`. It then also counts what the kernel and the monitor execute on the guest's thread between two entries.

- `detvm twin hello --leak host-work`: W at the first exit is 195,247 in one run and 165,385 in the other, where the listing says 5. Status 1.
- On a boot of Linux the two runs part at event 0, at W = 247,380 and W = 229,662. They end 4 exits and 800,381 counts apart, at ten times the W of a clean boot.
- `detvm count --leak host-work`: every round is over by about ten thousand instructions, never the same number.

The milestone's line says "a build option". Like the leaks of M2 and M3 it is an option of the command, so that anyone can try it without a second build.

## 13. The host, checked and not changed

`scripts/host-check.sh` reads what the design's section 19 asks of the host and says what it found: the kinds of core, the KVM patch, whether detvm can count, who may open a counter (`perf_event_paranoid`), the NMI watchdog, `freeze_on_smi`, cores kept free, swap, page merging. Each line is `ok`, `note` or `PROBLEM`, and a line about a setting ends with the command that would change it. The script runs none of them.

The box as M4 found it:

| Setting | The design asks | On the box |
|---|---|---|
| `perf_event_paranoid` | 1 or lower | -1 |
| `freeze_on_smi` | 1 | 1, on both kinds of core |
| The NMI watchdog | off | **on** |
| Cores kept free for guests (`isolcpus` and the rest) | the guests' cores | **none** |
| Swap | off | **on,** 8 GiB, none in use |
| Merging of identical pages (KSM) | off | **on** |
| Two threads per core | not named | on. A guest gets one thread of a core, and the host may use the other |
| Turbo | not named | off |

The script ends with "no problem found" and five notes.

So E1's result holds for a host with the watchdog on, with swap and page merging on, and with no core kept free for guests. Those settings make runs faster and more even. On this evidence they do not make them more correct.

## 14. What running it showed

Everything here is from the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-44 with the patched KVM modules, guest kernel 6.18.66.

`scripts/test-kvm.sh` passes: 238 tests, of which 39 run guests under KVM, then 120 checks of the `detvm` command, then the same 120 again on other cores with the host under load. It takes about 65 seconds. (M3: 193 tests and 84 checks.)

A boot is 26,315 exits and 697 injected interrupts, and takes 0.13 s of real time.

### The six checks

**1. E1 is recorded for both counters, and one counter is chosen.** Section 5 has the runs, section 6 the mismatches (the small cores, every round, one per entry) and the choice: instructions, with the reasons.

**2. On twin boots, W is the same at every exit.**

| Run | Boots | Result |
|---|---|---|
| `detvm twin --runs 100 --clock exits --work instructions` | 100, on all eight fast cores | Identical. W = 33,595,931 at the end of each |
| `detvm twin --runs 100` (the work clock, instructions) | 100 | Identical. W = 34,102,543, fingerprint `f4846b21d2820079` |
| `detvm twin --runs 100 --work branches` | 100 | Identical. W = 4,944,248, fingerprint `b5db9ec053b368aa` |

The first row is the strict form of the check. On the exit clock, time does not depend on W, so a wrong count cannot turn into a different run and be mistaken for something else: the traces are compared line by line, W is in every line, and a difference would be reported as "the same exit after different work". Check 3 adds 410 more boots on the work clock, and two that sleep an hour.

**3. Virtual time comes from W, and M3's checks still pass.**

The same runs as M3's checks 2 and 3, and as many boots:

| Run | Boots | Result |
|---|---|---|
| `detvm twin --runs 10` | 10, on all eight fast cores | Identical, 264 state hashes each |
| `detvm twin`, 100 times | 200, on CPUs 0 and 2 | 100 of 100 identical |
| `detvm twin --runs 100` | 100, on all eight fast cores | Identical |
| `detvm twin --cpu 12,14`, 100 times, with 24 busy loops and two loops that copy memory | 200 | 100 of 100 identical |

**510 boots, one fingerprint,** `f4846b21d2820079`. "Identical" means what it meant in M3, and W besides: every exit and every injection (27,012 events) with the W before it, every state hash on the way, the registers, the console and all of memory.

The rest of M3, on the new clock:

- **The seed decides the kernel's random numbers.** Three seeds give three `boot_id`s (`c12329a8…`, `efe60732…`, `7f58d9d5…`) and three sets of bytes from `/dev/urandom`, and the same seed gives the same ones. They are other values than in M3's write-up. The kernel stirs readings of its clock into the pool, and every reading is another number now.
- **M3's two planted leaks still turn the check red,** on the flat guest and on a boot.
- **Hashing every 7 exits changes nothing:** the same 27,012 events and the same console as with a hash every 100.
- **The lint and the test that keep host time out of the run loop still pass.** The counter is read in `detvm-kvm` and `detvm-progress`, behind the seam.
- **A sleeping guest.** Ten minutes of sleep are 1,373,851 exits and 4.6 s. An hour is 8,124,018 exits and 26.5 s (M3: 22 s), and the guest's clock ends at 3600.033571903 s. Two such boots are identical, with 81,241 state hashes each. That run is also the longest check of W: 900,396 interrupts were injected into each boot, and W is the same before every one.
- **A kernel given no seed** boots in 990,560 exits and 3.0 s, and two such boots are identical.
- **The clock of M3 is unchanged.** With `--clock exits` a boot is the 26,283 exits of M3, and its clock ends at 1.027846131 s, to the nanosecond as in M3's write-up. Its fingerprint is not M3's `8b54553aec5d3c50`: it is `f3c8eda4bf780a62`, because the state hash now covers the clock itself.

**4. `hello`'s instruction counts between exits match the listing, in a test.** `the_work_between_the_exits_of_hello_is_what_its_listing_says`, section 2. `scripts/cli-checks.sh` checks the same lines of the command's trace.

**5. A run record names the CPU model and microcode, and a replay with a different value is refused.** Section 11. Three checks of the command edit a record and expect status 2 or a named difference.

**6. The planted leak turns the twin check red.** Section 12: on `hello`, on a boot of Linux and in E1 itself, each with status 1 as the expected result in `scripts/cli-checks.sh`, and as a test under KVM.

## 15. Other hosts

**The rig cannot count.** The emulator gives its guest no hardware counters, so `detvm host` says `work: none` there and every guest runs with `--clock exits`. The rig passes in two set-ups, run on the box:

| Rig | Tests under KVM | Checks of the command | Boots of Linux |
|---|---|---|---|
| Default: Linux 6.18.66, patched, QEMU's `max` CPU | 39 | 94 | Three, identical, `00670140c1c63493` |
| `RIG_KERNEL=stock`: Alpine's 6.18.66, no patch | 39 | 73 | Two, and they differ, as they must |

The 11 tests of M4 find no counter there, say so, and check nothing. What the rig does show for M4:

- **No quiet fallback.** `detvm run hello` without `--clock exits` ends with status 2, and the message names the option.
- **Records work without a counter.** A run is written, replayed and found identical. A record edited to another CPU model or another microcode is refused. The emulated CPU reports no microcode, and the record says `unknown`.
- **The exit clock still gives identical boots.** The fingerprint is not M3's `722775b67d73b5b9`, for the same reason as on the box.

The second row is the path a hosted CI runner takes: no patch and no counter, so every guest runs with `--leak host-tsc --clock exits`.

Not run: the rig's emulated AMD Zen and the box's own kernel in the emulator, which M3 ran. And the CI jobs themselves: nothing of M2, M3 or M4 has been pushed.

## 16. Decisions made while building

| Decision | Why |
|---|---|
| W leaves out the instructions the host finishes | The monitor cannot see all of them, and nothing needs them. Section 2 |
| `Vcpu::run` returns W with the exit | One call, one answer. The count and the exit it belongs to cannot come apart |
| The counter is not read when the host interrupts the guest | How far the guest got is the host's timing |
| One type with a unit, not a trait with two counters | The two differ in one number. The milestone said "behind one trait": the seam is the `Vcpu` trait |
| Instructions, on the fast cores | Section 6 |
| A table of measured CPUs in the code | So that a counter known to be wrong is refused, and an unmeasured CPU is named as one |
| The clock keeps a step per exit | Section 8. It is an addition to the design's formula |
| The pace is a fraction of whole numbers, 1/8 | Exact arithmetic, the same on every machine. Section 9 for the number |
| `--clock work` fails where nothing can count. No quiet fallback to the exit clock | A run on another clock is another run, and must be asked for by name |
| Pause-loop exits off for every guest | Section 7 |
| A read of the counter is a system call | 0.43 µs an exit. Mapping the counter into memory can wait |
| A counter whose two kernel times differ ends the run | The kernel counts nothing on the wrong kind of core and says nothing. Section 3  (Note, 2026-12-03: after a second read that still differs. See the note in section 3) |
| A record is plain text, one `name: value` a line | A person can read it, and a test can edit it |
| A replay is refused on another kind of core too | The small cores count differently. A record made on one kind says nothing about the other |
| The planted leak is an option of the command | As in M2 and M3 |
| The host script reports and changes nothing | The milestone's words. What a host is set to is its owner's decision |

## 17. What M4 does not do

- **The monitor learns W only at an exit.** A tick that comes due while the guest computes is delivered at the next exit: the same exit in every run, and late. A guest that never exits is never interrupted, and the guard of M3 still ends such a run after a minute. M5.
- **E1 after a reboot is not done.** Section 5. (Note, 2026-12-03: it is done, see there.)
- **Nothing here says anything about another CPU.** Not an older or newer Intel one, not the same one with new microcode, not AMD. `detvm count` is how to find out.
- **System-management interrupts were not seen,** so their effect was not measured.
- **The clock still runs at about a quarter of real speed during a boot,** because a boot is mostly exits and an exit is priced at 1 µs where it costs 2.7.
- **The test rig cannot count.** The emulator has no hardware counters. Everything about W under KVM is tested on the box and nowhere else. The run loop's side of it is tested on any machine, against the scripted CPU.

## 18. Things to try

- **E1 with turbo on.** The box runs with turbo off. A core that changes speed in the middle of a round is one more thing the host can do to a counter.
- **E1 while the guest takes interrupts.** A counting guest with a timer interrupt handler, so that deliveries and returns happen inside the counted stretch and are checked against a listing.
- **Map the counter into memory** and read it with one instruction. It would take 0.4 µs off every exit.
- **Price an exit at what it costs.** 2,700 ns in place of 1,000 would bring a boot's clock near real time. It changes every fingerprint, so decide before M6.
