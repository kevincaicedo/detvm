# M7: snapshots

Written 2026-12-03. What milestone M7 built, how it works, and what running it showed. Section 15 goes through the milestone's six checks one by one.

## 1. What M7 is

A running machine can be saved, and be that machine again. A **snapshot** is everything the machine is at one moment: the CPU's registers, every device with what it has in flight, the clock, the queue of events to come, the generators, the count of the guest's work, and all of its memory. Two things are done with one:

- **It is put back in place.** The same VM goes back to the earlier moment and runs on from there. Under the Redis workload of M6 that takes half a millisecond, and the guest then does exactly what it did the first time: the same exits at the same counts of work, the same state hash at every burst.
- **It is the start of many machines.** The snapshot's memory goes into a file that is sealed, and any number of new VMs map that file privately. Each runs on a core of its own, at the same time as the others, with seeds of its own. Eight of them run the workload to its end side by side, and each is the same run again when it is run alone.

Until M6 a run was a line: it began at the boot and went to its end. With snapshots it is a tree. The boot and the database's start are paid once, and every question about what the system does afterwards starts from there.

Six things were built:

- **The clean point** (section 2): a way to bring a CPU to a place between two instructions, with nothing half done inside the host's kernel, without the guest being able to tell.
- **The CPU's whole state, out and in** (section 3), and the count of the guest's work going on from where it was (section 4).
- **The board's state** (section 5): every device, the event queue, the generators, as plain data.
- **A list of changed pages that is always kept** (section 6), and on it **a hash of memory that is corrected page by page** (section 7). Every state hash of every recorded run now covers memory. Until M6 memory was compared once, at the end.
- **A new crate, `detvm-snap`** (sections 8 to 10): the memory of a snapshot as a tree of shared pages, snapshots taken and put back in place, and snapshots sealed and branched.
- **Two commands and a script** (sections 12 and 13): `detvm rewind`, `detvm branch` and `scripts/snapshots.sh`, with three planted leaks.

What running it showed that nobody had planned for:

- **KVM changes one field of a CPU's state when the state is put back.** A segment register that the guest loaded with the null selector comes back with another type. The guest cannot tell, and the state hash could: the first restore of a Linux guest was red for that alone (section 3).
- **An exception that is waiting comes back as one that was delivered,** unless the monitor asks KVM to keep the two apart. One capability, switched on in every machine now (section 3).
- **KVM reports an exception's number long after the guest has taken it,** and which number is left behind depends on the host. On the box no restore ever showed it. In a virtual machine on the box the first restore did (section 3).
- **Some instructions cannot be finished from outside.** A copy out of a device's register is one exit per byte, and finishing one byte leads to the next. A snapshot waits for the next burst there. Under the database it never had to: every one of more than 10,000 burst boundaries that were asked was a clean point (section 2).
- **A snapshot's price grew with the length of the run,** by a quarter of a millisecond for every second, with no page to show for it. The board's journals were being copied, line by line. They are now lists whose copies share their lines (section 5).
- **A snapshot moved one line of a trace by three bytes, in one run of six.** A clean point puts the guest's instruction pointer past its last instruction. When the very next thing the run loop does is hand the guest an interrupt, the trace's line for that carries the pointer. The milestone's own script found it, in the third seed it ran with preemption, after every test and check had passed (section 2).
- **A guest under a database writes 650 pages in 100 ms and 180 of them between two state hashes, 0.8 ms apart.** The same few pages are written over and over. So a snapshot is cheap at any distance, and a hash of memory at every burst is not free: it reads those 180 pages every time (sections 7 and 14).
- **What a restore costs is not only pages.** Putting 650 pages back takes 0.2 ms. Throwing away what the guest did since the snapshot, its trace and what its devices noted, takes as long again after 100 ms of the guest's time (section 14).
- **The size of memory is left in two places.** The host hands its list of written pages over as one bit for every page there is: 12 µs for each GiB of guest memory, each time the list is read. And a run reads all of its memory once, at its end, to check the hash. It was in two more until they were measured: a branch began with a copy of a number for every page, 10 ms for 3 GiB, and a run ended with a copy of all of memory (sections 7 and 14).

## 2. The clean point

M0's trace already showed the problem. After a guest writes to a port, the CPU's instruction pointer is still on the `out` instruction. The exit comes in the middle: the monitor does the device's part, and the host's kernel moves the guest past the instruction at the start of the next `KVM_RUN`. A read is worse. The monitor's answer sits in the page it shares with the kernel, and the kernel copies it into the guest's register when the guest is entered again. A read of the time-stamp counter, an access to a device's register and an access to a model-specific register all work that way.

None of that is in the registers KVM shows. A state read at such a moment and put back later is a guest that stands before an instruction it has already half executed, with the other half lost.

`KVM_RUN` has a flag for this, `immediate_exit` in the shared page. With it set, the kernel finishes what the last exit left open and comes straight back without entering the guest. `KvmVcpu::settle` does that one call. It was read in the source of the box's kernel before it was relied on: the unfinished instruction is completed first, and the check for the flag comes after.

**The guest cannot tell, and neither can the run.** No instruction is executed and W does not move. The same thing happens that would have happened a moment later. One detail needs care. Between two bursts the run loop asks the CPU three questions: can the guest take an interrupt now, has it switched interrupts on, and where does it stand. The kernel's answers are newer after this call than the ones the run loop would have seen without it. So `settle` keeps all three as the guest's last exit left them, and the CPU goes on giving those until the guest has run again. They are part of a saved state too, and a CPU that is put back gives the answers of the snapshot's last exit.

