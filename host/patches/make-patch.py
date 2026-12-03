"""Makes the detvm changes to a copy of the KVM sources of one Linux release.

    make-patch.py rdtsc <directory holding the kernel source, or just the files below>
    make-patch.py step  <the same directory, after `rdtsc` has been run on it>

There are two changes, and each is a patch of its own:

    rdtsc   kvm-rdtsc-exit-<release>.patch   user space supplies the time-stamp counter
    step    kvm-step-exit-<release>.patch    KVM_RUN ends after one guest instruction

The patches in this directory were made with it: copy the files it edits out of a kernel
source tree, twice, run `rdtsc` on one copy, and `diff -urN` the two. Then copy the edited
files once more, run `step` on that copy, and `diff -urN` again. `regen.sh` does all of
that. To carry the changes to another release, do the same there. Each edit names the lines
it expects, and the script stops at the first one it does not find, which is where that
release differs.

The files: include/uapi/linux/kvm.h, arch/x86/include/asm/kvm_host.h, arch/x86/kvm/x86.c,
arch/x86/kvm/x86.h, arch/x86/kvm/vmx/vmx.c, arch/x86/kvm/svm/svm.c,
Documentation/virt/kvm/api.rst.

The output is kernel code, under the kernel's licence: GPL-2.0.
"""
import pathlib, sys, re

if len(sys.argv) != 3 or sys.argv[1] not in ("rdtsc", "step"):
    sys.exit(__doc__)
change, root = sys.argv[1], pathlib.Path(sys.argv[2])

def edit(path, pairs):
    p = root / path
    s = p.read_text()
    for old, new in pairs:
        if s.count(old) != 1:
            sys.exit(f"{path}: anchor found {s.count(old)} times: {old[:70]!r}")
        s = s.replace(old, new)
    p.write_text(s)

