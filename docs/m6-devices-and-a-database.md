# M6: devices and a database

Written 2026-12-03. What milestone M6 built, how it works, and what running it showed. **Closed 2026-12-03** on the Intel reference box. The last step, the recorded runs replayed after a reboot of the box, was made the same afternoon (section 17, check 3). Section 17 goes through the milestone's seven checks one by one.

## 1. What M6 is

A real database runs inside `detvm`. The guest is one Linux kernel that plays two machines: on one, a Redis server with a disk of its own, and on the other, a client that writes to it, reads back and checks every reply. They talk over a network that exists only inside the monitor. The run ends when the client is done, with the client's exit code. **Two runs with the same seed are the same run:** every exit, every packet with its time, every byte of the disk at the end.

Until M5 a guest had a serial port, an interrupt controller, a timer and a date. Six things were built to get from there to a database:

- **virtio devices** (sections 2 to 5): a disk, network cards, and a source of random bytes, each behind one page of registers. A request travels in the guest's own memory, and the monitor answers it at a time the seed draws.
- **A switch inside the monitor** (section 5). Every card is plugged into it. It decides where a frame goes and when it arrives, and writes both down.
- **The DST port** (section 7): the guest's channel to the monitor, for "set-up is complete", for assertions, and for the exit code. A small kernel module offers it to programs as `/dev/dst`.
- **The agent** (section 8): the guest's first program. It makes one set of namespaces per node, gives each node a card and a disk, starts the programs, and reports.
- **The workload** (section 10): Redis 7.2, built as one static file, and a seeded client with a model of what the database must hold.
- **A wider twin check** (section 11). It now also compares what the guest told the monitor, the list of every packet through the switch, and the content of every disk.

None of this needed a change to the run loop. M5 left a loop that takes the board's next deadline, turns it into a count of the guest's work and stops the guest there. A disk's answer and a frame's arrival are two more kinds of event in the board's queue, and they reach the guest at the same instruction in every run for the same reason a timer tick does.

What running it showed that nobody had planned for:

- **Half of a database's exits are reads of the clock.** Under the workload the guest reads the time-stamp counter 53,000 times in a second of its own time, half of all its exits. They cost about an eighth of the run's real time, so they stay where they are (section 14).
- **The stops cost more than the clock reads.** The guest is stopped 237 times in a second of its time, mostly for a packet that arrives while it computes, and those stops are 45% of the run's real time. The same workload with events handed over at the guest's next exit runs at twice the speed (section 14).
- **KVM's list of written pages is not the whole list.** The monitor's devices write into guest memory too, 164 pages in every 100 ms, and KVM cannot see that. A snapshot built on KVM's list alone would miss pages (section 14).
- **A disk that serves one request at a time reorders nothing. The kernel does.** It merges what it can: eight reads handed over at once through `io_uring` reached the disk as one request. And on another clock its threads answer the same eight requests in another order, the same other order on three hosts (section 15).
- **The clock at the end says almost nothing about a run.** With another seed for the devices' timing every packet moves, the guest makes 1,143 exits fewer, and the run ends 19 µs from where it ended before. The last things a run does are waits that a timer tick ends, and ticks are on a grid (section 13).
- **The guest's busybox cannot make a file system.** The disk a node starts with is made once, outside, with its identity, its hash seed and its times written down, and comes out the same bytes on every build (section 9).
- **An emulated AMD CPU and KVM disagree about one field of an exit's report,** and the first guest with device registers in memory pays for it: in the rig with stock KVM, KVM refused a plain write to a device and the guest was gone. The monitor now enters the guest a second time, once, and says so (section 18).
- **M5's guest is still M5's run, with a new fingerprint.** Under M6's command it makes the same 27,040 events with the same work, clock and console, and every piece of its state hashes as before. The fingerprint is another number because it covers more (section 11).

## 2. virtio over memory-mapped registers

virtio is the standard way for a guest to talk to a device that exists only in software. A device has two parts.

**A page of registers** at a fixed address. Through them the guest finds out what the device is, agrees on features, says where its queues are, and tells the device to look at a queue. A read or a write of a register is an exit to the monitor. detvm implements version 2 of the "virtio over MMIO" transport (`crates/detvm-devices/src/virtio/mod.rs`), and a driver that does not accept `VERSION_1` gets nowhere.

**Queues in the guest's own memory** (`virtio/queue.rs`). A queue is three tables that the guest's driver sets up:

| Table | Written by | What it holds |
|---|---|---|
| Descriptor table | The driver | One buffer per entry: address, length, whether the device may write to it, and the next entry. Entries linked this way are one chain, which is one request |
| Available ring | The driver | The chains it offers, and a count of how many it has offered |
| Used ring | The device | The chains it is done with, each with how many bytes it wrote, and a count |

Each side reads the other's count to see what is new. The driver tells the device to look with a write to a register. The device tells the driver to look with an interrupt.

This is the "split" queue, and nothing beyond it is offered: no indirect descriptors, no event indexes, a queue of at most 256 entries. A guest can hand the monitor tables that make no sense: a chain that links back to itself, a buffer outside memory, more chains offered than the queue has entries. Each is found and named, the device stops and says so in its status register, and the run's report counts it. No run of the milestone had one.

**No bus.** A PC finds its devices by asking a bus. This board has none, so the monitor names each device on the kernel's command line, as Firecracker does:

```
virtio_mmio.device=4K@0xd0000000:5 virtio_mmio.device=4K@0xd0001000:10 ...
```

The devices come in a fixed order: the disks, then the cards, then the entropy device. The k-th device has its page at `0xD000_0000 + k × 4 KiB` and the k-th interrupt line of `5, 10, 11, 9, 3, 6, 12, 14`. That is eight lines the board had free, three on the first interrupt controller and five on the second, so a machine holds eight devices at most and `detvm` refuses a ninth. The guest of the Redis test has four: `/dev/vda` on line 5, `eth0` on 10, `eth1` on 11 and the entropy device on 9. Linux brought all of them up on the first attempt, with interrupts through the two 8259 controllers of M1.