The first two were built in from the start: with a newer answer, a run with a snapshot in it would hand over an interrupt at another place than the run without. **The third was found by a run.** When the run loop hands the guest an interrupt it writes a line into the trace, with W and the guest's instruction pointer. After a read of the counter the pointer is still on the `rdtscp`, three bytes long. At a clean point the kernel has moved it past. So when a snapshot was taken at a burst boundary and the next thing was an interrupt, the line read `rip=…e7f3` where the run without snapshots reads `rip=…e7f0`: the same W, the same interrupt, the same guest in every register and every byte, and a trace that differs in one line. An interrupt is seldom the first thing of a burst. `scripts/snapshots.sh` met the case in the sixth of its six runs, seed 2 with preemption, at line 105,603 of the trace, after the tests and both passes of the command's checks had been green. Now the registers the run loop reads are kept with the other two answers. The state hash and a saved state read the CPU as it is. A test shows both sides, and that run is one of the command's checks.

**An instruction that goes on to another exit.** `rep movsb` from a device's address into memory reads one byte per exit. Each byte comes out of KVM's emulator, and finishing one byte starts the next: the call with `immediate_exit` comes back with a new exit and not with "done". That exit must not be lost. `settle` keeps it, the next `run` returns it as if nothing had been, and until then `settle` answers `false`: this is not a clean point, take one more burst and ask again. A test does exactly this with a guest that copies three bytes from above its memory, and finds the boundaries clean, not clean, not clean, clean.

A repeated write to a port is not such a case, which was the first guess. KVM hands those over one item per exit with the registers already written back, and every one of those exits is a clean point.

Under the Redis workload no boundary was unclean. The command counts how often a snapshot had to wait, and in none of the runs of this milestone did it print that line.

**What a restore does with an open instruction.** A machine that is put back into a snapshot may itself be in the middle of an instruction. That half must not be finished later, on top of the state that was put back: the kernel would move the restored guest past an instruction it never executed. So `restore` first lets the kernel finish whatever is open, as often as it takes, throws the result away, and then writes the state.

## 3. The CPU's state

`KvmVcpu::save` reads it and `KvmVcpu::restore` writes it, as one value, `CpuState`. It is plain data and can go to another thread and into another CPU made the same way.

