# M5: a stop at an exact instruction

Written 2026-12-03. What milestone M5 built, how it works, and what running it showed. **The milestone is closed:** all seven checks pass on the reference box. Section 16 goes through the milestone's seven checks one by one.

## 1. What M5 is

The monitor can now stop a guest at an exact count of its work, W, and hand it something there: a timer's interrupt, the end of its budget, a point where a seed wants its threads switched. The stop is at the same instruction in every run.

Until M4 the monitor had its guest back only when the guest left by itself: a write to a port, a `hlt`. A timer's interrupt went in at the first such exit after it was due. That is the same exit in every run, so it was repeatable, and it was late. A guest that computed without an exit got no interrupt at all, and the guard of M3 gave up on it after a minute.

Four things had to be built for an exact stop, and each was measured on the reference box:

- **A way to get the guest back.** A second hardware counter, the alarm, interrupts the guest after a set amount of work (section 3). It arrives late by a number of instructions that changes from one time to the next: the skid. On this CPU the skid was at most 285 instructions over 9.1 million stops (section 8).
- **A way to walk the rest.** The alarm is asked for 512 instructions before the count, and the guest is then run one instruction at a time until W is the count. KVM's own single step shows in the guest's flags, so the detvm patch got a second part, which uses the step the CPU has for hypervisors and changes nothing a guest can see (section 2).
- **A rule for "there".** A count names a place between two instructions only when the guest got to it by finishing an instruction. The monitor never takes the count on trust from a guest that the host interrupted (section 4).
- **A loop that aims.** Before each run of the guest the loop works out the W at which the next thing is due, and tells the CPU to stop there if the guest does not exit first (section 5).

On top of the stop sits **seeded preemption** (section 9). A seed draws points of the guest's work, and at each the guest's timer fires at once. A kernel then switches between its threads at instructions that no run without that seed reaches. A program of two threads that race on one number ends with a different number for each seed, and with the same number for the same seed, on any core.

What the experiment found that nobody had planned for:

- **KVM's single step is visible to the guest.** A guest stepped with `KVM_GUESTDBG_SINGLESTEP` that pushes its flags reads `0x0102` where `0x0002` is right. The plan named that interface. It was measured first, and not used (section 2).
- **An ordinary boot needs no stop at all.** Every one of its timer ticks comes due while the guest is idle or at one of its own exits. With stops on and off the boot is the same run, to the nanosecond of its clock. It is a near thing: M4's guest needs one (section 12).
- **The kernel hands out a counter's two times one after the other.** A few times in ten thousand million reads they disagree though no count was lost. M4 took any disagreement for a hole in the count. At the rate a stop reads the counter, that ended two runs of E2 before it was understood (section 8).
- **Real code has the longest skid.** The latest interrupt of the experiment came in a boot of Linux, not in the loop that was written to be as dense as code can be (section 8).
- **A program with a race shows nothing without preemption,** in any run that was made. With it, a hundred seeds end a hundred ways (section 10).
- **A stop next to a large string instruction is slow.** One stop in a boot took 869,885 single steps, two seconds, because every round of a `rep` is a step (section 12).

## 2. One instruction at a time, without the guest noticing

### What KVM has, and why it was not used

`KVM_SET_GUEST_DEBUG` with `KVM_GUESTDBG_SINGLESTEP` is the step the milestone's plan names. It works by setting the trap flag, bit 8 of the guest's own flags register, and catching the debug exception that follows each instruction. Before anything was built on it, a probe stepped a small guest with it on the box and printed what the guest saw:

| What the guest did | Without the step | With KVM's step |
|---|---|---|
| `pushf; pop ax` | `ax = 0x0002` | `ax = 0x0102`: the guest reads the trap flag. Measured |
| `sti`, then one instruction | Interrupts stay off for that one instruction | KVM clears that hold before every stepped entry into the guest, so an interrupt can go in between the two. Read in KVM's source (`vmx_vcpu_run`), not measured |

KVM hides the flag from the program that asks for the registers, and cannot hide it from the guest's own `pushf`. The same flag goes into the frame of every interrupt and exception the guest takes while it is stepped, and a guest's `popf` or `iret` can clear it and end the stepping. A kernel pushes and pops its flags all the time (every `local_irq_save`). A stop that the guest can see is a different run from a stop that it cannot, and how many steps a stop takes depends on the skid, which is the host's timing.

### What the CPU has

Intel's virtualization has a step of its own, the **monitor trap flag**: a switch in the controls of the virtual machine, not in the guest's registers. With it set, the CPU leaves guest mode after one instruction. Nothing in the guest's state says so. KVM uses it only on behalf of a hypervisor that runs inside a guest.