**How a device reaches memory.** `detvm-devices` makes no system calls and cannot hold KVM's memory. `detvm-core` got a small trait, `Memory` (read and write at a guest address), which the guest's memory in `detvm-kvm` implements and a vector implements for tests. A device is handed that, and nothing else of the host.

## 3. The entropy device

The smallest virtio device: one queue, and a request is a buffer to fill (`virtio/entropy.rs`). A kernel stirs what it gets into its own random numbers.

The bytes come from the run's seed and nothing else. A request is answered at once, during the exit that announced it, because nothing in it takes time. The row of bytes does not depend on how the guest cuts its requests into buffers, and a reset of the device does not start it over, so the guest is never handed the same "random" bytes twice.

The guest of M1 already got a seed for its random numbers in the boot parameters. With `--entropy` the kernel also asks this device, for 192 to 256 bytes in a run of the test.

## 4. The disk

**The content** (`disk.rs`). A run must not change the file it started from, or the next run would start from another disk. The image file is read once, before the run. What the guest writes goes to blocks of 4 KiB kept in memory, copied from the image the first time one is written. At the end the content can be hashed, or written out as a new image with `--disk-out`. `--disk blank:N` is a disk of N MiB of zeroes with no file behind it.

**The device** (`virtio/block.rs`). A request is one chain: a header that says what to do and at which sector, the data, and one byte for the verdict. It reads, writes, flushes and names itself. It refuses what it cannot serve (a read past the end, a request it does not know) with a verdict, and the guest carries on.

**What happens when.** This is the part that makes the disk repeatable:

1. The work on the content is done the moment the guest announces the request, in the order the requests arrive. A write is on the disk then. A read gets what the disk holds then.
2. The *answer* reaches the guest later, as an event of the board. Its time is when the disk is free, plus how long this request takes.
3. How long is drawn from the seed: 20 to 100 µs for a read or a write, 100 µs to 1 ms for a flush.
4. The disk serves one request at a time, in order, like a queue at a counter.

So nothing waits for anything real. An ordinary monitor hands the request to a thread or to the host's kernel, and the answer comes back when the host's disk and scheduler are done with it. Here the "disk" is memory, and the time it takes is a number.

A flush is slow on purpose. Redis is run with `appendfsync always`: it answers a client only once the kernel says the write is on the disk. Each such answer waits for a flush, and that wait is most of what the guest does: of a second of the guest's time under the workload, about 15% is work and exits (0.04 s of instructions and 0.13 s for 130,000 exits in the run of section 17), and the rest is the guest asleep until a disk or a frame answers.

## 5. The network card and the switch

**The card** (`virtio/net.rs`) has two queues. On one, a chain is a frame the guest sends. On the other the guest keeps empty buffers, and the card fills one for each frame that arrives. When the guest has no buffer ready the card holds up to 256 frames, and counts what it has to drop beyond that. No run dropped one.

The card offers no feature that saves work: no checksums left to the device, no frames larger than a wire carries. The guest's kernel computes every checksum and cuts its data into frames of at most 1,518 bytes, as for a real wire. A switch that will later drop, delay and reorder frames (M9) needs frames that are what they would be on a wire.

**The switch** (`crates/detvm-net`) is a new crate with no system call in it. Every card is plugged into one port. It does what a small Ethernet switch does: it learns which port each address sends from, sends a frame for a known address to that port, and a frame for everyone or for an unknown address to every other port. And it decides **when** each frame arrives: 50 to 200 µs after it was sent, drawn from the seed, and never before an earlier frame on the same path.

The arrival is an event of the board, like a disk's answer. There is no socket and no thread, and nothing of the host's network. The whole network of a test is one value in the monitor's memory.

**The journal.** Every frame is two lines, one when it comes in and one when it arrives:

```
t=53654410 port 1 sends 42 bytes 02:44:54:56:4d:01>ff:ff:ff:ff:ff:ff type 0806 frame 9bd80e5074fc60f6 to port 0 as packet 0, due t=53852250
t=53852250 packet 0 arrives at port 0
```

The times are nanoseconds of the guest's clock, and `frame` is a hash of the frame's bytes. A run of the test is about 3,300 frames. The journal is part of what a twin check compares, and `--out` writes it to a file a person can read and `diff`.

## 6. Why the answers land on the same instruction

A device's answer is due at a time. The run loop of M5 asks the board for its next deadline before every run of the guest, turns that time into a count of the guest's work, and stops the guest at exactly that count if the guest does not exit first. So:

- An answer that comes due **while the guest is idle** costs nothing. The guest has halted, and the clock jumps to the deadline.
- An answer that comes due **at one of the guest's own exits** is handed over there.
- An answer that comes due **while the guest computes** needs a stop: the counter's interrupt a little before the count, then single steps to it.

In all three cases the guest gets its interrupt at the same instruction in every run. That is the whole reason the devices live on the virtual CPU's own thread. A device on a second thread finishes when the host's scheduler lets it, which no run repeats. Planted leak number two shows exactly that (section 12).

On a host that cannot stop a guest at a count (the test rig, the CI runner, any AMD machine), what is due is handed over at the guest's next exit: `--events exits`. That is also the same point in every run. The devices are checked both ways (section 17).

## 7. The DST port and `/dev/dst`

A test inside the guest has things to say to whoever runs it. It says them through three I/O ports (`crates/detvm-devices/src/dst.rs`):

