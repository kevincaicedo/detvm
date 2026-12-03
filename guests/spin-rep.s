# spin-rep: one instruction that takes 64 rounds, for ever. A string instruction with a
# repeat prefix can be interrupted between two rounds and is counted once, when it is done.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        movl    $0x200000, %edi                 # the buffer, at 2 MiB
        movl    $64, %ecx                       # how many bytes
        rep stosb                               # fill: one instruction, 64 rounds
        incq    %rbx
        jmp     spin