The second part of the detvm patch hands it to the program that runs the VM (`host/patches/kvm-step-exit-*.patch`: 36 lines of code added, and 37 of text for the kernel's manual):

- `KVM_CAP_X86_STEP_EXIT`, switched on and off per virtual CPU with `KVM_ENABLE_CAP`. `KVM_CHECK_EXTENSION` answers 1 on an Intel CPU that has the flag and 0 elsewhere. AMD's virtualization has no such switch.
- While it is on, `KVM_RUN` returns with exit reason `KVM_EXIT_X86_STEP` after one guest instruction.
- Both numbers are `0x64760002`, next to the first part's `0x64760001` and far from the numbers mainline hands out.

`host/README.md` has the whole interface and how the modules are built and loaded.

### What one step is

Measured on the box with `detvm step` and six tests (`precise_stop.rs`, the first group):

| Instruction | What a step does | W |
|---|---|---|
| An ordinary one | Executes it. The step ends after it | +1, every time. E1's finding was that an entry into guest mode adds nothing on a fast core, and this is the same fact from the other side |
| `out`, `hlt`: one that leaves the guest by itself | The exit arrives as the exit it is, with the instruction pointer still on the instruction. No step is reported | +0. The host finishes it, so it is not in W (M4) |
| The step after such an exit | KVM finishes the instruction, and the guest executes the next one | +1 |
| `cpuid`: one that KVM answers in the kernel | KVM finishes it without telling the monitor, and the guest goes on to the next instruction before the step ends | +1, for the next instruction |
| `rep stosb` with 64 rounds | One round a step, the instruction pointer still on it | +0 for 63 steps, +1 on the last. While it is half done the saved flags have the resume flag (bit 16), as on a real CPU that an interrupt found there |
| `sti`, then one instruction | Each is one step. After the first, KVM still reports that the guest cannot take an interrupt | +1 each |
| `mov ss, ax`, then one instruction | The same: a load of the stack segment holds interrupts off for one instruction, and a step in between leaves the hold in place | +1 each |
| `pushf; pop ax` | `ax = 0x0002` | The guest does not see the step |

So one step adds one to W or nothing, never more, and that is checked on every step of every stop: `detvm stops` reports the most that one step ever added.

### Tried before it was loaded

A new KVM module on the box is a risk to the box. The rig got a second mode for this: `RIG_KERNEL=host RIG_ACCEL=kvm scripts/qemu-rig/run.sh` boots the box's own kernel in a virtual machine, on the real CPU with its virtualization passed through, loads the three modules that `host/modules/build.sh` wrote, and runs the tests in there. The step tests passed inside it on 2026-12-03, and the modules went into the box's running kernel after that. A virtual machine has no hardware counters, so that run could try the step and not the stop.

## 3. The alarm

A hardware counter can raise an interrupt when it has counted a set amount. The alarm is a second counter of the guest's work, opened next to the one W is read from (`detvm-progress`, `alarm.rs`):

| Setting | Why |
|---|---|
| The same event, in guest mode only, pinned, for the same thread | "After this much more work" then means the same to both counters |
| A sampling period, set again before every run with `PERF_EVENT_IOC_PERIOD` | The period is how much more work until the interrupt. Setting it starts the count from where the guest stands |
| A signal to the thread, `SIGUSR2`, through `F_SETOWN_EX` and `F_SETSIG` | The interrupt throws the CPU out of guest mode, the kernel marks the signal as pending, and `KVM_RUN` returns to the monitor with `EINTR` |
| A handler that does nothing, installed without `SA_RESTART` | Arriving is the signal's whole job |

**Why a second counter, and not W's own.** The plan expected the counter of W itself to be switched to interrupting. The kernel treats a counter that interrupts as a sampling tool: one that interrupts too often is switched off until the host's next timer tick. That must never happen to the count the guest's clock is read from. An alarm that is switched off only fails to ring, and the monitor notices that: the guest comes back past its count, and the run ends with an error.

**Does a counter that interrupts still count exactly?** M4 left that question for here. The alarm counts what W counts, so at the end of a run both must have counted the same. `detvm stops` compares them at the end of every run of experiment E2: in all 96 runs of the experiment (a loop on a core is a run) the two counts were the same, after 8,498,372 interrupts from the alarm.

**No signal can be lost.** The plan warned of a signal that arrives just before `KVM_RUN` and is missed, and named the `immediate_exit` flag of the run page as the cure. It is not needed here. The alarm counts in guest mode only, so it cannot go off before the guest has run, and the kernel looks for a pending signal before every entry into the guest. A signal from an alarm that was set earlier and arrives late makes `KVM_RUN` return at once with the guest short of its mark: the monitor sees that from W, sets the alarm for what is left, and enters again. `detvm stops` counts these, as returns from the guest that were for another signal.

## 4. Reaching the count

`approach(seen, target, margin)` in `detvm-progress` decides how the guest runs next, from where it stands (`seen`, the counter read after the last return from the guest):

| Where the guest stands | What happens |
|---|---|
| More than `margin` short of the count | It runs freely, with the alarm set for `target − margin` |
| Within `margin` of the count | It runs one instruction at a time |
| At the count | The stop is made: the run loop gets `Exit::WorkReached` |
| Past the count | The stop was missed. The run ends with an error that names both counts |

The margin is 512 (section 8). A free run ends when the alarm's signal arrives, some instructions past the mark, and the steps take the guest the rest of the way: 512 less the skid.

**Only a finished instruction is a place.** A guest that the host interrupted can be anywhere, also in the middle of an instruction that takes many rounds, and its count does not say so. So the monitor makes a stop only when the guest reached the count by a single step, which ends when an instruction is finished. If a free run comes back with the count already reached, that is a missed stop, even when the count is exactly right.

**A guest that exits at or past its count is a miss too.** If the alarm were later than the margin, a guest could get to an instruction that leaves by itself, an `out` say, before the interrupt lands. The exit would then be handed to the board first and the event that was due before it second, in this run and not in another. The monitor reports that as a missed stop and does not hand the exit on.

**A miss is never quiet.** A test asks for the alarm 2 instructions before the count, where the skid is 70 and more. The run ends at once with `Error::Missed`, and `detvm stops --margin 8` prints which stop it was: `MISSED: asked for at w=137326, and the guest came back at w=137388, 62 past it`.

**What the monitor is told.** The counter is read after every return from the guest, since a stop has to know where the guest stands. The monitor's W moves at two kinds of place only: an exit of the guest's own, and a count that was asked for. A host interruption on the way moves nothing the guest can see, as in M4.

## 5. The run loop, complete

DESIGN §6 draws the loop: look at the next event, aim, run, handle. Until M4 the loop only ran and handled. Now, in `detvm-core`:

```
loop {
    deliver    an interrupt the board has pending, if the guest can take it now
    aim        stop_at = the smallest of: the W at which the board's next timer deadline is due,
                         the next point of seeded preemption, the end of the budget of work
    run        (W, exit) = vcpu.run(stop_at)
    count      tell the clock: an exit and its W, or a stop and its W
    handle     the exit, as before. A stop has nothing to handle: the next trip finds what is due
}
```

**Aiming needs the clock read backwards.** Time is `(W × pace + exits × step) × rate + warp`, so "the timer is due at T" has to become "the timer is due at W". `Clock::work_at(T)` is the smallest W at which the clock reads T or more, if the guest causes no exit on the way. Each step of the formula rounds down, so each step back rounds up, and the answer is checked forwards before it is given. A test builds clocks with four paces, three prices for an exit and five rates, gives each a history (exits, a change of rate, an idle jump), and asks each for 400 deadlines one nanosecond apart: at the W the clock names it must read the deadline or more, and one unit of work earlier it must not.

**The answer holds until the next exit.** An exit moves the clock by a step of its own, so the loop asks again after each one. That is the reason "aim" is inside the loop.

**A stop is not an exit.** It is in the trace as a line of its own, `stop` or `preempt`, with the W it was made at, so two runs are compared stop for stop. It does not count against the budget of exits and does not move the clock by an exit's step: the guest did nothing to cause it.

**The CPU says whether it can stop.** `Vcpu::stops_at_work()` is false for a CPU that cannot, and the loop then aims at nothing and behaves as in M4. The scripted CPU of the tests can stop inside a stretch of work, so the loop's side of all this is tested on any machine: ticks at their exact W, a guest that never exits, the interrupt window, host interruptions that move nothing, the budget, preemption, and a recorded run with stops played back.

## 6. Delivery

The loop's first step hands the guest an interrupt when the board has one pending and the guest can take it. With the stop, "when the timer is due" and "when the guest gets the interrupt" are the same W whenever the guest has its interrupts on.

**When the guest has them off,** the loop asks KVM for the exit that comes when the guest can take an interrupt again (`KVM_EXIT_IRQ_WINDOW_OPEN`), as it has since M1. That exit is at a place the guest's own instructions choose, so it is the same in every run. A test pins the whole path to the instruction: a guest sets up a timer, turns its interrupts off, spins for 6,000,000 trips of a loop of two instructions, and then executes `sti` and one more instruction. The tick comes due in the middle of the spin. The interrupt goes in at `w = 12 + 1 + 2 × 6,000,000 + 2`, after the instruction that follows `sti` and not after `sti` itself, with the instruction pointer at `0x103c`, and the guest's handler prints that address.

## 7. Experiment E2: the guests and the harness

E2 asks two things. Does a stop land on the count it was asked for? And how late does the alarm arrive?

### Loops whose state is a function of W

To check a stop, something has to say where the guest should be at a given W. `detvm-core` has eight loops that never call the monitor, each with a listing in the code that says what every instruction does to the registers (`spins.rs`). From the listing, the registers at any W are worked out without running anything:

| Loop | What it is | Why it is here |
|---|---|---|
| `spin-incs` | Four counters and a jump | The plain case |
| `spin-nops` | Thirty `nop`s, a counter, a jump | A CPU finishes several of these in a cycle, so the alarm arrives many instructions late |
| `spin-pairs` | A compare and a conditional jump that is never taken, then two `nop`s, eight times, a counter, a jump | Written to be as dense as code can be on this CPU. It joins a compare and its jump into one operation, so it should finish eight of these instructions in a cycle where it finishes six `nop`s. Of the eight loops this one has the largest skid, by about that much |
| `spin-div` | A division in the loop | Slow instructions: the other end |
| `spin-calls` | A call and a return, with the stack pointer in the state | Pushes and pops |
| `spin-jumps` | A conditional jump taken every second time | Branches that go both ways |
| `spin-sti` | `sti`, an instruction, `cli` | The hold on interrupts after `sti` |
| `spin-rep` | `rep stosb` with 64 rounds, and a counter | One instruction that can be left half done |

The bytes are checked against clang's assembler by `guests/check.sh`, like every built-in guest.

### The harness

`detvm stops <loop>` runs the loop and stops it N times, at counts a seed draws: each gap is between 1 and twice the mean less one, so a count can fall after any instruction, and two counts can be less than the margin apart. At every stop it reads the guest's registers and compares them with the listing's for that W: the instruction pointer, seven registers, the interrupt flag. It also checks that neither the trap flag nor the resume flag is set. One stop that is an instruction off fails the run.

On the way it notes, for every free run, how far past its mark the alarm left the guest (the skid), and for every stop how many single steps it took. At the end it compares the alarm's own count with W. Then it runs the same work again with one stop at the end, and the difference in time, divided by the number of stops, is what a stop costs.

`scripts/e2.sh` is the whole experiment: every loop on all eight fast cores at once with the machine quiet, then on four of them with a busy loop on every CPU and two loops that copy memory, then boots of Linux with a racing program and seeded preemption for the skid in real code, then the planted leak and a margin that is too small.

## 8. Experiment E2: what it found

Run on 2026-12-03 from 01:13 to 02:27: `E2_STOPS=100000 scripts/e2.sh target/release/detvm guest/out`, on the box as section 15 describes it. The log is `.cache/e2-2026-12-03.log` on the box.

### Every stop landed

| Step | Stops | Wrong | Missed |
|---|---|---|---|
| 1. Quiet: eight guests at once, one on each fast core | 5,680,000 | 0 | 0 |
| 2. Loaded: four guests, a busy loop on each of the 24 CPUs, two loops that copy memory | 2,840,000 | 0 | 0 |
| **Both, checked against the listings** | **8,520,000** | **0** | **0** |
| 3. A kernel: 200 boots of Linux with the racing program and a point of preemption every 30,000 instructions | 595,258 | no listing | 0 |

A stop in steps 1 and 2 is right when the instruction pointer, seven registers and the interrupt flag are the listing's for that count, and neither the trap flag nor the resume flag is set. In step 3 nothing says where a kernel should be, so that step adds to the record of the skid. All 200 boots ran to their end, and a missed stop would have ended one. That a kernel's stops are exact is what the twin boots of section 10 show.

Step 2 was harsher than the script makes it. While it ran, the box also ran the test suite, the checks of the command, the test rig three times and the loaded hundred seeds of section 10. Step 3 ran next to two more runs of the rig, so its boots were not on a quiet box either.

Also in steps 1 and 2:

- **4,400 million single steps,** and no step added more than one to the count.
- **The alarm's count and W agreed** at the end of all 96 runs.
- **21,628 stops needed no alarm:** the count was within the margin of where the guest already stood.
- **No system-management interrupt** was reported by the CPU.

### How late the alarm arrives

For each loop: the skid in instructions, and the single steps a stop then took.

| Loop | Quiet: half at most | 999 in 1,000 at most | Most | Steps, mean | Loaded: half at most | 999 in 1,000 at most | Most | Steps, mean |
|---|---|---|---|---|---|---|---|---|
| `spin-pairs` | 194 | 209 | 235 | 318 | 91 | 196 | **270** | 418 |
| `spin-nops` | 153 | 164 | 208 | 358 | 71 | 162 | 208 | 439 |
| `spin-incs` | 130 | 151 | 207 | 382 | 66 | 161 | 206 | 445 |
| `spin-jumps` | 58 | 200 | 228 | 440 | 87 | 178 | 220 | 425 |
| `spin-calls` | 29 | 130 | 130 | 442 | 66 | 104 | 130 | 445 |
| `spin-div` | 27 | 30 | 36 | 484 | 27 | 36 | 38 | 485 |
| `spin-sti` | 19 | 22 | 24 | 492 | 11 | 21 | 24 | 500 |
| `spin-rep` | 13 | 18 | 18 | 6,754 | 8 | 15 | 19 | 6,818 |

Each number is the largest over the cores of that step. A stop in `spin-rep` takes thousands of steps because every round of its string instruction is a step.

All interrupts of the alarm, by how late they came:

| Instructions late | The eight loops | The kernel |
|---|---|---|
| 0 to 63 | 4,072,009 | 458,714 |
| 64 to 127 | 1,876,267 | 104,298 |
| 128 to 191 | 2,000,719 | 22,030 |
| 192 to 223 | 549,328 | 1,302 |
| 224 to 255 | 43 | 352 |
| 256 to 287 | 6 | 6 |
| 288 and more | 0 | 0 |
| **All** | **8,498,372** | **586,702** |

**The largest skid was 285 instructions,** in a boot of Linux. The largest in a loop was 270, in `spin-pairs` under load.

What the numbers say about the skid:

- **It follows how fast the code runs.** Between the counter running over and the CPU acting on it, a number of cycles pass, and the guest goes on finishing instructions. A loop of divisions gets 27 instructions further, a loop of `nop`s 153, and the densest loop 194.
- **Load moves the usual value and not the largest.** Under load a busy loop runs on the other thread of the guest's core, and a dense loop's usual skid is half as large. The largest values stayed where they were, or grew.
- **Real code has the longer tail.** More than half of the kernel's interrupts came 48 to 63 instructions late, well under the dense loops', and the kernel still produced the latest interrupt of the whole experiment. Twelve interrupts in nine million came more than 255 late.

### The margin: 512

`MARGIN` in `detvm-progress` is 512, as it was before the experiment. The reasons it stays:

- **It is 1.8 times the largest skid seen here,** and 1.7 times the 301 that Bedrock saw on another CPU.
- **Smaller is not safe.** A margin of 320 would have been enough for every stop above. But the tail does not end at a wall: the few interrupts past 255 are spread up to 285, and nine million stops say nothing about one in a thousand million.
- **Larger costs every stop.** Each instruction of margin is one more single step, 2.5 µs, at every stop.
- **A margin that is too small cannot make a wrong run.** The guest comes back past its count, and the run ends with an error that says so (section 4). Step 5 of the experiment asks for the alarm 8 before the count and gets exactly that: `MISSED: asked for at w=137326, and the guest came back at w=137467, 141 past it`.

The margin belongs to this CPU, this microcode and this kernel, like the count itself.

### Two runs that ended early, and what they found

The first two full runs of E2 did not finish. Each ended in the quiet step with M4's error for a hole in the count: "the guest's thread ran for a while with nothing counting its work". The first run lost `spin-sti` and `spin-rep` that way. A rerun of `spin-sti` alone, under load, then passed 400,000 stops. Nothing was wrong with the box: no other user of the counters, no heat, and the thread never left its core.

For the second run the error was made to say which counter it was about and what the kernel reported. It came back in `spin-calls`:

```
on CPU 4, in the run with the stops: ... (the counter of the guest's work:
switched on for 74869385627 ns, on the hardware for 74869388107 ns of them)
```

The counter was on the hardware for 2,480 ns longer than it was switched on, which cannot be. A hole would show the other way round.

The kernel keeps two times for every counter: how long it has been switched on, and how long it was on the hardware. They are equal when no count was lost, and that is M4's check at every read. The kernel's read (`__perf_event_read_value`) picks the two up one after the other, with nothing that holds them together. This kernel may take the CPU away from a thread almost anywhere (`CONFIG_PREEMPT_LAZY`), also between those two lines. Both times have then moved on by the time the second is picked up, and the read hands out an old first and a new second.

- **How it is known:** from the kernel's source and from the one line above, which it explains. It was not traced in the kernel.
- **How often:** four times in about ten thousand million reads, over the three runs. M4 read the counter once for each exit and never met it. A stop reads it once for each single step, and one run of E2 makes 4,400 million of those.
- **The fix:** a read whose two times disagree is made again, at once. A hole in the count is still there at the second read, and that is still an error. A read that was caught between the two is not. The rule is a few lines in `detvm-progress` with four tests, and `detvm stops` reports how many reads were made twice.
- **In the run recorded here:** one read was made twice, in `spin-jumps` on CPU 0, and the stop it belonged to was exact like the rest.

The lesson is M4's again: a check that fires is not yet a finding about the thing it checks. Here it was a finding about the check.

## 9. Seeded preemption

A guest with one CPU runs its threads in turns, and its timer decides when a turn ends. On a deterministic machine the timer fires at the same instruction in every run, so the threads take turns at the same places every time, and a bug that needs two threads to meet at one particular place never shows. Seeded preemption moves the places.

**How.** `--preempt N` draws points of the guest's work from the seed, N units apart on average: a gap is between 1 and 2N − 1, each length as likely as any other. The row of numbers is the seed's, under a name of its own (`Stream`, a xoshiro256** generator filled from the seed and a purpose, in `detvm-core`'s `seed.rs`), so it does not disturb the kernel's random numbers and they do not disturb it. The points are in units of work and not in nanoseconds, because a nanosecond is eight instructions long and a point should be able to fall between any two.

At a point the monitor stops the guest, and lets the time up to the board's next timer deadline pass at once, as it does when the guest halts. The guest's own timer fires there. The kernel's tick handler runs, takes the time away from the running thread, and its scheduler may switch.

**Why the clock jumps, and no extra interrupt is injected.** DESIGN §13 says "extra timer interrupts at seeded times". An interrupt with no tick behind it would be a timer that fired while the guest's clock said it was not due: the kernel would count a tick too many, and its clock and its timer would disagree, in a way real hardware never shows. Letting time pass is what a real machine does when a hypervisor takes the CPU away for a moment: afterwards the clock and the timer agree. The price is that every point costs the guest up to one tick of its time (4 ms at the guest's 250 ticks a second).

**Which seed.** The points come from the run's seed. `--preempt-seed` gives them a seed of their own, so that the seed the kernel starts its random numbers from can stay the same while the interleaving changes (section 10 has what that does and does not keep still). The record of a run has both.

**In the state.** The generator, the next point and the number of points reached are a piece of the machine's state and are in every state hash. A point is a line `preempt` in the trace.

## 10. A program with a race

`detvm-guest-race` is in the initramfs as `/race`. Two threads each add one to a shared number N times, and each addition is a load, a short pause and a store, with no lock. Whenever one thread is switched out between its load and its store, the other's additions in between are lost when it comes back. The program prints what is left of 2N.

`detvm.race=N` on the kernel's command line runs it at boot (`--append` adds words to the command line). With N = 300,000 the program adds some 13 million instructions to a boot, under 2 ms of the guest's time, and the guest's timer ticks every 4 ms. Without preemption three boots with three seeds lost nothing: no thread was switched out in the middle. The bug is there and no such run shows it. With seeded preemption the switches come every 100,000 instructions on average, somewhere else for every seed:

| Boot | Points of preemption | What is left of 600,000 |
|---|---|---|
| No preemption, seed 0, 1 or 2 | 0 | 600,000 each time |
| `--preempt 100000 --seed 0` | 523 | 333,304 |
| `--seed 1` | 516 | 328,682 |
| `--seed 2` | 474 | 345,981 |
| `--seed 4` | 519 | 414,616 |
| `--seed 7` | 516 | 385,211 |
| `--seed 0 --preempt-seed 1` | 517 | 294,555 |
| `--seed 0 --preempt-seed 2` | 480 | 334,449 |

**A hundred seeds, twice** (`scripts/preempt-seeds.sh`, 2026-12-03). Each seed was booted twice, once on CPU 14 and once on CPU 0. The first hundred ran with a busy loop on every CPU of the box and two loops that copy memory, the second with the box quiet (`LOAD=0`):

- 100 pairs of 100 were identical, both times: every event, every state hash, all of memory.
- A hundred boots had 51,279 points of preemption in all, 474 to 538 each.
- The hundred seeds left a hundred different numbers, from 294,646 to 414,616. Between 31% and 51% of the additions were lost.
- The loaded hundred and the quiet hundred agree seed for seed, in the number of points and in what the race left. The quiet run also printed each seed's fingerprint: a hundred different ones. The twenty seeds that `scripts/test-kvm.sh` boots under load came to the quiet run's fingerprints, twenty of twenty.

**The same seed, every time.** Seeds 0 and 7 were then booted ten times each, on eight cores: ten identical runs, and the number of the hundred's run both times (333,304 and 385,211).

**What a preemption seed of its own keeps still, and what it does not.** With `--seed 0` and three preemption seeds the kernel's boot id was the same in all three boots. The 16 bytes it gave from `/dev/urandom` were the same in two and different in the third. The kernel is given the same seed each time, and it also stirs the times of its interrupts into its pool, and preemption moves those times. So the interleaving is not the only thing a preemption seed changes.

## 11. The budget of work

M0 gave every run a budget of exits, so that a guest that loops through the monitor for ever is ended. A guest that loops without an exit never used it up. Now a run also has a budget of work: `--max-work N` ends the run when the guest has done N units, at exactly N when stops are exact (`work limit reached`, status 3). Where W is counted there is a default: 100,000,000,000 for a flat guest and a hundred times that for a kernel.

`detvm run spin-incs --max-work 1000003` ends at `w=1000003`, in the middle of the loop, on every core, with the same registers.

The guard of M3, which ends a run whose guest has not come back for a minute of real time, is still there. With stops it has little left to guard: a guest whose alarm never rings.

## 12. What a stop costs

Measured on 2026-12-03 with the box quiet, on one core: `detvm stops --stops 5000 --cpu 2`. E2's quiet step, with eight guests at once, gives the same numbers within 1%.

| Loop | Single steps for a stop, mean | A stop | A single step |
|---|---|---|---|
| `spin-pairs` | 319 | 0.79 ms | 2.47 µs |
| `spin-nops` | 359 | 0.88 ms | 2.45 µs |
| `spin-incs` | 382 | 0.94 ms | 2.47 µs |
| `spin-jumps` | 441 | 1.10 ms | 2.48 µs |
| `spin-calls` | 443 | 1.10 ms | 2.49 µs |
| `spin-div` | 484 | 1.19 ms | 2.46 µs |
| `spin-sti` | 492 | 1.22 ms | 2.47 µs |
| `spin-rep` | 6,755 | 16.9 ms | 2.50 µs |

**A stop costs its single steps, and nothing else that can be seen.** A step is 2.5 µs: an entry into the guest, one instruction, the way back to the monitor, and a read of the counter (0.43 µs of it, from M4). The time of a stop divided by its steps is the same 2.5 µs for a stop of 319 steps and for one of 6,755, so the alarm's interrupt and its signal are lost in the rounding.

The number of steps is the margin less the skid. So a stop costs 0.8 to 1.2 ms, and slow code, where the alarm is nearly on time, pays the most. DESIGN §8 expected "a few hundred single-steps per precise stop": it is 320 to 490.

Under load a stop took 2.3 to 4.2 ms in E2, because the guest's thread shares its CPU.

### How many stops a guest needs

A stop is needed only when something comes due while the guest is computing. One core, the box quiet:

| Guest | Its clock at the end | Stops | Single steps | Real time |
|---|---|---|---|---|
| A boot of Linux | 1.03 s | 0 | 0 | 0.16 s |
| The same with `--events exits` | 1.03 s | | | 0.13 s |
| The same with the racing program, no preemption | 1.03 s | 0 | 0 | 0.15 s |
| A boot, then a process that spins for a second (`detvm.spin`) | 2.04 s | 251 | 101,000 | 1.12 s |
| A boot with the racing program and a point of preemption every 100,000 instructions | 2.76 s | 523 | 332,000 | 1.06 s |

- **An ordinary boot needs no stop.** Every tick of its timer comes due while the guest is idle or at one of the guest's own exits. With stops on and with stops off it is the same run: 26,343 exits, W = 36,074,218, fingerprint `f14b39607d90a235`. It takes 0.03 s longer with stops on, which fits the alarm being set before each of the 26,343 entries into the guest, at about a microsecond each.
- **It is a near thing.** M4's guest differs from this one by the racing program in the initramfs. Its boot has one tick that comes due in the middle of a computation: one stop, 449 steps, and a fingerprint that differs from M4's. With `--events exits` the same command gives M4's fingerprint, `f4846b21d2820079`. A boot of this guest with no seed, where the kernel waits for random numbers, has five stops.
- **A guest that computes needs one stop for each tick of its timer,** 250 a second with this guest kernel. The spinning process costs 251 stops and 0.25 s of single steps for its second.
- **Seeded preemption needs one stop for each point.** The 523 stops are 0.82 s of that run's 1.06 s.

So the plan's question has two answers. A boot needs no stops per second of its time, or a handful. A busy guest needs 250, and they cost a quarter of a second of real time for each second of the guest's.

### Where it gets slow

- **Many stops.** Hundreds a guest second are affordable and thousands are not: 1,000 stops are a second of real time. DESIGN §8 said so before anything was measured.
- **A string instruction next to a stop.** Every round of a `rep` is a step (section 2). E2's 200 boots, with a point of preemption every 30,000 instructions, show what that does: the average stop took 550 steps where the loops took 320 to 490, nine boots had a stop of more than 100,000 steps, and the longest took 869,885, two seconds for one stop. Which instruction that was has not been looked up. A kernel copies and clears memory by the megabyte while it boots. The stop is correct, and the guest cannot tell how long it took. Section 20 has a way around it.

## 13. The planted leak

`--leak no-step` makes the stop where the alarm leaves the guest, without the steps: the monitor calls that place the count. From then on its W is ahead of the truth by what was left to go, a different amount in every run.

- In E2 the registers are not the listing's: `detvm stops spin-nops --leak no-step` ends with `NOT EXACT` and status 1.
- In the twin check two runs differ: `detvm twin` of a guest that a timer interrupts turns red with status 1, and names the first event that differs.

The milestone's check 7 said "a build option". It is an option of the command, like the leaks of M2, M3 and M4: a leak that needs another build is a leak nobody runs. The plan has a dated note.

One thing about the leak was learned on the way. In the tick guest's loop of two instructions the alarm arrives almost the same number of instructions late every time, and four leaking runs came out the same. The check uses the tick guest with forty `nop`s added to its loop, where the skid spreads over a hundred instructions and every run differs. A leak that does not show on one guest is still a leak: the skid is the host's, and the next microcode can change it.

## 14. Records, replay, and the command

A run's record has five more lines: `events` (exact or exits), `preempt` and `preempt seed`, `max work`, and `devices` for a flat guest that wants a PC's devices around it. `detvm replay` runs a recorded run again with its stops and its points of preemption and compares.

New in the command:

| | |
|---|---|
| `detvm stops [<loop>]` | Experiment E2 |
| `detvm step <guest>` | A flat guest, one instruction at a time, with W and the registers after each |
| `--events exact\|exits` | Where the guest gets what it does not cause itself. `exact` is the default whenever W is counted. `exits` is M4's behaviour |
| `--preempt N`, `--preempt-seed N` | Seeded preemption |
| `--max-work N` | The budget of work |
| `--append WORDS` | More words for the kernel's command line |
| `--pc` | A flat guest gets the devices of a PC: the timer and the interrupt controller |
| `--leak no-step` | The planted leak |
| `detvm host` | Two more lines: `step: yes` or `no`, and `stops: exact` or `exits` |

A new built-in guest, `tick`, is what check 1 runs: it sets up the timer and the interrupt controller, counts in a loop of two instructions, and its interrupt handler prints the address the tick found the loop at and the count, eight times.

**No quiet fallback.** On a host that counts and cannot step, a run that would need stops is refused, and the message names `--events exits`.

## 15. The host

`scripts/host-check.sh` has three more lines: whether KVM has the second part of the patch, whether detvm can stop a guest at an exact count here, and how often the kernel lets a counter interrupt (`perf_event_max_sample_rate`). It still changes nothing.

The box is as M4 left it: the NMI watchdog, swap and KSM on, no core kept free, turbo off. Exact stops needed none of the missing settings.

**The kernel's limit on counter interrupts moves by itself.** `perf_event_max_sample_rate` was 100,000 a second when E2 started. During the loaded step the kernel lowered it to 79,000, and its log says why: one of these interrupts took 2,505 ns to handle, where it allows 2,500. detvm's alarm is nowhere near either number: one interrupt for a stop, and a stop takes most of a millisecond. If the limit were ever reached, the kernel would switch the alarm off until its next timer tick. Two things keep that from doing harm. The alarm is a counter of its own, so W goes on counting. And detvm sets the alarm's period before every use, which the kernel takes as the end of such a hold (`__perf_event_period` in its source).

**A reboot means E2 again,** as it means E1 again: the modules are gone until they are loaded, and a margin belongs to a CPU, its microcode and a kernel.

## 16. What running it showed

Everything here is from the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-44 with both parts of the patch in its KVM modules, guest kernel 6.18.66.

`scripts/test-kvm.sh` passes: 297 tests, 57 of them under KVM, 161 checks of the command, the same 161 again on other cores with every CPU busy, and twenty seeds of preemption under load. The lint is clean for four targets, and `cargo doc` builds without a warning.

The milestone's seven checks:

| Check | Result |
|---|---|
| 1. A guest program that spins for ever with interrupts on is preempted, at the same W in every run | **Yes.** The `tick` guest counts in a loop of two instructions and never calls the monitor. Its timer's interrupt finds it at W = 7,998,792, then 15,845,568, then 23,692,352, eight times, at those counts on eight cores (fingerprint `8df036cdf7cf6d12`), and again with every CPU busy. In Linux, a shell loop that spins is preempted by the kernel's timer 251 times, and two boots of that are identical. With `--events exits` both guests hang, as before M5 |
| 2. A stop requested at W lands at W: a million stops with random targets, zero misses | **Yes.** 8,520,000 stops in eight loops, each compared with the listing: none wrong, none missed (section 8) |
| 3. E2 is recorded: the distribution of the skid, its maximum, the margin | **Yes.** 9.1 million interrupts of the alarm, the latest 285 instructions late, the margin 512 (section 8) |
| 4. Twin boots are identical with seeded preemption on, for 100 seeds, and with the second run on another core under load | **Yes, both ways.** A hundred seeds with the box quiet and the same hundred with every CPU busy, each seed booted on CPU 14 and on CPU 0: 200 pairs of 200 identical, 51,279 points of preemption in each hundred. The two hundreds also agree with each other, seed for seed (section 10) |
| 5. Different seeds reach different interleavings | **Yes.** The racing program ends with a hundred different numbers for a hundred seeds, 294,646 to 414,616 of 600,000, and with 600,000 for every seed without preemption. Seeds 0 and 7 give their number ten times of ten (section 10) |
| 6. The cost of one stop is measured, and the stops a boot needs per second of its time | **Yes.** 0.8 to 1.2 ms a stop, which is 320 to 490 single steps at 2.5 µs. A boot needs none, a guest that computes 250 a second (section 12) |
| 7. Planted leak: without the step to the target, the twin check turns red | **Yes.** `--leak no-step`: two runs of the tick guest with a longer loop differ at their first stop (`rip=0x1038` in one, `0x1060` in the other), two preempted boots of Linux differ at their fifth event, a point of preemption, and E2 itself says `NOT EXACT`, 200 stops of 200 wrong (section 13) |

Things the runs showed that the checks did not ask for:

- **M4's run is still M4's run, after a reboot and after M5.** The box was rebooted between the two milestones. M4's command, built again from its commit, boots M4's guest to M4's fingerprint, `f4846b21d2820079`, on four cores. M5's command gives the same fingerprint for that guest with `--events exits`.
- **A preempted run replays from its record:** `detvm replay` of a boot with 523 points of preemption is the recorded run, exit for exit.
- **A budget of work ends a run at exactly its count:** `--max-work 1000003` ends `spin-incs` at `w=1000003` on four cores, and a boot of Linux at `w=20000000` twice, with the same fingerprint.
- **The steps a stop takes are the host's business.** Three boots of the same seed took 331,520, 332,137 and 332,168 single steps for their 523 stops, and were the same run.

## 17. Other hosts

A stop at an exact count needs an Intel CPU, its hardware counters, and both parts of the patch. Every other host runs what it can and says what it cannot. The three runs of the test rig below were made on 2026-12-03 with the final code.

| Host | What `detvm host` says there | What ran |
|---|---|---|
| The rig, emulated: an AMD CPU in QEMU, Linux 6.18 with both parts of the patch | `step: no`, `work: none`, `stops: exits` | 57 tests under KVM and 94 checks of the command pass. The new capability answers 0 on AMD, as the patch says it must. The tests of the step and of the stop see that and leave themselves out |
| The rig with stock KVM (`RIG_KERNEL=stock`) | `counter: host`, `step: no`, `stops: exits` | 57 tests and 73 checks pass: what a host with no patch at all can run |
| The rig on the box's own CPU (`RIG_KERNEL=host RIG_ACCEL=kvm`): Ubuntu's 7.0.0-44 kernel in a virtual machine, with the modules `host/modules/build.sh` wrote | `step: yes`, `work: none`, `stops: exits` | 57 tests and 97 checks pass. The five tests of what a step does run for real here, on Intel's side of KVM. The twelve tests of the stop leave themselves out, because a virtual machine has no counters |
| The CI runner: an AMD machine with stock KVM and no counters | | M5 has not run there: M4's commit is the last one pushed. On that commit three of the four jobs pass. The fourth, the rig, has failed since M3, at one line of the rig's script: the workflow asks cargo for coloured output, and the script then could not find the names of the test programs in it. That was found while closing M5, reproduced on the box and fixed, and the rig passes on the box with the workflow's settings. The fix has not run on the runner |
| A Mac | | Not tried. The lint passes for both of its targets, and the tests against the scripted CPU need no KVM |

On a host that cannot stop a guest, guests run with events at exits, which is M4's behaviour: what a guest does not cause itself reaches it at its next exit. A guest that computes without an exit then gets no interrupt, and the guard of M3 ends it. Where the host does not count a guest's work at all, that is the only way there is. Where it counts and cannot step, the command wants `--events exits` said in so many words (section 14).

## 18. Decisions made while building

| Decision | Why |
|---|---|
| The CPU's monitor trap flag, through a second part of the KVM patch. Not `KVM_SET_GUEST_DEBUG` | KVM's step sets the trap flag where the guest reads it. Section 2 |
| The step was tried in a nested VM before the module was loaded | A wrong module in the box's kernel takes the box down |
| A second counter as the alarm | The kernel may switch a counter that interrupts off for a while. Section 3 |
| A margin of 512 | Section 8 |
| Only a single step makes a stop | A count is a place only after a finished instruction. Section 4 |
| A missed stop ends the run, also when the guest exits past its count | Late is a different run. Never quiet |
| A read of the counter whose two times disagree is made once more, and only a second disagreement ends the run | The kernel hands out the two times one after the other and can be caught between them. A real hole in the count is still there at the next read. Section 8 |
| If the alarm's count and W differ at the end of a run, E2 is not exact | They count the same thing. One of them would be wrong |
| A stop is a line in the trace and no exit | The guest did not cause it. It costs no exit's step on the clock and nothing of the exit budget |
| `--events exact` is the default wherever W is counted | The exact W is the point of counting. `exits` stays, for hosts that cannot step and for comparing with M4 |
| No quiet fallback to `--events exits` | A run delivered another way is another run |
| Preemption lets time pass. It injects nothing | The guest's clock and its timer must agree. Section 9 |
| Points of preemption in units of work | A point between any two instructions |
| A seed of its own for preemption, on request | The kernel's random numbers can stay put while the interleaving moves |
| Loops with a listing for E2 | Without one, a stop can only be compared with another stop, and two stops that are wrong the same way agree |
| The planted leak is an option of the command | As in M2 to M4. Section 13 |
| `--leak host-work` delivers at exits, and refuses `--events exact` | A stop at a count that the host changes lands nowhere in particular, and that leak is about the count |
| A default budget of work | A guest that spins without an exit and without a timer should end without waiting for the guard |
| `immediate_exit` is not used | Section 3 |
| The counter is still read with a system call | Section 12 has what it costs. Mapping it is a thing to try |

## 19. What M5 does not do

- **No stop without the steps.** A stop costs a few hundred single steps, each a round trip through the kernel. A CPU feature that stops on the instruction itself (PEBS) needs code in the kernel and belongs to M10.
- **No stop on AMD.** AMD's virtualization has no monitor trap flag. On an AMD host `detvm host` says `step: no`, and a guest gets what is due to it at its exits (`--events exits`).
- **Nothing here says anything about another CPU, another microcode or another kernel.** The skid is the CPU's, and the path from the counter's interrupt to the signal is the kernel's. `scripts/e2.sh` is how to find out.
- **A string instruction in the margin is stepped round by round.** The longest stop seen took 869,885 steps, two seconds (section 12). It is correct and slow.
- **The margin is one number.** In slow code the alarm arrives 30 instructions late and the other 480 are stepped for nothing.
- **Seeded preemption costs the guest time.** Every point jumps the guest's clock to its next tick, up to 4 ms. A run with many points is a run in which much more time passes.
- **The seed's points are not searched.** Which points find a bug is for an explorer to learn (M8). Here the points are a row of random numbers.
- **The counter is still read with a system call,** once for every single step.
- **System-management interrupts were not seen,** as in M4. The CPU reported none in any run of E2.
- **The test rig cannot stop a guest.** The emulator has no counters and its CPU is AMD's. What is tested off the box: the run loop's side against the scripted CPU, on any machine, and the single step alone in a nested VM on an Intel machine.

## 20. Things to try

- **A second alarm.** After the first interrupt the guest is 280 to 510 instructions short of its count. A second alarm 256 before the count would leave 20 to 255 to step. That halves the steps for the price of one more interrupt.
- **Step over a string instruction in one go.** When a step leaves the instruction pointer and W where they were, the guest is inside one. A hardware breakpoint on the next instruction would let it finish at full speed. KVM's breakpoints for a debugger have to be checked for what the guest can see of them first, as the single step was.
- **Map the counter into memory** and read it with one instruction. M4 measured the read at 0.43 µs, a sixth of a single step.
- **Step in the kernel.** A third part of the patch could step until the counter reads a given value and return once. It would take the round trip to user space out of every step.
- **E2 with turbo on,** and after the next microcode update. A core that changes speed changes how many instructions fit into the time an interrupt takes.
- **Fewer ticks in the guest.** A busy guest needs one stop for each tick of its timer, 250 a second. A guest kernel with 100 ticks a second, or one that stops its tick while one task runs, needs fewer.
- **Price an exit at what it costs,** carried over from M4: 2,700 ns in place of 1,000. It changes every fingerprint, so decide before M6.