def rdtsc_exit():
    """KVM_CAP_X86_RDTSC_EXIT: user space supplies the time-stamp counter."""
    # ---- the interface: one exit reason, one member of kvm_run, one capability
    kvm_h = (root / "include/uapi/linux/kvm.h").read_text()
    last_exit = re.findall(r"^#define KVM_EXIT_\w+\s+\d+\n", kvm_h, re.M)
    last_exit = [l for l in last_exit if "KVM_EXIT_IO_" not in l and "HYPERV_" not in l and "XEN_HCALL" not in l][-1]
    last_cap = re.findall(r"^#define KVM_CAP_\w+ \d+\n", kvm_h, re.M)[-1]
    edit("include/uapi/linux/kvm.h", [
        (last_exit, last_exit + """/*
 * Not in mainline Linux: the detvm patch. The number is far from the ones mainline hands out,
 * so that no later exit reason can take it.
 */
#define KVM_EXIT_X86_RDTSC        0x64760001
"""),
        ("""			__u64 data; /* kernel <-> user */
		} msr;
""", """			__u64 data; /* kernel <-> user */
		} msr;
		/* KVM_EXIT_X86_RDTSC */
		struct {
			__u64 tsc; /* user -> kernel: what the guest reads in EDX:EAX */
			__u32 aux; /* kernel <-> user: what RDTSCP puts in ECX */
			__u8 rdtscp; /* kernel -> user: 1 for RDTSCP, 0 for RDTSC */
			__u8 pad[3];
		} rdtsc;
"""),
        (last_cap, last_cap + """/* Not in mainline Linux: the detvm patch. See KVM_EXIT_X86_RDTSC. */
#define KVM_CAP_X86_RDTSC_EXIT 0x64760001
"""),
    ])

    edit("arch/x86/include/asm/kvm_host.h", [
        ("""	/* Deflect RDMSR and WRMSR to user space when they trigger a #GP */
	u32 user_space_msr_mask;
""", """	/* Deflect RDMSR and WRMSR to user space when they trigger a #GP */
	u32 user_space_msr_mask;

	/* Hand RDTSC and RDTSCP to user space: KVM_CAP_X86_RDTSC_EXIT. */
	bool rdtsc_exit;
"""),
        ("""int kvm_emulate_rdpmc(struct kvm_vcpu *vcpu);
""", """int kvm_emulate_rdpmc(struct kvm_vcpu *vcpu);
int kvm_rdtsc_exit_to_user(struct kvm_vcpu *vcpu, bool rdtscp);
"""),
    ])

    export = "EXPORT_SYMBOL_FOR_KVM_INTERNAL" if "EXPORT_SYMBOL_FOR_KVM_INTERNAL(kvm_emulate_rdpmc)" in (root / "arch/x86/kvm/x86.c").read_text() else "EXPORT_SYMBOL_GPL"
    edit("arch/x86/kvm/x86.c", [
        (f"""	return kvm_skip_emulated_instruction(vcpu);
}}
{export}(kvm_emulate_rdpmc);
""", f"""	return kvm_skip_emulated_instruction(vcpu);
}}
{export}(kvm_emulate_rdpmc);

static int complete_userspace_rdtsc(struct kvm_vcpu *vcpu)
{{
	struct kvm_run *run = vcpu->run;

	/* User space moved the guest somewhere else: there is nothing to finish. */
	if (unlikely(!kvm_is_linear_rip(vcpu, vcpu->arch.cui_linear_rip)))
		return 1;

	kvm_rax_write(vcpu, (u32)run->rdtsc.tsc);
	kvm_rdx_write(vcpu, run->rdtsc.tsc >> 32);
	if (run->rdtsc.rdtscp)
		kvm_rcx_write(vcpu, run->rdtsc.aux);
	return kvm_skip_emulated_instruction(vcpu);
}}

/*
 * The guest executed RDTSC or RDTSCP, and the VM has KVM_CAP_X86_RDTSC_EXIT. The CPU has
 * already checked that the guest may execute the instruction (CR4.TSD and the privilege
 * level come before the intercept), so what is left is the value. User space supplies it.
 */
int kvm_rdtsc_exit_to_user(struct kvm_vcpu *vcpu, bool rdtscp)
{{
	struct kvm_run *run = vcpu->run;
	u64 aux = 0;

	if (rdtscp && kvm_msr_read(vcpu, MSR_TSC_AUX, &aux))
		aux = 0;

	run->exit_reason = KVM_EXIT_X86_RDTSC;
	run->rdtsc.tsc = 0;
	run->rdtsc.aux = (u32)aux;
	run->rdtsc.rdtscp = rdtscp;
	memset(run->rdtsc.pad, 0, sizeof(run->rdtsc.pad));

	vcpu->arch.cui_linear_rip = kvm_get_linear_rip(vcpu);
	vcpu->arch.complete_userspace_io = complete_userspace_rdtsc;
	return 0;
}}
{export}(kvm_rdtsc_exit_to_user);
"""),
        ("""	case KVM_CAP_X86_USER_SPACE_MSR:
	case KVM_CAP_X86_MSR_FILTER:
""", """	case KVM_CAP_X86_USER_SPACE_MSR:
	case KVM_CAP_X86_MSR_FILTER:
	case KVM_CAP_X86_RDTSC_EXIT:
"""),
        ("""	case KVM_CAP_X86_USER_SPACE_MSR:
		r = -EINVAL;
		if (cap->args[0] & ~KVM_MSR_EXIT_REASON_VALID_MASK)
			break;
		kvm->arch.user_space_msr_mask = cap->args[0];
		r = 0;
		break;
""", """	case KVM_CAP_X86_USER_SPACE_MSR:
		r = -EINVAL;
		if (cap->args[0] & ~KVM_MSR_EXIT_REASON_VALID_MASK)
			break;
		kvm->arch.user_space_msr_mask = cap->args[0];
		r = 0;
		break;
	case KVM_CAP_X86_RDTSC_EXIT:
		r = -EINVAL;
		if (cap->args[0] > 1)
			break;
		/* The intercepts are set when a vCPU is created. */
		mutex_lock(&kvm->lock);
		if (!kvm->created_vcpus) {
			kvm->arch.rdtsc_exit = cap->args[0];
			r = 0;
		}
		mutex_unlock(&kvm->lock);
		break;
"""),
    ])

    edit("arch/x86/kvm/vmx/vmx.c", [
        ("""	exec_control &= ~(CPU_BASED_RDTSC_EXITING |
			  CPU_BASED_USE_IO_BITMAPS |
			  CPU_BASED_MONITOR_TRAP_FLAG |
			  CPU_BASED_PAUSE_EXITING);
""", """	exec_control &= ~(CPU_BASED_RDTSC_EXITING |
			  CPU_BASED_USE_IO_BITMAPS |
			  CPU_BASED_MONITOR_TRAP_FLAG |
			  CPU_BASED_PAUSE_EXITING);

	/*
	 * KVM_CAP_X86_RDTSC_EXIT: RDTSC, and RDTSCP when the guest has it, exit, and user
	 * space supplies the value. Every CPU with VMX can do this.
	 */
	if (vmx->vcpu.kvm->arch.rdtsc_exit &&
	    !WARN_ON_ONCE(!(vmcs_config.cpu_based_exec_ctrl & CPU_BASED_RDTSC_EXITING)))
		exec_control |= CPU_BASED_RDTSC_EXITING;
"""),
        ("""	[EXIT_REASON_RDPMC]                   = kvm_emulate_rdpmc,
""", """	[EXIT_REASON_RDPMC]                   = kvm_emulate_rdpmc,
	[EXIT_REASON_RDTSC]                   = handle_rdtsc,
	[EXIT_REASON_RDTSCP]                  = handle_rdtscp,
"""),
        ("""/*
 * The exit handlers return 1 if the exit was handled fully and guest execution
 * may resume.  Otherwise they set the kvm_run parameter to indicate what needs
 * to be done to userspace and return 0.
 */
""", """/*
 * These two exits happen only with KVM_CAP_X86_RDTSC_EXIT, which sets "RDTSC exiting". A
 * guest without RDTSCP in its CPUID never gets here for RDTSCP: the CPU raises #UD first.
 */
static int handle_rdtsc(struct kvm_vcpu *vcpu)
{
	return kvm_rdtsc_exit_to_user(vcpu, false);
}

static int handle_rdtscp(struct kvm_vcpu *vcpu)
{
	return kvm_rdtsc_exit_to_user(vcpu, true);
}

/*
 * The exit handlers return 1 if the exit was handled fully and guest execution
 * may resume.  Otherwise they set the kvm_run parameter to indicate what needs
 * to be done to userspace and return 0.
 */
"""),
    ])

    edit("arch/x86/kvm/svm/svm.c", [
        ("""	if (kvm_cpu_cap_has(X86_FEATURE_RDTSCP)) {
		if (guest_cpu_cap_has(vcpu, X86_FEATURE_RDTSCP))
			svm_clr_intercept(svm, INTERCEPT_RDTSCP);
		else
			svm_set_intercept(svm, INTERCEPT_RDTSCP);
	}
""", """	if (kvm_cpu_cap_has(X86_FEATURE_RDTSCP)) {
		if (guest_cpu_cap_has(vcpu, X86_FEATURE_RDTSCP) &&
		    !vcpu->kvm->arch.rdtsc_exit)
			svm_clr_intercept(svm, INTERCEPT_RDTSCP);
		else
			svm_set_intercept(svm, INTERCEPT_RDTSCP);
	}

	/* KVM_CAP_X86_RDTSC_EXIT: user space supplies the time-stamp counter. */
	if (vcpu->kvm->arch.rdtsc_exit)
		svm_set_intercept(svm, INTERCEPT_RDTSC);
	else
		svm_clr_intercept(svm, INTERCEPT_RDTSC);
"""),
        ("""	[SVM_EXIT_RDPMC]			= kvm_emulate_rdpmc,
""", """	[SVM_EXIT_RDPMC]			= kvm_emulate_rdpmc,
	[SVM_EXIT_RDTSC]			= rdtsc_interception,
"""),
        ("""	[SVM_EXIT_RDTSCP]			= kvm_handle_invalid_op,
""", """	[SVM_EXIT_RDTSCP]			= rdtscp_interception,
"""),
        ("""static int (*const svm_exit_handlers[])(struct kvm_vcpu *vcpu) = {
""", """static int rdtsc_interception(struct kvm_vcpu *vcpu)
{
	return kvm_rdtsc_exit_to_user(vcpu, false);
}

/* RDTSCP is also intercepted to give a guest without it the fault it must get. */
static int rdtscp_interception(struct kvm_vcpu *vcpu)
{
	if (!vcpu->kvm->arch.rdtsc_exit ||
	    !guest_cpu_cap_has(vcpu, X86_FEATURE_RDTSCP))
		return kvm_handle_invalid_op(vcpu);

	return kvm_rdtsc_exit_to_user(vcpu, true);
}

static int (*const svm_exit_handlers[])(struct kvm_vcpu *vcpu) = {
"""),
    ])

    doc = root / "Documentation/virt/kvm/api.rst"
    if doc.exists():
        edit("Documentation/virt/kvm/api.rst", [
            ("""9. Known KVM API problems
""", """8.90 KVM_CAP_X86_RDTSC_EXIT
---------------------------

:Architectures: x86
:Target: VM
:Parameters: args[0] is 1 to turn the exits on, 0 to turn them off
:Returns: 0 on success, -EINVAL if args[0] is another value or if the VM has a vCPU

Not in mainline Linux: this is the detvm patch.

With this capability a guest's RDTSC and RDTSCP instructions exit to user space with
exit reason KVM_EXIT_X86_RDTSC::

		/* KVM_EXIT_X86_RDTSC */
		struct {
			__u64 tsc; /* user -> kernel: what the guest reads in EDX:EAX */
			__u32 aux; /* kernel <-> user: what RDTSCP puts in ECX */
			__u8 rdtscp; /* kernel -> user: 1 for RDTSCP, 0 for RDTSC */
			__u8 pad[3];
		} rdtsc;

User space writes the value of the counter to ``tsc``. For RDTSCP, KVM has put the
guest's IA32_TSC_AUX in ``aux``, and user space may leave it. The next KVM_RUN completes
the instruction with these values. A guest without RDTSCP in its CPUID gets #UD for
RDTSCP, as without the capability.

A guest can also read the counter as a register, MSR_IA32_TSC, and KVM answers that
read itself. User space that wants to supply every reading of the counter has to deny
the register with KVM_X86_SET_MSR_FILTER and answer the KVM_EXIT_X86_RDMSR exits.

9. Known KVM API problems
"""),
        ])


