# count: the guest of experiment E1. It does the same work round after round and calls the
# monitor after each, so the monitor can ask its hardware counter the same question many
# times: how much work was that? Bytes: COUNT in guest.rs.
#
# A round has three parts, and each is there to give the counter a different chance to go
# wrong:
#
#   compute  a loop around a branch that goes a way nobody can predict, so the CPU guesses
#            wrong half the time and throws away work it had started
#   strings  two instructions that each take as long as their length says: an interruption
#            from the host lands in the middle of one, and the CPU picks it up again later
#   memory   one write to each of a row of pages: the first write to a page that the host
#            has not handed out yet ends in the host, and is then done again
#
# Both ways through the branch are the same number of instructions long, so every round is
# the same amount of work whichever way the branches went:
#
#   instructions      13 + 15 x spins + 4 if length > 0 + (2 + 4 x pages) if pages > 0
#   branches           4 +  2 x spins + pages          (one fewer in the first round)
#
# The instruction that calls the monitor is not in either number, and neither is the last
# `hlt`: the host finishes those, and the counter runs in the guest only.

        .code64
start:
        leaq    params(%rip), %rbp              # the four numbers after the code
        movabsq $0x9E3779B97F4A7C15, %rax       # the state of a random-number generator
        xorl    %r9d, %r9d                      # rounds done
round:
        movq    8(%rbp), %rcx                   # spins
        testq   %rcx, %rcx
        jz      strings
spin:
        movq    %rax, %rdx                      # one step of the generator (xorshift)
        shlq    $13, %rdx
        xorq    %rdx, %rax
        movq    %rax, %rdx
        shrq    $7, %rdx
        xorq    %rdx, %rax
        movq    %rax, %rdx
        shlq    $17, %rdx
        xorq    %rdx, %rax
        testb   $1, %al                         # its lowest bit decides the branch
        jz      even
        addq    %rax, %r10
        jmp     joined
even:
        subq    %rax, %r10
        nop                                     # so that both ways are three instructions
joined:
        decq    %rcx
        jnz     spin
strings:
        movl    $0x200000, %edi                 # the buffer, at 2 MiB
        movq    16(%rbp), %rcx                  # length
        testq   %rcx, %rcx
        jz      memory
        rep stosb                               # fill: one instruction, `length` bytes
        movq    16(%rbp), %rcx
        movl    $0x200000, %esi
        rep movsb                               # copy it to right behind itself: one more
memory:
        movq    24(%rbp), %rcx                  # pages
        testq   %rcx, %rcx
        jz      call
        addq    $4095, %rdi                     # the first whole page after the buffers
        andq    $-4096, %rdi
touch:
        movb    %al, (%rdi)
        addq    $4096, %rdi
        decq    %rcx
        jnz     touch
call:
        outb    %al, $0x80                      # exit to the monitor: one round is done
        incq    %r9
        cmpq    (%rbp), %r9                     # zero rounds means: for ever
        jne     round
        hlt
params:
        .quad   8                               # rounds
        .quad   1000                            # spins
        .quad   65536                           # length of the buffer, in bytes
        .quad   64                              # pages
