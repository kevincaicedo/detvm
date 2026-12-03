# spin-nops: thirty instructions that do nothing, a counter and a jump, for ever. A CPU
# finishes several of these in one cycle, so this is the loop in which a counter's interrupt
# arrives the most instructions late.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        .rept   30
        nop
        .endr
        incq    %rax
        jmp     spin