| Port | A write | A read |
|---|---|---|
| `0xd50` | One more byte of the message | The next byte of the reply |
| `0xd51` | A command, which takes the message gathered so far | `0xd5`: "there is a DST port here" |
| `0xd52` | | How many bytes of reply are waiting |

| Command | What it means |
|---|---|
| 2 | The system under test is set up. From here on the run is the test |
| 3 | A line for the run's log |
| 4, 5 | A property that must hold did, or did not, this time. The message is its name |
| 6 | The run is over. One byte of message: the exit code |
| 7 | Eight random bytes from the run's seed, as the reply |

The guest starts every exchange, at an instruction of its own, so the channel is as repeatable as the guest. The monitor keeps a journal of everything said, each line with its time, and that journal is compared by the twin check like the switch's.

**The exit code ends the run.** After every exit the run loop asks the board whether the guest has ended the run, and if so stops there: `the guest ended the run with exit code 0`. The command's own exit status follows it: 0 for exit code 0 with every assertion held, and a new status, 4, for any other exit code or a failed assertion.

**Why ports, and why a module.** A hypercall from a user program is refused by KVM, and port I/O needs privilege. So a small kernel module, `dst.ko` (`guest/dst-kmod/dst.c`, 158 lines), offers the port as the file `/dev/dst`: a program writes one command with its message, and reads the reply. The module refuses to load on a machine whose port `0xd51` does not read `0xd5`. The plan allowed for the agent to use the port directly at first, with the module to follow. The module was built at once, in the same container as the kernel it belongs to, and the client of the test, an ordinary program, uses it.

`guest/dst` is the library a guest program links: `Dst::open()`, then `setup_complete`, `log`, `assert`, `random` and `exit`. It is 125 lines over the standard library, with no `unsafe`.

## 8. The agent

`guest/agent` is the guest's first program, PID 1, in Rust. It turns one kernel into several machines:

1. It mounts `/proc`, `/sys` and `/dev`, and loads `dst.ko`.
2. It reads the plan of the test. The kernel's command line says which: `detvm.plan=NAME`.
3. For every node it starts a child, and the child, before it becomes the node's program, moves into **namespaces of its own**: a network stack, a table of mounts, and a host name. The agent's k-th card is moved into the k-th node's network stack and given the node's address. The k-th disk is mounted on `/data` in the node's mounts.
4. It waits where the plan says to, tells the monitor that set-up is complete, and starts the test.
5. When the test ends it stops the other nodes, has everything written to the disks, and ends the run with the test's exit code through `/dev/dst`.

A program in a node sees a machine with one card, one disk and nobody else on it. The other nodes are reachable only through its card, which means only through the monitor's switch.

A plan is a few lines of text (`guest/redis/etc/*.plan`):

```
node   server  10.0.0.1  /bin/redis-server /etc/redis.conf
ready  6379
test   client  10.0.0.2  /bin/workload --server 10.0.0.1:6379 --seed {seed} --ops {ops:400} --connections {connections:4}
```

`node` starts a node and goes on. `ready` waits until the node before accepts a connection on that port. `test` starts a node and waits for it, and its exit code is the run's. Words in braces come from the kernel's command line (`detvm.ops=2000`) or have the value after the colon. `{seed}` is a number the agent asks the monitor for, so the client's commands follow the run's seed.

There are five plans: `redis`, `verify` (the server starts again on a disk an earlier run left, and the client only reads), `ping` (two nodes and `ping`), `file` (one node writes a file and syncs, or shows it) and `uring` (section 15).

Moving a card into a namespace is one netlink message, and giving it an address and switching it on is four `ioctl` calls. Both are written out by hand in `guest/agent/src/linux.rs`: the agent has no dependency beyond `libc`.

## 9. The guest

**The kernel** is still Linux 6.18.66 with a minimal configuration, and M6 switched on what a machine with a database needs (`guest/kernel/config.fragment`): virtio over MMIO with devices from the command line, the block and network drivers, ext4, TCP/IP (no IPv6, no drivers for real cards), the virtio entropy driver, network and host-name namespaces, `epoll` and its relatives, both kinds of asynchronous I/O (`io_uring` among them), and loadable modules for `dst.ko`. The file is 13.8 MB, 3.4 MB more than M5's.

**The first guest still works.** M5's initramfs boots on the new kernel, and M5's kernel and initramfs boot under M6's command to M5's run (section 11).

**Redis** is 7.2.17, the last series under the BSD licence, built in a container from the release's source, checked against the checksum its makers publish: one static file of 2.4 MB with no library to find at run time (`guest/redis/build.sh`).

**The disk a node starts with** (`guest/disk/build.sh`) is an empty ext4 file system of 64 MiB. The plan was to make it inside the guest on first use. The guest's busybox has no tool for that, and what is on a disk before a run is input to the guest like the kernel is. So it is made once, in a container, with everything `mke2fs` would take from the clock or from chance written down: the file system's identity, the seed of its directory hashes, its times. Two builds give the same bytes.

**The second initramfs** (`guest/redis/initramfs.sh` writes `guest/out/redis.cpio`) holds the agent as `/init`, busybox, `dst.ko`, the Redis server and its configuration, the client, the `io_uring` program and the plans. The first initramfs, with its shell script, stays as it was for the checks of M1 to M5.

## 10. The workload

`guest/workload` is the client. It opens four connections and uses them at the same time, one thread each. Every connection draws its own row of commands from the seed: `SET`, `GET`, `DEL`, `INCR` and `APPEND`, on keys of its own, with values from one byte to four thousand, so some span several packets.

**A model.** Each connection keeps what the database must hold if every command so far did what Redis says it does, and compares every reply with the model's. A connection's keys are its own, so its model is exact whatever the other connections do.

**One key is shared.** Every connection adds to one counter now and then. Nobody can say which number a connection gets back, because that depends on who came first. But each connection must see it grow, and at the end it must be the number of additions. That key is where the order of packets shows.

