# M0: the first guest

Written 2026-12-01. What milestone M0 built, how it works, and what running it showed. **Closed 2026-12-02,** when it passed on the Intel reference box (section 7).

## 1. What M0 is

The smallest virtual machine that does something visible: a CPU, one mebibyte of memory, and one output port. The guest is 15 bytes of machine code and a line of text. It prints the line and halts.

M0 talks to KVM by hand, with no library in between, because the point is to see the interface itself. M1 kept this layer and added to it ([m1-boot-linux.md](m1-boot-linux.md), section 11).

## 2. The ten calls

A whole run of the `hello` guest is these calls, in this order. The code is `run_flat` in `crates/detvm-kvm/src/linux.rs`.

| # | Call | On | What it does |
|---|---|---|---|
| 1 | `open("/dev/kvm")` | | Gets the KVM subsystem |
| 2 | `KVM_GET_API_VERSION` | system | Must answer 12 |
| 3 | `KVM_GET_VCPU_MMAP_SIZE` | system | How large the page shared with each CPU is |
| 4 | `KVM_CREATE_VM` | system | An empty machine. Returns a new descriptor |
| 5 | `KVM_SET_TSS_ADDR` | VM | Sets aside three pages that Intel CPUs need for KVM's own use |
| 6 | `mmap`, then `KVM_SET_USER_MEMORY_REGION` | VM | 1 MiB of our memory becomes guest memory at address 0. The image is copied to 0x1000 |
| 7 | `KVM_CREATE_VCPU`, then `mmap` of its descriptor | VM | One CPU, and the page it shares with us |
| 8 | `KVM_GET_SREGS`, `KVM_SET_SREGS` | vCPU | Moves the code segment to address 0 |
| 9 | `KVM_SET_REGS` | vCPU | Instruction pointer to 0x1000, flags to their reset value |
| 10 | `KVM_RUN`, again and again | vCPU | Runs the guest until its next exit |

Three descriptors, each obtained from the one before: the system, a VM, a CPU.

No interrupt controller is created (there is no `KVM_CREATE_IRQCHIP`). That is why `hlt` comes back to us as an exit. With an interrupt controller in the kernel, KVM would put the CPU to sleep itself and we would never see it. The design depends on this from M1 on.

## 3. The guest

```
1000  BE 0F 10    mov  si, 0x100f   address of the text, right after the code
1003  BA F8 03    mov  dx, 0x3f8    the serial port
1006  AC          lodsb             al = [si], then si += 1
1007  84 C0       test al, al       a zero byte ends the text
1009  74 03       jz   0x100e
100b  EE          out  dx, al       exit to the monitor: one byte to the port
100c  EB F8       jmp  0x1006
100e  F4          hlt               exit to the monitor: nothing left to do
100f  "hello from the guest\n", 0
```

A new CPU is in real mode, the 16-bit mode of the 8086, as a real one is after reset. So the first guest is 16-bit code. It needs no stack, no interrupt table and no page tables.

The bytes were assembled by hand. `guests/check.sh` assembles the sources in `guests/` with clang and compares: all three guests match.

## 4. What an exit looks like

`detvm run hello --trace`, from the run described in §7:

```
     0 rip=0x100b out port=0x3f8 size=1 data=68
     1 rip=0x100b out port=0x3f8 size=1 data=65
    ...
    20 rip=0x100b out port=0x3f8 size=1 data=0a
    21 rip=0x100f hlt
hello from the guest
detvm: halted after 22 exits, rip=0x100f, 21 bytes of serial output, fingerprint ce1afbf55c345497
```

Twenty-one bytes, twenty-one exits, then the halt. Each `out` leaves guest mode, returns from `KVM_RUN` into our loop, is handled, and enters the guest again. That round trip is the main cost of a virtual machine, and it is why real devices batch their work (M6).

The data of a port access is not in the exit structure. It sits in the same shared page, at an offset the kernel gives (`data_offset`). `KvmVcpu::run` checks that the offset and length stay inside the page before it makes a slice of them.

## 5. What the instruction pointer shows

The trace records the instruction pointer at each exit. Three exits, three different rules:

| Exit | Pointer at the exit | Meaning |
|---|---|---|
| `out` at 0x100b | 0x100b, the `out` itself | KVM has not finished the instruction. It finishes it at the start of the next `KVM_RUN` |
| `hlt` at 0x100e | 0x100f, the next instruction | Finished before the exit |
| memory write at 0x1005 (the `mmio` guest) | 0x100a, the next instruction | Finished before the exit |

So right after a port exit the CPU is in the middle of an instruction. Its state cannot be saved there. This is the "clean point" rule of the design (§12): before a snapshot, enter the guest once more with `immediate_exit` set so the pending instruction completes. M7 needs it. M0 shows why.

## 6. The twin check and the leak

`detvm twin` runs a guest several times, each in a fresh VM, and compares every exit, the registers, the serial output and all of memory. It reports the first difference.

- `hello` and `mmio` are identical over every run. They ask the outside world for nothing.
- `tsc` executes `rdtsc` and prints the low four bytes of the answer. KVM lets the guest read the real counter, so the runs differ:

```
DIFFERENT: run 2 is not run 1. First difference: exit 0: rip=0x1008 out port=0x3f8 size=1 data=80  vs  rip=0x1008 out port=0x3f8 size=1 data=e8
```

`tsc` is the planted leak. A comparison that has only ever said "identical" could be broken and nobody would know. The test `the_time_stamp_counter_makes_twin_runs_differ` fails if the twin check ever stops seeing this difference.

