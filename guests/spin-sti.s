# spin-sti: interrupts on and off again, for ever. The instruction after `sti` runs with
# interrupts still held off: the CPU's "interrupt shadow". Nothing interrupts this guest.
# It has no interrupt table.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        sti
        incq    %rax
        cli
        incq    %rbx
        jmp     spin