**Three assertions** go to the monitor through `/dev/dst`: every reply is the one the model expects, the shared counter only grows, and at the end the database holds the model (its keys, by count, and the shared counter). The client prints one line and exits with 0 or 1:

```
DETVM-WORKLOAD: seed 17896810937926062674, 4 connections, 1600 commands: 0 wrong replies, 112 keys in the model, the shared counter at 86, replies' hash 69a4fd694e779011
```

**`--verify`** sends no write. The client works out what the same seed wrote, and reads all of it back. Run against a server that was started again on the disk an earlier run left, it checks that what was acknowledged then is there now. That is the question a database is tested for, and M9's power cut will ask it in earnest.

The server's configuration (`guest/redis/etc/redis.conf`) is the strict one: every write goes to a log on the disk and is synced before the client gets its answer. No snapshots beside the log and no rewriting of it in the background, because both start a second process, and one process is the system under test here.

## 11. What a twin check compares now

Until M5: every exit and every injected interrupt, a hash of the machine's state every hundred exits, the registers, the serial output and all of memory. M6 adds three things.

| Added | How it is compared |
|---|---|
| What the guest told the monitor | The DST port's journal, line by line. A difference is reported as its line in both runs |
| Every packet through the switch | The switch's journal, line by line: who sent what to whom, when, and when it arrived |
| The content of every disk | One more piece of the machine's state at the end, next to memory: a hash of the whole disk. Along the way each disk's piece of the state hash carries a running hash over every write |

The state hash got pieces for the new devices: `channel to the monitor`, `disk N`, `network card N`, `entropy device` and `switch`. A difference names the piece and what inside it differs, as before.

`--out DIR` writes a fifth file per run, `run-N.journals`, and `--disk-out DIR` writes each disk as `run-N.disk-K.img`. So after a twin check a person can hold the two things the milestone names in their hands: `cmp` on the two images and on the two lists of packets. The scripts do that on every seed, on top of the check's own verdict.

A record names the disks, their hashes, the number of cards, the entropy device and the device seed, and `detvm replay` refuses a record whose disk is no longer the same file.

**The fingerprint covers more, so it is another number.** A run's fingerprint is one hash over everything compared. It now includes the journals, and the state has the DST port's piece even on a machine with no other new device. M5's guest was run under M5's command, built again from its commit, and under M6's:

| | M5's command | M6's command |
|---|---|---|
| A boot: events, exits, W, clock at the end | 27,040, 26,343, 36,074,218, 1.032811592 s | The same |
| The trace and the console | | The same bytes |
| Every piece of state at the end, register by register and device by device | | The same hashes, and one piece more |
| Fingerprint | `007178524cd563fc` | `2afe4851b9542f83` |
| A preempted boot with two racing threads, seed 7: events, exits, W, clock | 32,382, 30,752, 51,420,193, 2.684974654 s | The same, trace and console too |

So nothing of M0 to M5 moved. A record made by M5's command does not replay as identical under M6's, and says where: the trace and the console are the record's, and the line of state hashes at the end has a piece it did not have.

## 12. The planted leaks

Each puts back what an ordinary monitor does, and each must turn the twin check red.

**`--leak disk-host-time`.** Every disk request takes longer by a time read from the host's clock: how far into the current half millisecond of real time the request happened to arrive. This is a disk whose speed is the host's. Two runs part at the first answer: in the run that was looked at, event 17,733, where one guest reads its clock 118 µs earlier than the other.

**`--leak net-thread`.** Frames no longer arrive at the switch's times. Each is handed to a second thread, which hands it back when the host lets it run, and the frame arrives then. The board cannot know when, so it looks every 10 µs of the guest's time while a frame is out. This is how an ordinary monitor's network works. Two runs part at the first frame whose thread was scheduled differently: event 24,531 in the run that was looked at.

Both hooks are in the board (`plant_disk_delay`, `plant_packet_relay`) and take a closure or an object from the command. The host's clock and the thread are in `bins/detvm`, so the crates that decide what a guest sees still cannot read a clock or start a thread, and the test that reads their source still passes, now over four crates.

On a host with one core the second leak is left out, like M2's leak of the host's CPUID: a second thread has no core of its own to race the guest from.

## 13. Two seeds

`--seed` is what the guest can ask the monitor for: the kernel's random-number seed, the entropy device's bytes, the DST port's random numbers, and so the client's commands. It is also where seeded preemption draws its points.

`--device-seed` is how long the disks and the network take. It defaults to the run's seed, so one number still names a run. Given on its own, it holds the workload still and moves the timing, which is how check 4 was looked at closely:

| | Device seed 0 | Device seed 1 |
|---|---|---|
| The client's seed, commands and replies | `17896810937926062674`, 1,600 commands, replies' hash `69a4fd694e779011` | The same |
| How long the first frame took | 102,688 ns | 197,840 ns |
| The order frames were sent in, 3,302 of them | | Differs from the third frame on |
| Requests to the disk | 2,031 writes, 1,359 flushes | 1,993 writes, 1,335 flushes |
| The disk at the end | `e3b37ee67a4fc15d` | `f2f48e1c012e9a54`, with as many bytes changed |
| Exits, and the clock at the end | 129,921, 1.073616798 s | 128,778, 1.073597490 s |

The same commands in another order: the four connections reach the server interleaved differently, the shared counter may hand its numbers to other connections, and the server gathers what arrived together into one write and one sync. So the log on the disk holds the same commands in another order, written in fewer or more pieces.

**The end of a run is near a grid.** The two runs of the table differ in every packet's time and by more than a thousand exits, and they end 19 µs apart. The last things a run does are a wait in the server and a wait in the agent, each ended by a timer tick, and ticks are every 4 ms of the guest's time. What follows the last tick is a short stretch of work and the last syncs. So the clock at the end tells little about a run. The journals tell everything.