It is also the first real leak the project must close. In M3 `rdtsc` exits to the monitor, which answers with virtual time, and this guest prints the same bytes on every run. That test then flips: `tsc` must be identical.

## 7. Where it ran, and the results

| Where | Result |
|---|---|
| Mac (arm64), `cargo test --workspace` | 17 tests pass: the run loop against the scripted CPU, the twin comparison, the layout of every KVM structure, the guests' jump targets |
| Mac, `scripts/qemu-rig/run.sh`: QEMU 11.1.4 emulating x86-64 with AMD SVM, Alpine's Linux 6.18.66 inside, its `kvm-amd` module | 7 of 7 KVM tests pass. `hello` identical over 10 runs, `mmio` identical over 10 runs, `tsc` different on the second run. About 4 seconds for the whole boot and run |
| **Linux reference box,** 2026-12-02: i7-13700KF, Intel VT-x, microcode 0x133, Ubuntu's Linux 7.0.0-44, `scripts/test-kvm.sh` | **Passes.** 7 of 7 KVM tests. `hello` and `mmio` identical over 10 runs, `tsc` different on the second run. The whole script, Linux boots of M1 included, takes under 6 seconds |
| GitHub's Linux runner, 2026-12-02: AMD EPYC 9V74, Linux 7.0.0-1020-azure, the CI job | 7 of 7 KVM tests pass, and so do the flat-guest checks. The first run on a real AMD CPU |

The rig proves that detvm's use of the KVM interface is correct: the same kernel code handles these calls on both vendors, except for the last step into the CPU. It does not prove the Intel path. The run on the box does, and with it M0 is done.

The run on the box, with the 21 trace lines of `hello` cut to three:

```
=== host
7.0.0-44-generic
model name	: 13th Gen Intel(R) Core(TM) i7-13700KF
microcode	: 0x133
vmx
=== tests
     Running tests/first_guest.rs
test an_image_too_large_for_real_mode_is_refused ... ok
test a_write_above_memory_comes_to_the_monitor ... ok
test a_guest_that_never_halts_stops_at_its_exit_budget ... ok
test hello_prints_its_text_and_halts ... ok
test guest_memory_is_the_image_and_zeroes ... ok
test the_time_stamp_counter_makes_twin_runs_differ ... ok
test twin_runs_of_hello_are_identical ... ok
test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.13s
=== the detvm command
--- hello runs, with its trace
     0 rip=0x100b out port=0x3f8 size=1 data=68
    ...
    20 rip=0x100b out port=0x3f8 size=1 data=0a
    21 rip=0x100f hlt
hello from the guest
detvm: halted after 22 events, rip=0x100f, 21 bytes of serial output, fingerprint ce1afbf55c345497
ok: hello runs, with its trace
--- hello is identical over 10 runs
identical: 10 runs, fingerprint ce1afbf55c345497
ok: hello is identical over 10 runs
--- tsc differs between runs
DIFFERENT: run 2 is not run 1. First difference: exit 0: rip=0x1008 out port=0x3f8 size=1 data=d6  vs  rip=0x1008 out port=0x3f8 size=1 data=2b
ok: tsc differs between runs
--- a write above memory ends the run
     0 rip=0x100a mmio-write addr=0x100000 data=5a
detvm: write to unmapped address 0x100000 after 1 events, rip=0x100a, 0 bytes of serial output, fingerprint 30f1d04ba76715f8
ok: a write above memory ends the run
--- the mmio guest is identical over 10 runs
identical: 10 runs, fingerprint 30f1d04ba76715f8
ok: the mmio guest is identical over 10 runs
```

Two things the box adds to what the rig showed:

- **The same guest gives the same record on three CPUs.** The fingerprints of `hello` (`ce1afbf55c345497`) and `mmio` (`30f1d04ba76715f8`) are the same on the Intel box, on the real AMD CPU of the CI runner, and on the emulated AMD CPU of the rig. A fingerprint covers the trace, the general registers, the console and all of memory. It is a hash, so this is evidence and not a comparison of the records (section 8). It says that a guest which asks the outside world for nothing already runs the same way on both vendors.
- **The three instruction-pointer rules of section 5 hold on Intel** as they do on AMD: `0x100b` at the `out`, `0x100f` after the `hlt`, `0x100a` after the memory write.

## 8. What M0 does not do

- No interrupts. A halted guest is a finished guest.
- A guest that loops without any exit cannot be stopped. `KVM_RUN` does not return. Interrupting the guest at a chosen instruction is M5.
- The twin check compares general registers and memory, not the full CPU state (segment, control and floating-point registers). The full state hash is M2.
- The fingerprint is a plain 64-bit hash for people to read. Equality is always decided by comparing the records themselves.

## 9. Things to try

1. Run `strace -e trace=ioctl,mmap,openat target/release/detvm run hello` and match each line to the table in §2.
2. Write a guest of your own in `guests/`, assemble it with the command in `guests/check.sh`, cut out the bytes, and run it with `detvm run my.bin --trace`.
3. Add `in al, dx` (byte `EC`) to a guest and find the `0xff` it reads in the trace. No device answered, so the board gave the fixed value.
4. Remove the `KVM_SET_TSS_ADDR` call and run on the Intel box. On a current CPU it should still work. The kernel's KVM documentation says when it does not.
5. Change `hello` to print through `rep outsb` and count the exits in the trace. Does KVM hand the text over in one exit or byte by byte?
