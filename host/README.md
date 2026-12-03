# The host side of detvm

detvm runs on Linux KVM. Two things it needs from KVM are not in mainline Linux: a way to
answer the guest's reads of the time-stamp counter itself (since milestone M3), and a way
to run the guest one instruction at a time without the guest noticing (since M5). This
directory holds the kernel patch that adds them, in two parts, and the two ways the
patched KVM gets under detvm.

The patch is kernel code, so it is under the kernel's licence, **GPL-2.0**, and not under
the licence of the rest of this repository. That covers the files in `patches/` and what
`patches/make-patch.py` writes.

## Why a patch

A guest reads the time with the `rdtsc` instruction, thousands of times in a boot. On stock
KVM the CPU answers by itself, with the host's time, and the monitor never hears of it. No
run of such a guest can be repeated.

The CPU can be told to stop at these instructions: Intel calls the switch "RDTSC exiting",
AMD has an intercept for each instruction. KVM knows both, and uses them only to pass the
choice on to a hypervisor running inside a guest. Nothing in KVM hands the stop to the
program that runs the VM. The first part of the patch does, in about 130 lines.

The second part is for milestone M5, which stops a guest at an exact instruction. The last
few hundred instructions before such a stop are taken one at a time. KVM has a single step
(`KVM_GUESTDBG_SINGLESTEP`), and it works by setting the trap flag in the guest's own flags
register. A guest that pushes its flags reads the flag there: measured on the reference
box, `pushf; pop ax` gave `0x0102` where `0x0002` is right. The flag also lands in every
interrupt frame the guest takes while it is stepped, a guest's `popf` or `iret` can clear
it, and KVM drops the "interrupt shadow" of `sti` and `mov ss` for every stepped
instruction, which moves an interrupt one instruction forward. Intel's CPUs have a step
that changes nothing a guest can see, the "monitor trap flag", a switch of the CPU's
virtualization itself. KVM uses it only for a hypervisor inside a guest. The second part
of the patch hands it to the program that runs the VM, in 36 lines of code and as many of
text for the kernel's manual.

## What the patch adds

Two capabilities and two exits, described in full in the text the patch adds to
`Documentation/virt/kvm/api.rst`.

**Part 1, the time-stamp counter** (`kvm-rdtsc-exit`):

- `KVM_CAP_X86_RDTSC_EXIT`, switched on per VM with `KVM_ENABLE_CAP` before the first vCPU
  is created.
- With it, `rdtsc` and `rdtscp` in the guest end `KVM_RUN` with exit reason
  `KVM_EXIT_X86_RDTSC`. The program writes the counter's value into the run page, and the
  next `KVM_RUN` finishes the instruction with it. For `rdtscp` KVM supplies the CPU's
  number, which is a register the guest owns.
- Both numbers are `0x64760001`, far from the ones mainline hands out, so that a later
  mainline capability cannot take them.

The counter can also be read as a register (`MSR_IA32_TSC`). The patch leaves that way
alone, because KVM already lets a program close it: detvm denies the register with
`KVM_X86_SET_MSR_FILTER` and answers the read itself.

| File | Change |
|---|---|
| `include/uapi/linux/kvm.h` | The capability, the exit reason, and the exit's place in the run page |
| `arch/x86/include/asm/kvm_host.h` | One flag per VM |
| `arch/x86/kvm/x86.c` | Switching the capability on, making the exit, finishing the instruction |
| `arch/x86/kvm/vmx/vmx.c` | Intel: "RDTSC exiting" on, and handlers for the two exits |
| `arch/x86/kvm/svm/svm.c` | AMD: the two intercepts on, and their handlers |
| `Documentation/virt/kvm/api.rst` | The interface, in the kernel's own manual |

**Part 2, the single step** (`kvm-step-exit`, applied on top of part 1):

- `KVM_CAP_X86_STEP_EXIT`, switched on and off per vCPU with `KVM_ENABLE_CAP` (the first
  argument is 1 or 0). Asked about with `KVM_CHECK_EXTENSION`, it answers 1 on an Intel CPU
  that has the monitor trap flag and 0 everywhere else, AMD included: AMD's virtualization
  has no such switch.
