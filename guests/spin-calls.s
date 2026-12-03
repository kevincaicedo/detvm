# spin-calls: a call and a return, for ever. Instructions that use the stack.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        call    step
        incq    %rax
        jmp     spin
step:
        incq    %rcx
        ret
