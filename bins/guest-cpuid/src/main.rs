//! A program for the inside of a guest: it prints what the `CPUID` instruction answers.
//!
//! The flat guest `cpuid` does the same with no kernel under it. This one runs as an ordinary
//! Linux program, after the kernel has set the CPU up, and prints the same lines in the same
//! order. Comparing the two shows which answers follow the guest's own registers: the kernel
//! switches `XSAVE` on, and `CPUID` then says so.
//!
//! `guest/initramfs/build.sh` builds it for the guest and puts it in the initramfs as
//! `/bin/cpuid`.

#![forbid(unsafe_code)]

#[cfg(target_arch = "x86_64")]
fn main() {
    use std::io::Write;

    let dump = detvm_core::guest::cpuid_dump(|function, index| {
        let answer = core::arch::x86_64::__cpuid_count(function, index);
        [answer.eax, answer.ebx, answer.ecx, answer.edx]
    });
    // A console that is gone is no reason to panic on the way out.
    let _ = std::io::stdout().write_all(dump.as_bytes());
}

#[cfg(not(target_arch = "x86_64"))]
fn main() {
    eprintln!("cpuid: this program is for x86-64 guests");
    std::process::exit(2);
}