The grid shows a second way. The scripts say the number of commands aloud, `--append detvm.ops=400`, which is the plan's own default. One word more on the kernel's command line is another run: the same commands and the same 3,302 frames, 1,167 exits more, and an end 100.014 ms later, at 1.173630370 s.

## 14. Experiments E4 and E5, and the speed

`scripts/e5.sh` runs the workload at 8,000 commands for five seeds, three times each: as it is, with the pages counted, and with events at exits. On the reference box, quiet:

**The speed.**

| How it was run | Seconds of the guest's time for one of ours |
|---|---|
| As it is: events at an exact count of work | **1.12** (26.0 s of the guest in 23.1 s) |
| With the written pages counted every 100 ms | 1.11 |
| With events at the guest's next exit (`--events exits`) | 2.05 (26.0 s in 12.7 s) |

The guest's second is mostly waiting for its disk or for a frame, which costs nothing real: the clock jumps. What costs is the exits, 106,000 for a second of the guest's time, and the stops.

**E4: reads of the time-stamp counter.** 1,375,603 reads in 26.0 s of the guest's time: **52,929 for a second of the guest, 59,473 for a second of ours, 50% of all exits.** Redis reads the clock around every command, and the kernel reads it for every timer and every packet. At the 2.0 µs M3 measured for one such exit that is 0.12 s of every real second, about an eighth of the run. The risk in the plan was that this would be bad enough to move the handling into the kernel before M7. It is not: the stops below cost three times as much, and are the thing to look at first.

**The stops.** 6,153 in 26.0 s: **237 for a second of the guest's time.** M5 said to count them. In one run that was taken apart, 161 of 227 stops were for a frame that arrived while the guest computed, 39 for a disk's answer and 6 for the timer. The other 21 found the guest with its interrupts off, and what was due went in a little later. A stop cost 1.7 ms here (10.4 s for 6,153), a little more than M5's 0.8 to 1.2 ms, with 490 single steps on average. The most for one stop was 4,736 steps, next to a string instruction that copies a buffer. That is the case M5 warned about, and it stayed small: nothing like the 869,885 steps of M5's boot.

Completions that are due at the same nanosecond already share a stop. Few are. The difference between 1.12 and 2.05 is the price of handing every packet over at its exact instruction, and section 21 has a way to get most of it back.

**E5: pages written to in 100 ms.** With `--dirty-every-ms 100` KVM keeps note of every page of guest memory the guest writes, and the monitor counts them every 100 ms of the guest's time:

| | Pages of 4 KiB in 100 ms of the guest's time |
|---|---|
| Under the workload, 250 stretches | Least 607, half at most 648, nine in ten at most 672, most 804. **Mean 650: 2.5 MiB for a stretch, 25 MiB for a second** |
| The first stretch of a run: the kernel's boot and the server's start | 6,373 to 6,391: 25 MiB |
| Written by the monitor's devices, in any stretch | 119 to 193, mean 164 |

The guest has 128 MiB, 32,768 pages. A snapshot every 100 ms would copy 2% of them.

**KVM's list is not the whole list.** KVM notes the pages the *guest* writes. A device that puts a disk's answer or a frame into the guest's memory writes from the monitor's side, and KVM does not see it. So the guest's memory in `detvm-kvm` keeps a list of its own for the monitor's writes, and the count above is the two together. Most pages the devices write, the guest writes too. A few in every stretch it does not: about six. A snapshot that trusted KVM's list alone would restore a machine with six stale pages. M7 starts from both lists.

**The guest cannot tell.** The run with the pages counted has the same trace as the run without, exit for exit. It costs one part in a hundred of the speed.

## 15. `io_uring`

The plan's risk list asks for it: a later database will reach its disk through `io_uring`, so confirm that it works on this disk. `guest/uring` is a small program that sets the rings up by hand, opens a file for direct I/O, hands over eight writes of one block each in one go, then one `fsync`, then eight reads in one go, and compares:

```
DETVM-URING: ok: 8 blocks of 4096 bytes written, synced and read back through io_uring. Writes answered in the order 0,1,2,3,4,5,6,7, reads in the order 0,1,2,3,4,5,6,7
```

It works, with 8 blocks and with 32, and two runs of it are identical. Three things showed that matter later:

- **The disk answers in the order it was asked.** It serves one request at a time, so nothing overtakes at the disk. Reordering there waits for a model with more than one counter to queue at.
- **The order is the kernel's too, and follows the clock.** On the box's clock the order was 0 to 7 with two seeds, with another device seed, with events at exits and with seeded preemption. On M3's clock (`--clock exits`, which the rig has to use) the same program gets its writes and its reads back in the order 0,4,1,5,2,7,3,6, and gets that on the box, on the rig's emulated AMD CPU and in the nested rig alike: the kernel's own threads finish in another order when time moves another way. With the host's counter, in the rig with stock KVM, one run of seven gave a third order, 0,1,5,2,6,3,4,7. So completions out of order exist on this disk already. They come from the kernel, and one way of running gives one order.
- **The kernel merges.** The eight reads of neighbouring blocks reached the disk as one request of 32 KiB. What a program hands over at once is not what the device sees.

## 16. The price of an exit: 1,000 ns, decided

M4 left a question for the first fingerprint of M6: an exit moves the guest's clock by 1,000 ns, and an exit costs the host 2,700 ns. Should the clock's number follow the host's?

> **Decided, 2026-12-03: it stays 1,000 ns.**

Three reasons, the second from this milestone's numbers:

1. The price is part of the guest's machine, like its CPU's speed. It must not become a measurement of the host: the same run on a faster host would then be another run.
2. Half of a database's exits are reads of the clock, which take about 20 ns on a real machine. At 1,000 ns the guest's clock already charges fifty times that. At 2,700 it would be further from a real machine, not nearer.
3. Nothing recorded since M3 has to change.