- While it is on, `KVM_RUN` returns with exit reason `KVM_EXIT_X86_STEP` after one guest
  instruction. "One instruction" is the CPU's own notion. A string instruction with a
  repeat prefix returns after each round. An instruction that faults returns when the
  fault has been delivered, before the handler's first instruction, and so does an
  interrupt the program injected. An instruction that leaves the guest for a reason of
  its own gives that exit and not this one. And an instruction KVM finishes in the kernel
  without telling the program, such as `cpuid`, is followed by the next before the step
  ends.
- Nothing the guest can read changes: not its flags, not its interrupt shadow, not its
  debug registers.
- Both numbers are `0x64760002`.

| File | Change |
|---|---|
| `include/uapi/linux/kvm.h` | The capability and the exit reason |
| `arch/x86/include/asm/kvm_host.h` | One flag per vCPU |
| `arch/x86/kvm/x86.h`, `x86.c` | Whether this CPU can do it, and switching the capability on and off |
| `arch/x86/kvm/vmx/vmx.c` | Intel: the monitor trap flag set before each entry into the guest while the flag is on, and its exit handed to the program |
| `Documentation/virt/kvm/api.rst` | The interface, in the kernel's own manual |

There is one pair of patches per kernel release they have been carried to, the same change
on the lines of each:

| Patches | For | Used by |
|---|---|---|
| `patches/kvm-rdtsc-exit-6.18.patch`, `patches/kvm-step-exit-6.18.patch` | Linux 6.18.66 | The test rig's kernel |
| `patches/kvm-rdtsc-exit-7.0.patch`, `patches/kvm-step-exit-7.0.patch` | Linux 7.0.14, as Ubuntu 26.04 ships it (7.0.0-44.44) | The reference box |

`patches/make-patch.py` is how they were made, and how to carry the change to another
release: `make-patch.py rdtsc <source>` and `make-patch.py step <source>` edit a kernel
source tree in place. `patches/regen.sh <release> <unchanged source>` writes both patch
files of a release again from it.

## The test rig's kernel

The QEMU rig (`scripts/qemu-rig/run.sh`) boots a whole emulated PC, and in it a kernel with
the patch and KVM built in. So the patch runs before it goes anywhere near a real machine,
on AMD's side of KVM, which is the side the emulator has.

```sh
host/rig-kernel/build.sh      # needs Docker; writes host/out/rig-bzImage
scripts/qemu-rig/run.sh       # uses it
```

`RIG_KERNEL=stock scripts/qemu-rig/run.sh` boots a stock kernel instead, to see what detvm
does on a host without the patch: it refuses a run unless told to let the guest read the
host's counter (`--leak host-tsc`).

The emulated CPU is AMD's, so the rig as it stands never runs the second part of the
patch: there the capability answers 0, and that is all the rig can check of it. On an
Intel machine with KVM the rig can run the test machine on the real CPU instead, with the
CPU's virtualization passed through to it:

```sh
RIG_KERNEL=host RIG_ACCEL=kvm scripts/qemu-rig/run.sh
```

That boots this machine's own kernel in a VM, loads the modules `host/modules/build.sh`
made (the very files `load.sh` would load) and runs the tests against them. The single
step was first run this way, on 2026-12-03, before the modules were loaded into the
reference box's running kernel. A VM has no hardware counters, so what this tries is the
step itself: one instruction per step, the trap flag out of the guest's sight, a string
instruction round by round, the interrupt shadow kept. Stopping at an exact count needs
the real machine.

## A real machine: the KVM modules, built again

On a real machine KVM is three modules of the running kernel: `kvm`, and `kvm-intel` or
`kvm-amd`. The patch goes in by building those three again from the kernel's own source
and loading them in place of the ones in use. Nothing else of the kernel changes, nothing
is installed, and a reboot undoes it.

```sh
host/modules/build.sh --stock      # no root. Checks the build: see below
host/modules/build.sh              # no root. Writes host/out/modules-<release>/
sudo host/modules/load.sh          # swaps the modules. No VM may be running
detvm host                         # says "counter: virtual" and "step: yes" when both parts are in
sudo host/modules/load.sh --stock  # back to the kernel's own modules. Or reboot
```

