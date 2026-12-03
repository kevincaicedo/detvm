# spin-jumps: a conditional jump that is taken every second time, for ever.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        incq    %rax
        testb   $1, %al
        jz      even
        incq    %rbx                            # rax is odd
        jmp     spin
even:
        incq    %rcx
        jmp     spin