def step_exit():
    """KVM_CAP_X86_STEP_EXIT: a vCPU that ends KVM_RUN after one guest instruction."""
    edit("include/uapi/linux/kvm.h", [
        ("""#define KVM_EXIT_X86_RDTSC        0x64760001
""", """#define KVM_EXIT_X86_RDTSC        0x64760001
#define KVM_EXIT_X86_STEP         0x64760002
"""),
        ("""#define KVM_CAP_X86_RDTSC_EXIT 0x64760001
""", """#define KVM_CAP_X86_RDTSC_EXIT 0x64760001
/* Not in mainline Linux: the detvm patch. See KVM_EXIT_X86_STEP. */
#define KVM_CAP_X86_STEP_EXIT 0x64760002
"""),
    ])

    edit("arch/x86/include/asm/kvm_host.h", [
        ("""	bool pdptrs_from_userspace;
""", """	bool pdptrs_from_userspace;

	/* End KVM_RUN after one guest instruction: KVM_CAP_X86_STEP_EXIT. */
	bool step_exit;
"""),
    ])

    edit("arch/x86/kvm/x86.h", [
        ("""	/* notify VM exit supported? */
	bool has_notify_vmexit;
""", """	/* notify VM exit supported? */
	bool has_notify_vmexit;
	/* can a vCPU be stopped after one instruction? KVM_CAP_X86_STEP_EXIT */
	bool has_step_exit;
"""),
    ])

    edit("arch/x86/kvm/x86.c", [
        ("""	case KVM_CAP_X86_NOTIFY_VMEXIT:
		r = kvm_caps.has_notify_vmexit;
		break;
""", """	case KVM_CAP_X86_NOTIFY_VMEXIT:
		r = kvm_caps.has_notify_vmexit;
		break;
	case KVM_CAP_X86_STEP_EXIT:
		r = kvm_caps.has_step_exit;
		break;
"""),
        ("""	case KVM_CAP_ENFORCE_PV_FEATURE_CPUID:
		vcpu->arch.pv_cpuid.enforce = cap->args[0];
		return 0;
""", """	case KVM_CAP_ENFORCE_PV_FEATURE_CPUID:
		vcpu->arch.pv_cpuid.enforce = cap->args[0];
		return 0;
	case KVM_CAP_X86_STEP_EXIT:
		if (!kvm_caps.has_step_exit || cap->args[0] > 1)
			return -EINVAL;
		vcpu->arch.step_exit = cap->args[0];
		return 0;
"""),
    ])

    edit("arch/x86/kvm/vmx/vmx.c", [
        ("""	kvm_caps.has_notify_vmexit = cpu_has_notify_vmexit();
""", """	kvm_caps.has_notify_vmexit = cpu_has_notify_vmexit();
	kvm_caps.has_step_exit =
		!!(vmcs_config.cpu_based_exec_ctrl & CPU_BASED_MONITOR_TRAP_FLAG);
"""),
        ("""	if (vcpu->guest_debug & KVM_GUESTDBG_SINGLESTEP)
		vmx_set_interrupt_shadow(vcpu, 0);
""", """	if (vcpu->guest_debug & KVM_GUESTDBG_SINGLESTEP)
		vmx_set_interrupt_shadow(vcpu, 0);

	/*
	 * KVM_CAP_X86_STEP_EXIT: with the "monitor trap flag" control the CPU leaves the
	 * guest after one instruction, and changes nothing the guest can see. For a guest
	 * that is not a nested hypervisor's, this is the only place that sets the control,
	 * so it is also the place that clears it.
	 */
	if (!is_guest_mode(vcpu)) {
		if (unlikely(vcpu->arch.step_exit))
			exec_controls_setbit(vmx, CPU_BASED_MONITOR_TRAP_FLAG);
		else
			exec_controls_clearbit(vmx, CPU_BASED_MONITOR_TRAP_FLAG);
	}
"""),
        ("""static int handle_monitor_trap(struct kvm_vcpu *vcpu)
{
	return 1;
}
""", """static int handle_monitor_trap(struct kvm_vcpu *vcpu)
{
	/* KVM_CAP_X86_STEP_EXIT: the guest has executed its one instruction. */
	if (vcpu->arch.step_exit) {
		vcpu->run->exit_reason = KVM_EXIT_X86_STEP;
		return 0;
	}
	return 1;
}
"""),
    ])

    doc = root / "Documentation/virt/kvm/api.rst"
    if doc.exists():
        edit("Documentation/virt/kvm/api.rst", [
            ("""9. Known KVM API problems
""", """8.91 KVM_CAP_X86_STEP_EXIT
--------------------------

:Architectures: x86, on Intel CPUs with the "monitor trap flag" VM-execution control
:Target: vCPU
:Parameters: args[0] is 1 to turn stepping on, 0 to turn it off
:Returns: 0 on success, -EINVAL if args[0] is another value or the CPU cannot do it

Not in mainline Linux: this is the detvm patch.

KVM_CHECK_EXTENSION returns 1 where a vCPU can be stepped, and 0 elsewhere. AMD CPUs
have no such control, so it is 0 there.

While stepping is on for a vCPU, KVM_RUN returns with exit reason KVM_EXIT_X86_STEP as
soon as the guest has executed one instruction in guest mode. The exit has no data. It
is the CPU's own "monitor trap", and what counts as one instruction is the CPU's
definition:

 - an instruction that completes: the exit comes after it. For a REP string
   instruction it comes after one iteration, with RIP still on the instruction;
 - an instruction that faults, when the fault goes to the guest: the exit comes after
   the fault has been delivered, before the first instruction of the guest's handler;
 - an interrupt or exception that KVM_RUN injects: the exit comes after the delivery,
   before the first instruction of the handler;
 - an instruction that leaves the guest for a reason of its own (port I/O, CPUID, HLT,
   an access KVM emulates): that exit is handled as always, and there is no
   KVM_EXIT_X86_STEP for it. If KVM finishes the instruction in the kernel and enters
   the guest again within the same KVM_RUN, the guest goes on to its next instruction
   and KVM_EXIT_X86_STEP follows that one. If the exit goes to user space, KVM_RUN
   returns with its usual exit reason.

Unlike KVM_GUESTDBG_SINGLESTEP, stepping this way changes nothing the guest can see.
That one sets RFLAGS.TF in the guest, where PUSHF reads it and where it is saved in
the frame of every interrupt and exception taken while stepping, and it drops the
one-instruction interrupt shadow of STI and MOV SS. This one leaves RFLAGS, the
shadow and the debug registers alone.

9. Known KVM API problems
"""),
        ])


if change == "rdtsc":
    rdtsc_exit()
else:
    step_exit()
print("patched", root, "with", change)