**What `build.sh` does.** It fetches the source package of the exact kernel that is
running (`apt-get download`, no root), unpacks it under `.cache/`, lays the kernel's
headers package over it (the configuration, the generated headers, the symbol checksums
and the build's own tools), applies the two parts of the patch, and builds the one
directory `arch/x86/kvm`. It knows Ubuntu only.

**How to know the build is right.** A module built from other source, with another
compiler or other options than the kernel's own could load and then misbehave in ways no
test here would find. So `build.sh --stock` builds the three modules *without* the patch
and compares their machine code and data with the modules the kernel came with, byte for
byte. When they are the same, the source, the configuration, the compiler and its options
are the kernel's own, and the patched modules differ from the shipped ones by the patch
and by nothing else. On the reference box they are the same: 1,135,970 bytes of code in
the three modules. Getting there took three options that Ubuntu's build passes to `make`
and that no configuration file records. The script has them, with the reason for each.

**What `load.sh` does, as root.** It checks that no virtual machine is running and that no
program has `/dev/kvm` open, and refuses otherwise. It unloads the three modules, loads the
patched ones from `host/out/`, and puts the stock ones back if that fails. It gives the
modules the options `/etc/modprobe.d` has for them.

**What it means for the machine.**

- Every VM on the machine runs on these modules while they are loaded: QEMU, Firecracker,
  anything. A VM that does not ask for the new capabilities behaves as before. Each part
  of the patch adds one test of a flag that is off.
- The kernel's log says it is "tainted" until the next boot, because the modules are not
  the ones its maker signed. That changes nothing in how it runs. A machine with Secure
  Boot on refuses the modules.
- After a kernel update the modules no longer fit. `build.sh` builds them for the new
  kernel, if a patch for its release exists.

## What a host without the patch can do

Everything except give a guest the monitor's clock. `detvm host` says which kind of host
this is. On a stock host `detvm run`, `boot` and `twin` refuse with a message that names the
patch. With `--leak host-tsc` they run, the guest reads the host's counter, and the run
cannot be repeated. The tests and `scripts/cli-checks.sh` find out which kind of host they
are on, run what can be run there, and say what they left out.

A host with the first part and without the second (modules built before M5, or an AMD
CPU) runs every guest the same way twice, and cannot stop one between two of its exits.
`detvm host` says `step: no` and `stops: exits`. A guest that counts its work then runs
only with `--events exits`: a timer's interrupt reaches it at its next exit, as in M4, and
a guest that computes without an exit gets none.

## What else the host has to offer since M4: counters

From milestone M4 the guest's clock follows the guest's work, which the CPU counts in one of
its performance counters while it is in guest mode. That needs nothing in the kernel beyond
what Linux has. It does need a real machine:

- **Hardware counters.** A virtual machine usually has none, and neither has the test rig.
  `detvm host` says `work: counted` or `work: none`. Where it says `none`, a guest runs only
  with `--clock exits`, the clock of M3.
- **Leave to use them.** `kernel.perf_event_paranoid` at 1 or lower lets a plain user count
  a guest's work. Experiment E1 also disturbs a whole core, which needs 0 or lower.
- **A count that was measured.** Whether a counter is exact belongs to a CPU model, its
  microcode and the kind of core. `detvm host` says what experiment E1 found on this one, or
  that nobody has run it. `scripts/e1.sh` runs it.

**Since M5 the counter also interrupts.** A stop at an exact count of work starts with a
second counter that raises an interrupt a little before the count (`detvm-progress`,
`alarm.rs`). That is the kernel's ordinary "sampling" interface and needs no more leave
than counting does. The interrupt arrives some instructions late, and experiment E2
measures how many on this CPU: `scripts/e2.sh`. `detvm host` says `stops: exact` when a
guest can be stopped that way here: the count, and the step of the patch's second part.

`scripts/host-check.sh target/release/detvm` reads all of this, and the settings the
design asks for (the NMI watchdog, `freeze_on_smi`, cores kept free, swap), and says what
it found. It changes nothing: every line about a setting ends with the command that would.

After a reboot both halves have to be looked at again: the patched modules are gone until
`host/modules/load.sh` has run, and a microcode update that came with the reboot makes the
count "not measured" until E1 has run again. E2's margin belongs to the same three: the
CPU, its microcode and the kernel.