`--ns-per-exit` still sets another price for a run that wants one. The better answer is a price for each kind of exit, with a clock read cheap and a port write dear. That is a change to the guest's machine and waits until something needs it (section 21).

## 17. What running it showed

On the reference box: i7-13700KF, microcode 0x133, Ubuntu's Linux 7.0.0-44 with both parts of the detvm patch in its KVM modules, guest kernel 6.18.66. `scripts/test-kvm.sh` passes: 394 tests, 59 of them under KVM, 237 checks of the command, the same 237 again on other cores with every CPU busy, twenty seeds of preemption and ten seeds of the Redis workload under load. The lint is clean for four targets, and `cargo doc` builds without a warning.

The guest's files, each compiled or made a second time to the same bytes: the kernel (sha256 `d09507b6…`), `dst.ko` (`661c20f1…`), the Redis server (`8cfa40dd…`), the disk (`90875e10…`), and the second initramfs (`f39cf61b…`).

**The run, seed 0,** as `detvm boot --kernel guest/out/vmlinux --initrd guest/out/redis.cpio --disk guest/out/disk.img --net 2 --entropy` gives it. 1,600 commands on four connections. 129,921 exits, 295,026,223 instructions, 1.073616798 s of the guest's time, about a second of ours. 3,302 frames through the switch. The disk served 41 reads, 2,031 writes of 11.5 MB in all and 1,359 flushes, and 4.4 MB of it changed.

| Check | Result |
|---|---|
| 1. Redis in the guest serves the seeded workload to the end, and the run's exit code comes from the guest through the DST port | Yes. `0 wrong replies`, three assertions held, and `the guest ended the run with exit code 0`. A test that fails gives the run its exit code too: exit code 1 in the guest, status 4 from `detvm`. And what was acknowledged is on the disk: the server starts again on the image the run left, loads its log, and all 112 keys read back as written. On the host that image is a clean ext4 under `e2fsck`, and `debugfs` reads Redis's log out of it: 123,944 bytes |
| 2. Twin runs are identical, 100 of 100: the state hash, the disk image, and the trace of every packet through the switch | **Yes, 100 of 100.** `scripts/redis-seeds.sh` with the box quiet: for each seed two runs, and each pair is identical in everything the twin check compares, with the two disk images equal byte for byte under `cmp` and the two lists of packets equal line for line. The quiet hundred was run twice, the second time from the copies of the guest's files that are kept with the records. Seed for seed, both gave the hundred fingerprints of the loaded run of check 3: each seed was run six times to one result |
| 3. The same with the second run on another core, with the host under load, and after a host reboot | **Yes for the core and the load: 100 of 100,** the first run of each seed on CPU 14 and the second on CPU 0, with 24 busy loops and two loops that copy memory running. In all 328,025 packets, 24,266 stops and 13.2 million exits in the first runs alone. **After a reboot: yes,** the same afternoon. See below |
| 4. Different seeds give different latencies and a different packet order | Yes. Over the hundred seeds: 100 different workloads, 100 different rows of latencies, 100 different orders of packets, 100 different fingerprints. With the seed held and only the devices' seed changed, the workload and its replies stay and the order of packets differs from the third frame on (section 13) |
| 5. A file written and synced in the guest is in the disk image after the run | Yes. A node writes a line to a file on its disk and syncs. The image the run leaves holds the line, `e2fsck` on the host finds the file system clean, `debugfs` reads the file out of it, and a second boot from that image shows it. The file's date is the guest's: the first of January 2026. The image the disk started from is never written to |
| 6. E5 and E4 are recorded, and the speed | Yes, section 14. **E5:** 650 pages in 100 ms, 2.5 MiB. **E4:** 52,929 reads of the counter for a second of the guest's time, half of all exits, an eighth of the real time. **Speed:** 1.12 seconds of the guest's time for one of ours, 2.05 with events at exits. 237 stops for a second of the guest's time |
| 7. Planted leaks: each turns the twin check red | Yes. `--leak disk-host-time` and `--leak net-thread`, each with the report of where the two runs part. Both again on other cores under load |

**After a reboot of the host.** A reboot puts the stock KVM modules back, loading the patched ones needs root, and after them come E1 and E2 again (M4, M5). M6 was built and closed between two reboots. The hundred quiet seeds were run with `KEEP=.cache/m6-records`, so every one of their runs is on disk as a record: what was run and how, every exit and stop, the state hashes, the console, both journals and the fingerprint. The guest's three files are kept beside the records and the runs were made from those copies, so a later build of the guest takes nothing away from them. After the next reboot, from `detvm/`:

```sh
sudo host/modules/load.sh
E1_ROUNDS=50000 scripts/e1.sh target/release/detvm
E2_STOPS=100000 scripts/e2.sh target/release/detvm
scripts/redis-replay.sh target/release/detvm .cache/m6-records
```

The last line runs each recorded run again and must end with `=== redis-replay: every replay is its record`. The script was run before the reboot, to see that it works: 100 of 100 replays are their records, on the box quiet and once more with every CPU busy.

**Done, 2026-12-03.** The box was rebooted at 15:32. The patched modules were loaded, E1 passed with 50,000 rounds and E2 with 100,000 stops, and the replay ran: `redis-replay: 100 of 100 recorded runs came out the same again`, on a host that had been up since 15:32:33, of records made at 13:10. So a run of the database is the same run after a reboot of the host, and check 3 holds in all three of its parts.

**Also run, beyond the seven checks:**