| What | Read with | Holds |
|---|---|---|
| Whether the CPU runs | `KVM_GET_MP_STATE` | Running, or halted |
| General registers | `KVM_GET_REGS` | The sixteen registers, the instruction pointer, the flags |
| Segment and control registers | `KVM_GET_SREGS` | Segments, descriptor tables, `CR0` to `CR4`, `EFER` |
| Vector state | `KVM_GET_XSAVE2` | The floating-point and vector registers, in the CPU's own layout |
| Which parts of it are in use | `KVM_GET_XCRS` | `XCR0` |
| Debug registers | `KVM_GET_DEBUGREGS` | `DR0` to `DR7` |
| Model-specific registers | `KVM_GET_MSRS` | The 13 the guest writes itself (M2's list) |
| Events | `KVM_GET_VCPU_EVENTS` | An exception or interrupt on its way, the interrupt shadow, a waiting NMI |
| W | this crate | The count of the guest's work |
| The run loop's view | this crate | The three answers of section 2 |

The order is Firecracker's, both ways. Reading starts with `MP_STATE`, because that call can itself change what the others report, and ends with the events. Writing goes: whether the CPU runs, general registers, segment and control registers, vector state, `XCR0`, debug registers, model-specific registers, and the events last, because writing registers can clear them.

**Why 13 model-specific registers are all of them.** A CPU has thousands, and KVM keeps values for many. M2's rule is what makes a short list complete: the guest reaches 13 registers directly, and every other access goes to the monitor, which answers from a table or refuses. So no other register of KVM's can hold anything a guest put there. A new VM has them as the first one had them.

**No interrupt controller in the list.** Firecracker's order has the local APIC in it. This machine has none: the APIC is switched off, and the two 8259 chips are the board's (section 5).

Four things were found by running it.

**A waiting exception.** The `msr` guest of M2 reads a register the monitor refuses, and KVM then has a general-protection fault waiting for it. KVM knows two states for an exception: waiting, which means not yet begun, and delivered, which means the CPU was already on its way into the handler. `KVM_GET_VCPU_EVENTS` reports both as "delivered" unless the monitor has switched on a capability, `KVM_CAP_EXCEPTION_PAYLOAD`. What was seen: saved at that point and put back, the state read `exception_pending: 0` where it had read `1`, and the test that puts a CPU back at every exit failed at exit 480 of that guest. What the kernel's source says would follow, and what no guest here was seen to do: the fault is then delivered as one already begun, without the resume flag that a fault which is delivered for the first time gets in the flags it saves. The capability is switched on in every machine now (`Vm::tell_pending_exceptions_apart`), and the guest comes back with its exception still waiting.

**Segments that cannot be used.** A segment register loaded with the null selector is marked "not usable" by the CPU. Of such a register only the selector and the mark mean anything. The CPU's manual calls the rest undefined, and nothing a guest can execute reads it. KVM sets the "accessed" bit in the type of every segment it is handed, for the sake of old versions of QEMU (`__vmx_set_segment`). In a usable segment the bit is set anyway. In one that is not usable the CPU had left the type at 0, and after a restore it reads 1.

A Linux guest early in its boot has three such segments: `ds`, `es` and `gs`. The first restore under the Redis workload was red, in round 1, with the same exits and the same W both times through and one piece of the state hash different: the segment registers. A guest of 11 bytes that loads the null selector into three registers showed the same thing alone.

So the type of a segment that is not usable is read as 0, whatever it is (`KvmVcpu::defined_sregs`), in the state hash and in a saved state. **This narrows the state hash by one field,** and the reason is in the two paragraphs above: the field is undefined, the guest cannot read it, and the host does not keep it. Hashes of runs without a restore do not change, since the CPU itself leaves 0 there.

**What an exception leaves behind.** `KVM_GET_VCPU_EVENTS` reports the number and the error code of the exception KVM queued last, whether or not one is waiting or on its way now. With neither, the two fields are leftovers and nothing reads them. On the box that is easy to see: the `msr` guest's state still says `exception_nr: 13` many exits after it has taken its fault.

The leftovers follow the host as much as the guest. When a guest's own exception is cut short by an exit, for a page the host has not mapped yet, KVM queues that exception to hand it over again, and its number stays behind. A machine that was put back is mapped differently from one that ran straight to the same place. So in the test rig on the box's own CPU, where KVM runs inside a virtual machine and keeps track of written pages by taking the right to write away, the first restore of the Redis guest was red: the same exits both times through, and one piece of state different, `pending events`, in two fields, `exception number` and `exception error code`. On the box itself 22,706 restores never showed it.

What was seen is in the last two paragraphs. Why the leftovers differed there is read from the kernel's source and from where it happened, and was not traced to the exit that did it.

With no exception waiting and none on its way, the fields that describe one are read as zero (`KvmVcpu::defined_events`), in the state hash and in a saved state. **This is the second thing taken out of the state hash,** for the same reason as the first: it is no state of the guest's. Unlike the first it changes the hash of a run without a restore, wherever KVM had queued an exception before: one more reason every fingerprint is a new number.

**`SREGS`, not `SREGS2`.** The milestone names the newer call. What it adds are the four page-directory pointers of a 32-bit guest that uses PAE paging. None of the guests here is one: Linux is entered in 64-bit mode and the flat guests use no paging or 64-bit paging. With the older call the kernel reads those four values from the guest's memory again when the state is put back, which is the same unless the guest changed them in memory after loading them. A guest that does that needs the newer call (section 18).

## 4. W after a restore

W is the count of instructions the guest has finished, read from a hardware counter that runs in guest mode only (M4). A restore must set it back, and a counter of the host's cannot be set to a value. It can only be read.

So W is the counter and a correction. At a restore the monitor reads the counter and keeps the difference to the saved W: `correction = saved W - counter`. From then on `W = counter + correction`, in arithmetic that wraps, since the correction is negative after going back. Nothing else needs to know. The alarm that stops a guest a margin before a count (M5) is set from W each time, as a distance, and its state is cleared at a restore: whatever stop the machine was approaching belongs to the future that is being given up.

A branch starts with a counter at zero in a new thread, and the same line gives it the snapshot's W.

**Does the first stop after a restore land on its count?** M5 has eight guests whose registers are known for every W from their listing. A test puts each of them back to a snapshot and then stops it 1 instruction later, 100 later, a margin and 3 later, and 50,006 later, in the same machine and in a branch. Every stop is on its count and on the instruction the listing gives for it. Under Redis the same is seen from the other side: after a restore the guest is stopped where it was stopped the first time through, at the same W and the same instruction, and the command counts those (section 15, check 5).

## 5. The rest of the machine

**The board** is `PcBoard`: the two interrupt controllers, the timer chip, the serial port, the date clock, the DST port, the virtio devices, the switch between the network cards, and the queue of events. `PcBoard::save` gives all of it as one value, `BoardState`, and `PcBoard::restore` takes one. A branch builds a new board from a state over its own memory (`PcBoard::from_state`).

What that has to hold is what M6 found: each virtio device's registers and the positions in its queues, disk requests that are answered and not yet delivered, frames on their way through the switch with their bytes and their times, a half-written message to the monitor, the generators of the entropy device and of the devices' timing, and the queue with its three kinds of event. The state hash already had a piece for each, so the hash says what a snapshot must hold. Five tests put a board back with a disk request and a frame on their way, and compare every piece.

**A disk's content** is the image it started from and a map of the blocks written since (M6). The image is shared by every copy and never written. The map's blocks are shared too, and a block is copied when one of the copies writes to it. So a snapshot of a 64 MiB disk is a copy of a map.

**The journals.** The first timing of snapshots under Redis showed a cost that grew along the run: 0.3 ms at 200 ms of the guest's time, 0.55 ms after a second, for 300 to 400 pages each time. The board's state held two journals, every packet through the switch and every message from the guest, and a snapshot copied them line by line: 6,400 lines after one second. A journal is now a `Log` (`detvm-core`): its lines sit in pieces of 64, and a copy holds the same pieces. Only the last, unfinished piece is copied when one of the two goes on writing. With that a snapshot of the board takes 20 µs at any point of the run.

**The clock** is a small value and is copied.

**The recording.** A run is recorded as it goes: the trace of every exit, a state hash every hundred exits, the preemption points. A restore takes the recording back too, or the trace would hold the abandoned stretch. `Recorder::mark` notes where a recording stands, and `Recorder::rewind` goes back there. Going back to the snapshot that was taken last is cutting the end off. Going back to any other snapshot of a tree is not: what lay between was cut off long ago. So a recording knows which path through the tree it is on. A snapshot on that path is gone back to by cutting. Any other starts the recording afresh at the snapshot, as a branch does, and says so.

## 6. Which pages changed

Everything a snapshot does with memory is done by page, and only to the pages that changed. That needs a list of them, and M6 found that there are two.

- **KVM's.** Guest memory is registered with `KVM_MEM_LOG_DIRTY_PAGES`, and `KVM_GET_DIRTY_LOG` returns one bit per page: written by the guest since the last call.
- **The monitor's own.** A device that puts a disk's answer or a frame into the guest's memory writes from outside the guest, and KVM does not see it. `GuestRam` notes every page it is asked to write.

Since M7 both are kept in every machine, from the moment the VM is made, and no longer behind an option. `MemoryTracker` reads the two and feeds three users, each of which wants to know what changed since *it* last asked:

| User | Asks | Keeps the two lists apart |
|---|---|---|
| The hash of memory (section 7) | At every state hash | No |
| Snapshots (section 9) | When one is taken or put back | Yes, for one of the planted leaks |
| E5's count, `--dirty-every-ms` | Every so many ms of the guest's time | Yes: the report says who wrote |

The first snapshot of a machine needs no special case. A new VM's memory is zeroes, the kernel and the first file system are written by the monitor, and those pages are on the monitor's list. So the first snapshot copies them like any others: 3,561 pages for this guest.

## 7. The hash of memory, page by page

Until M6 a state hash covered the CPU, the clock and the devices, and memory was compared once, when a run had ended. Two runs that differed in one byte of memory and nowhere else were found out at the end, or when the byte reached a register.

A hash over all the bytes in order cannot be kept up to date: change one byte and everything after it has to be hashed again. So the hash of memory is a **sum** (`MemoryHash`, in `detvm-core`). Every page gives one number of 256 bits, the BLAKE3 hash of its content keyed with its position. The hash of memory is the sum of all of them, in arithmetic that wraps at 2^256. When a page changes, its old number is taken out and its new one is added.

- **A page of zeroes gives zero.** Memory that was never touched and memory that was written and then cleared are the same memory and have the same hash. The value follows the content alone, never the order or the number of writes.
- **It is in every state hash,** as one more piece, called "memory". A twin check now names the burst in which two memories went apart.
- **It is checked.** At the end of every recorded run the whole memory is read once and hashed from nothing, and the result must be the sum that was kept. A page that changed without getting on either list would show here, in every twin run of every milestone since.

A sum of hashes is weaker than a hash against somebody who picks pages to make two memories collide. Nobody does that here: the hash is compared between runs of the same guest, to notice that they went apart.

**A page is four blocks.** BLAKE3 works on blocks of a kilobyte and does several side by side. With the page's position written in front of its content the blocks did not line up, and a recorded run of the Redis workload took 1.5 s longer than M6's. With the position as the hash's key and the content as its whole input it takes 0.9 s longer (section 14).

A copy of a page in a snapshot keeps the page's number beside the bytes. A restore puts the page back and corrects the sum without hashing anything.

**The numbers are shared too.** To take a page's old number out of the sum, the hash keeps every page's number: 32 bytes a page, 24 MiB for 3 GiB of memory. A branch starts with a copy of its snapshot's hash, and copying those numbers made a branch of a 3 GiB guest take 11 to 13 ms to start, where the rest of the start takes 2. The numbers now sit in pieces of 512 pages, a copy of the hash holds the same pieces, and a piece is copied when a page in it changes. A memory of zeroes is one piece, held as often as it takes.

## 8. The memory of a snapshot

A snapshot must hold all of a guest's memory and may only cost what changed. So its memory is not an array of bytes. `MemoryImage` (`detvm-snap`) is a small tree: nodes of 64 entries, a few levels deep, and at the bottom one copy for each page that is not zeroes.

Two snapshots of one run share everything they have in common. The second is made from the first by replacing the pages that changed in between, and only the nodes on the way down to those pages are made anew. That gives three operations, none of which grows with the size of memory:

- **A copy** of an image is one pointer.
- **Replacing a page** makes at most one new node per level.
- **Comparing two images** walks only where they differ. Two nodes that are the same piece of memory hold the same pages and are skipped whole.

The third is what lets a machine go back to *any* snapshot and not only the last one. The pages to write are those that changed since the machine last stood at a snapshot, and those in which that snapshot differs from the one it is going to. The comparison finds the second set whatever path lies between the two.

128 MiB of guest memory are 32,768 pages and three levels. A page of zeroes is not stored, so an image with nothing in it is the memory of a new VM.

## 9. Taken, and put back in place

`Snapshots` (`detvm-snap`) knows what the machine's memory held at the last snapshot it took or put back, as an image called the head.

**Taking one,** between two bursts:

1. The clean point. Finishing the guest's last instruction can write to its memory, so the pages are asked for after it.
2. The CPU's state.
3. The pages that changed since the head, copied into a new image that shares the rest with the head. The new image is the head from now on.
4. The board's state, the clock, and where the recording stands.

The machine goes on as if nothing had been.

**Putting one back:**

1. The CPU, first. It gives up what it was in the middle of (section 2), and that can write to memory one last time.
2. The pages that changed since the head, each from the snapshot's image, or zeroes where the image has none.
3. The pages in which the head differs from the snapshot. For the snapshot taken last there are none.
4. The board, the clock, the recording.

Only step 3 of taking and steps 2 and 3 of putting back touch memory, and they touch the pages that differ.

## 10. Branches

**The sealed file.** `Snapshot::seal` writes the snapshot's pages into a file that lives in memory (`memfd_create`) and seals it against writing, growing and shrinking, and against the seals being taken off again. This is the one step of a snapshot's life that costs what the snapshot holds: every page that is not zeroes is written once, 6,467 pages in 8 ms for a snapshot of the Redis guest after its set-up.

**A branch** is a new VM whose memory is a private mapping of that file (`Vm::branch`). The kernel gives every branch the file's pages to read, and copies a page for a branch at that branch's first write to it. Nothing is copied to start one. The CPU's state is written into a new virtual CPU, the board is built from the saved state over the new memory, and W goes on from the snapshot's count. Starting a branch of the Redis guest takes 1 to 2 ms, with 128 MiB of memory or with 3 GiB.

**Its own seeds.** A branch without seeds of its own is the first machine again: it does what that one did from the snapshot on, hash for hash, and a check uses exactly that. With seeds, every generator starts the row of its new seed: the entropy device's bytes, the numbers the guest's programs ask the monitor for, how long disk requests and frames take, and the preemption points. What was already drawn stays. An answer that is on its way arrives when it was going to.

**One thread each.** The counter of a guest's work belongs to the thread that opened it, so a machine is made and run on one thread. `Sealed` can be read by all of them, and each branch is made on the thread that runs it, pinned to its core.

**A branch can branch.** It has a `Snapshots` of its own that starts from the sealed image, so it takes snapshots and goes back to them, or to any snapshot of the machine it came from.

## 11. Where the code is

| Crate | What M7 put there |
|---|---|
| `detvm-core` | `pages.rs`: sets of pages and the hash of memory. `log.rs`: the list whose copies share their lines. The recording as a value that can be marked and taken back (`Recorder`), which `record` is now built on |
| `detvm-devices`, `detvm-net` | The board's state out and in. Disks and journals whose copies share what they hold. New seeds for a state |
| `detvm-kvm` | The clean point, the CPU's state out and in, W's correction. `ram.rs`: guest memory with its own list of writes, the tracker, the sealed file. Dirty logging on in every VM, the capability for waiting exceptions, the memory piece of the state hash and its check at the end of a run |
| `detvm-snap` (new) | `image.rs`: the memory of a snapshot. `machine.rs`: snapshots taken, put back, sealed and branched, and the three planted leaks |
| `bins/detvm` | `rewind`, `branch`, their options and leaks |

`detvm-snap` has no unsafe code and makes no system call of its own: it reaches KVM through `detvm-kvm`. It is on the list of crates that may not read the host's clock (`crates/detvm-core/tests/no_host_time.rs`). A snapshot that held a host time would put the host into the guest by another door. The times in this document are taken by the command, around the calls.

## 12. The two commands

**`detvm rewind`** is checks 1, 2, 5 and 6. It runs the guest once, untouched. Then it runs it again on another core, and every `--every-ms` of the guest's time, between two bursts:

1. takes a snapshot,
2. lets the guest run ahead, by `--ahead-ms`,
3. puts the snapshot back,
4. lets the guest run the same number of bursts again.

The two times through the stretch must be the same: every exit, the W and the instruction pointer of each, every state hash on the way, and the whole state at the end, piece by piece. When they are not, the command says in which round, and which pieces of state differ, down to the field. At the end the whole second run, with all its snapshots and restores, must be the first one: the same trace, the same state hashes, the same console and journals, the same memory byte for byte, the same disk.

It prints for every round how many pages the snapshot copied and the restore wrote, and how long each took.

**`detvm branch`** is check 4. It runs the guest to a point, by default the moment the guest tells the monitor that its set-up is complete, takes a snapshot there and seals it. The first machine runs on to its end. Then:

- one branch with the first machine's seeds must be the first machine from the snapshot on,
- `--branches` branches, each with seeds of its own, run at once, each on a core of its own,
- each of them is run again, alone, on another core, and must be the branch it was among the others.

Both give a flat guest the devices of a PC, so that the small guests of M0 to M5 can be snapshotted at every one of their bursts.

## 13. The planted leaks

Three ways to put a snapshot back with something missing. Each is an option of `rewind`, each must turn it red, and each is refused by every other command.

| Leak | What is left out | What the check says under Redis |
|---|---|---|
| `--leak snapshot-timer` | The timer chip. It keeps the count it has got to. The milestone's own example | Round 1: `the pieces that differ are timer chip`, at the first state hash after the restore |
| `--leak snapshot-registers` | The CPU's general registers. The guest goes on from where it stands, in a machine that is otherwise the snapshot's | Round 1: nine pieces differ, the general registers first |
| `--leak snapshot-device-pages` | The pages only a device wrote. The restore goes by KVM's list alone, which is what M6 warned of | Round 3, at 20.8 ms: `the pieces that differ are memory`, at the state hash after 18,200 exits |

The third is the one that could not have been named before this milestone. The pages a device wrote in the stretch ahead stay as they are when the snapshot is put back: an answer is in memory before the guest has asked for it. The two times through first differ in memory alone, with every register and every device the same, and the hash of memory at every burst names that burst. Without it the difference would show when the guest acts on what it finds there, or not at all.

The milestone asks for a build option. These are options of the command, like every planted leak since M0.

## 14. What it costs

On the reference box, quiet. Times are taken on the host's clock by the command, around the calls.

**Snapshot and restore against the size of memory.** The Redis workload with a snapshot every 100 ms of the guest's time, which is E5's stretch, with 128 MiB, 1 GiB and 3 GiB of guest memory. "The first" is the snapshot at the first burst boundary: what the monitor loaded. "The boot" is the next one, 100 ms later. "Under the workload" is the middle one of the other ten.

| Guest memory | The first: pages, time | The boot: pages, time | Snapshot under the workload | Restore under the workload |
|---|---|---|---|---|
| 128 MiB | 3,561, 4.4 ms | 5,599, 7.5 ms | 660 pages, **0.52 ms** | 647 pages, **0.44 ms** |
| 1 GiB | 3,561, 4.5 ms | 9,616, 13.5 ms | 658 pages, 0.52 ms | 647 pages, 0.45 ms |
| 3 GiB | 3,561, 4.6 ms | 19,273, 27.8 ms | 650 pages, 0.57 ms | 643 pages, 0.48 ms |

Memory is 24 times as large in the last row as in the first. A snapshot and a restore each take 9% longer. The pages are the same in every run of this table. The times are not: over ten runs the 128 MiB row read 0.42 to 0.54 ms for a snapshot and 0.38 to 0.46 ms for a restore. The table is the milestone's run.

The boot's snapshot does grow, and for a reason inside the guest: a kernel that is given more memory writes more of it while it starts, mostly the table in which it keeps a record for every page it has. Those are pages the guest wrote, and they cost what pages cost.

**Against E5.** M6 measured 650 pages written in 100 ms under the workload, and 6,400 in the first 100 ms of a run. A snapshot every 100 ms copies 660 pages in 0.52 ms and a restore writes 647 in 0.44 ms: **0.78 µs and 0.68 µs a page.** The boot's 100 ms cost 7.5 ms to save, 1.3 µs a page. The likely reason, not measured: the copies of those pages are the first of their size the monitor asks its own memory for, and later snapshots take the place of copies that were let go. E5 counted 6,400 for that stretch because it counted from the first instant, with the pages the monitor loaded.

**What a snapshot's time is made of,** for 650 pages in a guest of 128 MiB (taken apart once, with timers in the code that are not kept):

| Part | Snapshot | Restore, 100 ms after it | Restore, 5 ms after it (300 pages) |
|---|---|---|---|
| The CPU's state | 6 µs | 17 to 21 µs | 10 to 16 µs |
| The list of pages from KVM | in the next line | 2 µs | 1 µs |
| The pages | 390 to 415 µs | 204 to 227 µs | 58 to 64 µs |
| The board | 18 to 21 µs | 73 to 94 µs | 16 to 19 µs |
| The recording | none | 138 to 151 µs | 7 to 8 µs |

Two things in it were not expected.

*A restore pays for the stretch it throws away.* After 100 ms of the guest's time the recording holds 10,800 more exits and the board has noted some hundreds of packets. Letting go of them is half of the restore's time. After 5 ms it is nothing. A restore is as cheap as the stretch behind it is short.

*The size of memory is in one line.* With 3 GiB the list of pages takes 36 µs where it took 2 µs: KVM hands over one bit for every page of the guest, written or not, 96 KiB for 3 GiB. That is **12 µs per GiB,** each time the list is read, and it is read at every state hash too. For the guests of this project it is small. For a guest of 64 GiB it would be 0.8 ms and the largest part of a snapshot. KVM's other interface, the dirty ring, hands over the written pages alone. The milestone said to start with the log and measure before changing: this is the measurement, and the log stays for now.

**Branches.** For the Redis guest at the end of its set-up, 42 ms into the run:

| Step | 128 MiB of guest memory | 3 GiB |
|---|---|---|
| Taking the snapshot: every page since the machine was made | 7,117 pages, 10.7 ms | 20,799 pages, 32.8 ms |
| Sealing it into the file | 6,467 pages (25 MiB), 8.3 ms | 18,671 pages (72 MiB), 30.8 ms |
| Making one branch's machine | 1.0 to 1.6 ms | 1.2 to 1.9 ms |
| Eight branches at once, each to the end of the workload | 2.0 s for all eight | 2.7 s |

Twice, with 128 MiB, two of the eight that start in the same instant took 6 to 7 ms to be made, and with every CPU busy three of them took 6 to 13 ms. That was not looked into.

One recorded run of the workload takes 2.4 s alone, from the boot. Eight branches at once, each from the snapshot to the end, take 2.0 s together.

Two numbers in this table were worse when they were first measured, and both for the same reason: something as large as memory was copied. A branch's machine took 11 to 13 ms to make with 3 GiB, for the copy of the hash's numbers (section 7). And eight branches at once took 5 to 7 s with 3 GiB, because each read all of its memory into a second memory at its end, to check the hash against it. A run whose record does not keep its memory now hashes it where it lies. With 3 GiB the eight still take 0.7 s longer than with 128 MiB. That check is the likely reason, since every page is read once at the end of a run, as it has been since M2. It was not measured apart.

**What the hash of memory costs a run.** This is the price of the milestone's last scope line, and it is not small.

| The Redis workload, seed 0 | M6's build | M7's build |
|---|---|---|
| `detvm boot`: one run, nothing recorded | 1.15 s | 1.18 s |
| `detvm twin`: two runs, recorded, a state hash every 100 exits | 3.02 s | 4.74 s |
| `detvm twin`, a state hash every 1,000 exits | 2.87 s | 3.20 s |
| `detvm twin`, a state hash every 10,000 exits | not measured | 2.96 s |

A boot records nothing and hashes nothing, so its 3% is what keeping the two lists costs. A recorded run takes 0.86 s more than it did, 2.37 s where it took 1.51 s. It takes 1,300 state hashes, one every 100 exits, which is 0.8 ms of the guest's time apart, and they read 233,486 pages between them: **180 pages for each state hash.**

The guest writes 650 different pages in 100 ms. It also writes 180 different pages in under a millisecond: its stacks, the kernel's per-CPU data, the socket buffers, the same ones again and again. So the pages a hash has to read do not shrink with the distance between two hashes the way the distance does. At ten times the distance, a state hash every 1,000 exits, the price of the hash falls to a fifth, 0.17 s a run.

A page costs under 3 µs to hash, at 1.5 GB a second, and 3.7 µs with reading the list and the page. BLAKE3 is built here from its Rust sources alone, and four blocks side by side is what it does with one page. Two pages hashed together would be eight blocks side by side, which this CPU has the instructions for. That should be near twice as fast. It was not tried, and is left for when the hash is in the way (section 19).

## 15. What running it showed

On the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-44 with both parts of the detvm patch in its KVM modules, guest kernel 6.18.66. `scripts/test-kvm.sh` passes on the final code: 437 tests, 73 of them under KVM, 274 checks of the command, the same 274 again on other cores with every CPU busy, twenty seeds of preemption, ten seeds of the Redis workload under load, and the snapshot script with three seeds. The lint is clean for four targets, and `cargo doc` builds without a warning.

The milestone's run is `SEEDS=20 scripts/snapshots.sh target/release/detvm guest/out`, made on 2026-12-03 with the final code. Its first two parts run on the quiet box. For the other two every CPU has a busy loop and two more loops copy memory.

| Check | Result |
|---|---|
| 1. Snapshot at T, run to T+Δ, record the hash. Restore, run to T+Δ again: the same hash. 100 times, under the Redis workload of M6 | **Yes, 10,920 times.** Twenty seeds, each run once as it is and once preempted by its seed, with a snapshot every 5 ms of the guest's time: 40 runs, 168 rounds in a plain one and 378 in a preempted one on average. In every round the two times through the stretch gave the same exits with the same W and instruction pointer, the same state hashes on the way, and the same state at the end, piece by piece |
| 2. A run with a snapshot and restore in the middle equals a run without, hash for hash | **Yes, 40 of 40,** and not at the first attempt. Each run with its snapshots and restores in it is the run without: trace, state hashes, console, journals, every byte of memory, the disk. With the script's three default seeds, before, the sixth run was red: one line of the trace had another instruction pointer (section 2). It was fixed, that run is a check of the command now, and the twenty seeds were run after. They were run once more after the last change to what a saved state holds (section 3): the same 40 of 40 |
| 3. The cost of snapshot and restore follows the number of dirty pages, not the size of memory. Both are measured against E5's numbers, in milliseconds | Yes. Against E5's 650 pages in 100 ms under the workload: a snapshot copies 660 pages in **0.52 ms**, a restore writes 647 in **0.44 ms**. Against the boot's first 100 ms: 5,599 pages that the guest wrote in 7.5 ms, after 3,561 that the monitor loaded in 4.4 ms. E5's 6,400 for that stretch is the two together. With 3 GiB of guest memory in place of 128 MiB the same snapshot takes 0.57 ms and the same restore 0.48 ms (section 14) |
| 4. Eight branches from one snapshot run at once on eight fast cores, each with its own seed. Each replays identically on its own later | Yes. The snapshot is taken when the guest says its set-up is complete, 42 ms in. Eight branches with seeds 1 to 8 run at once on CPUs 0, 2, 4, 6, 8, 10, 12 and 14: eight different runs, each to the end of the workload with exit code 0. Each one again, alone, on another core, is the run it was among the others. A ninth branch with the first machine's seeds is the first machine from the snapshot on, 1,079 state hashes. Quiet, the eight take 2.0 s together. With every CPU busy, 5.1 to 5.8 s in three runs |
| 5. W continues correctly across a restore: the first precise stop after a restore lands on its target | Yes. Where a listing gives the answer: each of M5's eight loops, put back and then stopped 1, 100, 515 and 50,006 instructions later, in the same machine and in a branch, stands on its count with the registers the listing gives. Under Redis: after 9,867 of the 10,920 restores the guest was stopped at an exact count before the stretch was over, each time at the W and the instruction of the first time through. The nearest such stop came 54 instructions after the snapshot |
| 6. Planted leak: a build option that skips one piece of state. The check in 1 turns red | Yes, three: the timer chip (round 1, `timer chip`), the general registers (round 1, nine pieces), the pages only a device wrote (round 3, `memory`). Options of the command, not of the build (section 13) |

**Also run, beyond the six checks:**

- **Other distances.** Five more seeds with a snapshot every 1 ms: 10 of 10 runs, 4,940 restores. Five more with a snapshot at every other burst boundary, which is as close as the command takes them: 10 of 10 runs, 6,846 restores. With the twenty seeds that is 60 runs and 22,706 snapshots put back, all under load. No burst boundary among them was unclean. The nearest stop after a restore came 18 instructions after its snapshot. All three passes were made twice, before and after the last change of section 3, with the same counts both times.
- **The small guests at every burst boundary,** as checks of the command and as tests: `hello`, `hello64`, the guest with a waiting exception, the one a timer interrupts, the ones that read the counter and their CPUID. In the tests a CPU is saved at every single exit of five guests and put back at each, backwards and then forwards: 2,497 points for the longest.
- **Any snapshot, in any order.** A test takes a row of snapshots of one machine and goes to them in an order that is not theirs, and the machine is each time the machine of that snapshot.
- **On M3's clock and with events at exits,** as on a host that cannot count or stop: the Redis workload with a snapshot every 20 ms is the plain run there too.
- **Sizes of memory:** 128 MiB, 1 GiB and 3 GiB, for rewind and for branches.
- **M6's checks on M7's build.** Twin runs on other cores under load, twenty seeds of preemption and ten seeds of the Redis workload are part of `scripts/test-kvm.sh`, and pass.
- **E1 and E2 again,** because every machine now has dirty logging on its memory and one more capability switched on. `scripts/e1.sh` at its default size, 2,000 rounds on each fast core, quiet, disturbed and loaded: exact in every step, and its planted leak is seen. `scripts/e2.sh` at its default size, 2,000 stops for each loop on each fast core and four boots of Linux: every stop landed on its count, the counter's interrupt came at most 210 instructions late against the 512 allowed for, and its planted leak and the missing margin are seen. The full sizes, 50,000 rounds and 100,000 stops, were run after the reboot of the same afternoon on M6's build, and are due again after the next reboot.

## 16. Other hosts

A snapshot needs nothing that only the box has. Saving a CPU, tracking written pages and mapping a sealed file are plain KVM and plain Linux, on AMD's side of KVM as on Intel's. What differs on other hosts is what differed in M5 and M6: where a host cannot stop a guest at a count, an event reaches the guest at its next exit, and so the fifth check, the first stop after a restore, can be made on the box only. The three runs of the test rig below were made on 2026-12-03 with the final code. In the rig the workload is 160 commands (`REDIS_OPS=40`), and each test machine has one CPU, so branches "at once" share it.

| Host | What ran |
|---|---|
| The rig, emulated: an AMD CPU in QEMU, Linux 6.18 with both parts of the patch. `step: no`, `work: none`, `stops: exits` | 73 tests under KVM and 192 checks of the command pass. Of M7's: `hello`, `hello64` and the guest with an exception on its way, with a snapshot put back at every third or seventh exit, are their plain runs. Redis with a snapshot every 20 ms is the plain run: 9 snapshots, 9 restores, 370 state hashes. The three planted leaks are seen, each in its piece. Two branches of `hello` and three of Redis differ from each other and are themselves again alone. A restore of 390 pages takes 1.6 ms there, and the three branches 21.6 s. Left out: the guests a timer interrupts and the first stop after a restore, which need an exact stop, and the guest that asks for hardware random numbers (below) |
| The rig with stock KVM (`RIG_KERNEL=stock`). `counter: host` | 73 tests and 139 checks pass. Of M7's: the small guests with snapshots put back, the registers' planted leak, two branches of `hello`, and the refusals. The command refuses a snapshot where the host moves the guest's clock, so nothing of Redis is rewound there: on the host's counter two runs of it differ before any snapshot is taken. Three runs needed second tries (M6's finding), 24 in all |
| The rig on the box's own CPU (`RIG_KERNEL=host RIG_ACCEL=kvm`): Ubuntu's 7.0.0-44 kernel in a virtual machine, with the patched modules. `step: yes`, `work: none`, `stops: exits` | 73 tests and 195 checks pass, on Intel's side of KVM, with events at exits. Redis with a snapshot every 20 ms is the plain run, 371 state hashes, after the repair below. A restore of 390 pages takes 0.21 ms and three branches 1.5 s |
| A Mac | Not tried. The lint passes for its target, and the tests against the scripted CPU, of the memory's hash and of the image of pages need no KVM |

The three runs take 24 minutes, 6 minutes and 2 minutes of their test machines' time.

**Getting the rig to pass took five repairs. One was in the monitor, three in the tests, and one in the rig.**

*In the monitor: what an exception leaves behind.* The rig on the box's own CPU was red at the first restore of the Redis guest, in two fields of one piece of state. That is section 3's last finding, and the one of the five that changed what a snapshot holds. The box had not shown it in 22,706 restores.

*In a test: 2.5 GB of saved memories.* The test that saves a CPU at every exit kept every byte of the guest's memory at every point: a megabyte, 2,497 times. The rig's machine has 2 GiB, and its kernel killed the test. The test keeps the pages that are not zeroes now, a few for each point.

*In a test: a guest that no AMD host runs the same way twice.* The same test ran the guest that asks for hardware random numbers. On an Intel host the two instructions fault, and that is what the test wanted. AMD's virtualization cannot take them away (M2), the guest got its numbers, and two runs of it printed different ones. The test asks the host now and leaves that guest out where it gets numbers.

*In a test: the square of a guest's exits.* That test goes back to every point and runs to the end from each. In a virtual machine on the box it took 174 s, most of it for one guest. Where the rig says so (`DETVM_SLOW_HOST`), it goes back to every thirteenth point and to the last. On the box it goes back to every one, in 24 s. So it does in CI's job under KVM, whose machine is a virtual one too: how long it takes there is not known yet.

*In the rig: one core for the test machine.* A run of the tests alone on the box's own CPU, made while every CPU of the box was busy with other runs, was red in one test: a branch and the first machine differed in one piece, `floating-point and vector registers`. The same test had passed in the three runs before it. The rig did not keep its test machine on any core then, and M2 had found that the two kinds of core of this CPU keep that piece differently.

That was then tried on purpose. With the test machine moved between a fast core and a small one fifty times a second, eleven tests fail, each in that one piece, and M0's twin run of `hello` is among them, which has no snapshot in it. Moved the same way between two fast cores, all 73 pass. So in this mode the rig keeps its test machine on one fast core, as every guest of detvm's is kept on the box. Whether the one red run was such a move was not seen: nothing recorded where the test machine ran.

## 17. Decisions made while building

- **The hash of memory is in every state hash, not only where snapshots are used.** It makes every twin check since M2 stronger, and it has one meaning everywhere. The price is in section 14.
- **The two lists of pages are always kept.** A machine that might be snapshotted has to keep them from its first write, and every machine might be. `--dirty-every-ms` still counts, on the same lists.
- **A sum of keyed hashes, not a tree of hashes.** A tree would also allow one page to be corrected, and would stand against an adversary. It needs a second structure as large as memory's page count and a walk per page. Nobody here chooses pages to collide.
- **A snapshot's memory is a tree of shared copies, not a list of changes on top of an earlier snapshot.** A chain of changes makes the hundredth snapshot depend on ninety-nine others, and a restore to an old one walk all of them. With shared nodes every snapshot is whole by itself, and one that is dropped takes with it only what nobody else holds.
- **Snapshots are taken between bursts.** The run loop is at rest there and a state hash was just taken, so the pages are already read. A snapshot at an exact W is a stop (M5) and then a snapshot, and nothing in M7 needed one.
- **A restore takes the recording back.** The other way, a recording that keeps the abandoned stretches, describes something that is not a run and that no replay could give back.
- **Two things were taken out of the state hash, and each is no state:** the type of a segment that cannot be used, and the number and error code of an exception that is neither waiting nor on its way. The capability for exceptions was switched on instead of taking out a third. Where KVM can be asked to keep a thing, it is asked.
- **The leaks are options of the command,** as before.
- **`detvm-snap` holds no KVM calls.** What needs a system call is in `detvm-kvm`: the clean point, the state calls, the list of pages, the sealed file and its mapping. The new crate is the part that decides, and half of it, the image, is tested on any machine.

## 18. What M7 does not do

- **It does not choose where to branch.** `branch` takes one snapshot at one point. Which states are worth going back to is M8's.
- **A snapshot does not outlive the process.** It is values in memory and one sealed file with no name. Nothing is written to a disk, and nothing would be right after a reboot of the host or on another host. Not planned.
- **A guest with 32-bit PAE paging** would need `KVM_GET_SREGS2` (section 3). No guest here is one.
- **Sealing is not incremental.** Every snapshot that is sealed writes all its pages to a file of its own, 8 ms for 25 MiB. A tree with many branch points pays that at each.
- **The dirty ring** is not used (section 14).
- **M6's kept records no longer replay.** A record's fingerprint covers its state hashes, and those now have a piece for memory. The hundred runs in `.cache/m6-records` were replayed after a reboot before M7 began, which was what they were kept for.

## 19. Things to try

- **Longer bursts, or a hash that is taken less often than the trace is cut.** At a state hash every 1,000 exits the hash costs a fifth of what it costs at every 100. M8 decides how often it needs one.
- **Two pages per call of the hash,** for eight blocks side by side: about half the hash's time.
- **Sealing by sharing.** A second sealed file that takes the pages it has in common with the first from the first, so that a branch point costs its changed pages.
- **The dirty ring,** when a guest gets large.
- **A snapshot at an exact W,** for the orchestrator: stop there, then take it.
