# spin-pairs: a compare and a conditional jump that is never taken, then two instructions
# that do nothing, eight times, a counter and a jump, for ever. The CPU joins each compare
# with its jump into one operation, so this is the code of which it finishes the most
# instructions in a cycle, and the loop in which a counter's interrupt arrives the most
# instructions late.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        .rept   8
        cmpq    %rcx, %rbx
        jne     1f
1:      nop
        nop
        .endr
        incq    %rax
        jmp     spin