- **Preempted by seed.** `PREEMPT=100000 SEEDS=20 scripts/redis-seeds.sh`, with every CPU busy, on CPUs 14 and 0: 20 of 20 seeds identical, disk images and lists of packets too. M5's preemption stops the guest at points the seed draws, here every 100,000 instructions on average, and lets time pass to the timer's next tick, so the kernel can switch between the server's and the clients' threads at instructions no plain run reaches. Such a run takes 5.6 s of the guest's time where a plain one takes 1.2, every reply is still the one the model expects, and each of the twenty seeds gives another order of packets.
- **With events at exits,** as on a host that cannot stop a guest, two runs of the workload are identical on the box too.
- **A recorded run replays.** `detvm replay` on a twin's second run gives the recorded run back: trace, state hashes, console, journals and fingerprint.
- **Counting pages changes nothing.** The run with `--dirty-every-ms 100` has the trace of the run without, byte for byte.
- **`io_uring`** on the disk, section 15.
- **A bug of M4's in `detvm replay`, found and fixed.** A record written by one `detvm boot --out` never replayed as identical, unless the replay was given an `--out` of its own. A boot keeps its trace only when it writes it down, the fingerprint covers the trace, and the replay kept none: it called the record different at line 0 of the trace. M5's command does the same with its own records. Every replay the checks had made until now was of a twin's record, which always keeps its trace, so nothing saw it. It showed when M5's boot was replayed under M6's command for section 11. A replay now always keeps its trace, and the checks replay a single boot's record too. The hundred records kept for check 3 are twins' records and were never affected.
- **M5's guest under M6's command** is M5's run, section 11.

## 18. Other hosts

A database in a guest needs nothing that only the box has. M6's devices and its guest run on every host M5's did, and what differs is the same as in M5: where a host cannot stop a guest, what is due reaches the guest at its next exit, and where it cannot count a guest's work, the clock is M3's. The three runs of the test rig below were made on 2026-12-03 with the final code. In the rig the workload is 160 commands and not 1,600 (`REDIS_OPS=40`): an emulated CPU is slow.

| Host | What ran |
|---|---|
| The rig, emulated: an AMD CPU in QEMU, Linux 6.18 with both parts of the patch. `step: no`, `work: none`, `stops: exits` | 59 tests under KVM and 163 checks of the command pass. Of M6's: the devices, ping, the file in the image, `io_uring`, Redis to its end and its start again on the disk, two runs identical with their disk images and their lists of packets, the replay, the devices' seed, the disk's planted leak, and the count of written pages, which works on AMD's side of KVM as on Intel's. The first frame takes 102,688 ns, and 197,840 ns with the other device seed, as on the box: a draw is the seed's on any host. Left out: the second leak, because the machine has one core, and what needs an exact stop. No second try (below) was needed |
| The rig with stock KVM (`RIG_KERNEL=stock`). `counter: host` | 59 tests and 124 checks pass: what a host with no patch can run. The devices, ping, the file, `io_uring`, and Redis to its end with every reply right and every key back after a restart. Nothing about time is checked there, and two runs of Redis differ, as they must where the guest reads the host's counter. Four of the runs needed second tries, 71 in all |
| The rig on the box's own CPU (`RIG_KERNEL=host RIG_ACCEL=kvm`): Ubuntu's 7.0.0-44 kernel in a virtual machine, with the patched modules. `step: yes`, `work: none`, `stops: exits` | 59 tests and 166 checks pass, on Intel's side of KVM, with events at exits. No second try |
| A Mac | Not tried. The lint passes for both of its targets, and the tests against the scripted CPU and of the devices need no KVM |

Getting the rig to pass took two repairs, and both are worth knowing.

**An emulated AMD CPU, a check in KVM, and a second try.** In the rig with stock KVM the Redis guest ended in every run, and the `io_uring` guest in about every second one, with `host internal error (suberror 3)`. That is KVM saying: the guest left guest mode in the middle of an interrupt's or exception's delivery, for an instruction I would have to emulate, and I do not emulate in that state.

What was seen:

- The instruction was `mov %edx,0x50(%rax)` in the kernel's `vm_notify`: the plain write to a virtio device's register that tells it to look at a queue. KVM's report names the address, `0xd0000050`, and the exit's reason, a fault in the second level of page tables. No delivery of an event touches a device's register. So the CPU's report said "an event was in delivery" when none was.
- KVM reads that from a field of an AMD CPU's exit report, and it looks at the field's bits for the kind of event without looking at its "valid" bit (`svm_check_emulate_instruction`, read in the 7.0 source the box's modules are built from).
- Entered again, the guest runs the same instruction and KVM emulates it. The workload then ends with no wrong reply, after some twenty such second tries in a run (18, 21 and 23 in three runs that were counted).

What that points to, not proven here: QEMU's emulated CPU leaves the kind of the last exception it delivered in that field, with the valid bit clear, until the guest's next exit. A real CPU clears the whole field. Had the valid bit been set, KVM would have delivered the old exception a second time and the guest would have crashed, and none did. A guest's own page fault is no exit. So a page fault and then, as the next exit, a write to a device's register is what KVM refuses.

It also fits what did not happen. Until M5 a device was I/O ports, which KVM does not emulate this way, and M6 is the first milestone whose guests write to such registers. And the rig with the patched kernel did not show it in any run: there every read of the counter is an exit, and a kernel reads its clock before it tells a disk or a card anything.

The remedy is in `detvm-kvm`, where the guest is entered (`KvmVcpu::second_tries`). KVM changes nothing of the guest when it refuses. So the monitor enters the guest once more. If the same refusal comes again with no other exit in between, the guest's event really cannot be delivered, and the run ends as before. The guest cannot tell: the instruction runs once, it is no exit, it moves no clock and is in no trace. The command says how often it happened. On the box it does not happen: Intel's side of KVM does look at the valid bit, no run there had a second try, and the hundred recorded runs replay to their fingerprints with the change in.

**busybox's `grep` and a disk image.** The check of done-when 5 looked for the file's text in the disk image with `grep`. On the box that takes a hundredth of a second. In the rig's machine, whose tools are busybox's, the same line ran for longer than twelve minutes and was stopped. Tried on the box, that `grep` takes 21 s over the image, and then does not find the text. The likely reason: it reads lines, 64 MiB of mostly zero bytes are a few very long ones, and a line ends for it at its first zero byte. The check now takes the zero bytes out first (`tr -d '\000'`), which is 0.06 s and finds the text with either `grep`. A check that passes on one machine was wrong on another for two reasons at once.

**The CI runner.** M5's commit was pushed, and its three Linux jobs passed, the rig job for the first time since M3: the fix M5 made to the rig's script holds on the runner. The fourth job, the tests on a Mac, did not run: GitHub gave it no machine. Its workflow builds the Redis server and the disk in containers beside the kernel, and the rig job keeps them between runs. **M6's commit was pushed on 2026-12-03, and the same three Linux jobs pass:** the runner's own KVM (an AMD EPYC 9V74, stock KVM, 4 m 57 s), the rig (25 m 32 s) and the lints. The Mac job again got no machine. Neither job needed a second try: on the runner's real AMD CPU the field is clear, and in its rig the kernel is the patched one.

## 19. Decisions made while building

- **An exit stays at 1,000 ns of the guest's clock.** Section 16.
- **Interrupt lines go by place, not by kind.** The design's table gave the disk line 5, the card 10 and the entropy device 11. A test has two cards or more, so the k-th device gets the k-th free line, and the entropy device, which comes last, has line 9 in the Redis test.
- **The disk works at once and answers later.** Doing the work at the moment of the request, in the order of arrival, means the content of the disk never depends on when an answer is due. Only the guest's view of time does.
- **One request at a time on a disk, and no overtaking on a path of the switch.** Both are the simplest thing that is true of some real device. Reordering is a fault, and faults are M9.
- **Two seeds, one by default.** `--device-seed` exists so that timing can be moved alone. Nothing else got a seed of its own.
- **The journals are part of the fingerprint,** and the disks' content is a piece of the state at the end. A check that compared the state hash alone would have passed the milestone's wording. The milestone names the disk image and the trace of packets, so both are compared in the clear, and a difference in either is reported as what it is.
- **`dst.ko` from the start,** and not the agent on the bare port first. The client is an ordinary program, and the module is 158 lines.
- **The module is built with the kernel,** in the same container, from the tree the kernel was built from. A module belongs to one kernel build, so they are one build.
- **The file system is made outside the guest,** with nothing in it left to chance (section 9).
- **A plan is a file in the initramfs,** picked by a word on the command line. The design has commands reach the agent as events from outside. That needs the control socket of M8.
- **The agent enters namespaces in the child,** between `fork` and `exec`, and moves the card by netlink from there. The agent itself stays in the first namespace and has one thread whenever it starts a child, which is what makes that safe.
- **Redis is run strict:** every write synced before its answer, no background process. It is the configuration under which "what was acknowledged is on the disk" can be checked at all.
- **No offloads on the card.** Frames are what they would be on a wire.
- **A second initramfs beside the first.** The first one's checks, of M1 to M5, run as they did.
- **Exit status 4** for a guest that reports failure, apart from 3 for a guest that ended in a way nobody chose.
- **The thread of the second leak is in the command, not in the devices.** The board has a hook for a relay, and the crates a guest's behaviour comes from still start no thread and read no clock.
- **One more try when KVM refuses an instruction as met in the middle of an event's delivery,** and only one. It is a remedy for an emulated CPU's quirk, it is counted and said, and a guest whose event really cannot be delivered still ends the run (section 18).
- **The written pages are counted through a second descriptor of the VM.** The run loop holds the CPU while a guest runs, and the count is taken between two bursts, when the guest stands still.

## 20. What M6 does not do

- **No faults.** The switch forwards, the disk serves. Loss, delay beyond the seed's draw, reordering, a full or failing disk and the power cut are M9. The disk has no volatile cache to lose: a write is on it the moment it is asked for.
- **No snapshots.** M7. E5's numbers and the second list of written pages are what M6 leaves for it.
- **Nothing reaches the agent from outside.** No kill, pause or script at a chosen time. M8 and M9.
- **The DST port carries no guidance and no coverage.** Five commands, section 7.
- **One clock for all nodes.** One kernel has one clock.
- **The speed was measured, not improved.** Section 14.
- **Only the box stops a guest.** In the rig, on the CI runner and on AMD the devices' events are handed over at the guest's exits. That is repeatable there too, and it is another run than the box's.
- **A program in a node is root in its namespaces.** The nodes are kept apart for the test's sake, not against a hostile program.

## 21. Things to try

- **A little slack for a device's event.** A packet or a disk's answer that comes due while the guest computes could be handed over at the guest's next exit if one comes within, say, 50 µs of the guest's time, and by a stop only if none does. Both are the same point in every run. The guest under Redis exits every 10 µs of its time on average, so most of the 237 stops a second should go. How many is for whoever tries it. The upper bound is measured: 2.05 against 1.12. The price is a completion that is late by up to the slack, on top of a latency that is drawn anyway. The timer's ticks and the points of preemption would stay exact.
- **A price for each kind of exit.** A clock read at 20 ns and a port write at a microsecond would put the guest's clock nearer to a real machine's. It changes every fingerprint.
- **A disk with more than one counter.** Completions out of order, for a database that has bugs there.
- **Reads of the clock in the kernel.** Not needed at 12% (section 14). It would be, if the stops were gone.
- **M5's way around a slow stop next to a string instruction** is still untried. The worst stop here took 4,736 steps, about 12 ms at M5's 2.5 µs a step.
