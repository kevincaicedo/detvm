"""Makes the detvm change to a copy of the KVM sources of one Linux release.

    make-patch.py <directory holding the kernel source, or just the files below>

The two patches in this directory were made with it: copy the six files it edits out of a
kernel source tree, twice, run this on one copy, and `diff -urN` the two. To carry the
change to another release, do the same there. Each edit names the lines it expects, and the
script stops at the first one it does not find, which is where that release differs.

The files: include/uapi/linux/kvm.h, arch/x86/include/asm/kvm_host.h, arch/x86/kvm/x86.c,
arch/x86/kvm/vmx/vmx.c, arch/x86/kvm/svm/svm.c, Documentation/virt/kvm/api.rst.

The output is kernel code, under the kernel's licence: GPL-2.0.
"""
import pathlib, sys, re

root = pathlib.Path(sys.argv[1])

def edit(path, pairs):
    p = root / path
    s = p.read_text()
    for old, new in pairs:
        if s.count(old) != 1:
            sys.exit(f"{path}: anchor found {s.count(old)} times: {old[:70]!r}")
        s = s.replace(old, new)
    p.write_text(s)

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
print("patched", root)
