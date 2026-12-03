# spin-div: a division, for ever. A slow instruction: the CPU finishes few per cycle.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        movl    $1000003, %eax
        xorl    %edx, %edx
        movl    $7, %esi
        divl    %esi                            # eax = 142857, edx = 4
        incq    %rbx
        jmp     spin
