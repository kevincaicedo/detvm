# cpuid: print what the CPU says about itself, one line for each leaf and sub-leaf:
#     leaf sub-leaf: eax ebx ecx edx
# Three ranges of leaves are walked: the basic ones from 0, the ones a hypervisor would answer
# from 0x40000000, and the extended ones from 0x80000000. Of each leaf, sub-leaf 0 is printed,
# and then every next one up to 4 for as long as it answers differently from the one before.
# Bytes: CPUID in guest.rs.

        .code16
start:
        movw    $0x1000, %sp                    # a stack, growing down from below the code
        xorl    %esi, %esi                      # esi = the leaf. The basic leaves start at 0
        call    range
        movl    $0x40000000, %esi               # where a hypervisor would introduce itself
        call    range
        movl    $0x80000000, %esi               # the extended leaves
        call    range
        hlt

# Prints the leaves from esi up to the highest one that leaf esi itself reports in eax, and
# never more than 64 of them.
range:
        movl    %esi, %eax
        xorl    %ecx, %ecx
        cpuid
        movl    %eax, %ebp                      # ebp = the last leaf of this range
        movl    %esi, %eax
        addl    $63, %eax
        cmpl    %eax, %ebp
        jbe     leaf
        movl    %eax, %ebp                      # an absurd answer is cut down to 64 leaves
leaf:
        xorw    %di, %di                        # di = the sub-leaf
subleaf:
        movl    %esi, %eax
        movzwl  %di, %ecx
        cpuid
        testw   %di, %di
        jz      print                           # sub-leaf 0 is always printed
        cmpl    %eax, 0x0f00                    # the same four answers as the sub-leaf before?
        jne     print
        cmpl    %ebx, 0x0f04
        jne     print
        cmpl    %ecx, 0x0f08
        jne     print
        cmpl    %edx, 0x0f0c
        je      next                            # yes: this leaf has nothing more to say
print:
        movl    %eax, 0x0f00                    # remember the answers, for that comparison
        movl    %ebx, 0x0f04
        movl    %ecx, 0x0f08
        movl    %edx, 0x0f0c
        movl    %esi, %eax
        call    hex                             # the leaf
        movb    $' ', %al
        call    putc
        movw    %di, %ax
        addb    $'0', %al                       # the sub-leaf, 0 to 4, as one digit
        call    putc
        movb    $':', %al
        call    putc
        movw    $0x0f00, %bx                    # bx walks the four remembered answers
register:
        movb    $' ', %al
        call    putc
        movl    (%bx), %eax
        call    hex
        addw    $4, %bx
        cmpw    $0x0f10, %bx
        jb      register
        movb    $'\n', %al
        call    putc
        incw    %di
        cmpw    $5, %di
        jb      subleaf                         # at most sub-leaves 0 to 4
next:
        incl    %esi
        cmpl    %ebp, %esi
        jbe     leaf
        ret

# Prints eax as eight hex digits.
hex:
        pushw   %cx
        movw    $8, %cx
digit:
        roll    $4, %eax                        # the top digit comes round to the bottom
        pushw   %ax
        andb    $0x0f, %al
        cmpb    $10, %al
        jb      decimal
        addb    $('a' - '0' - 10), %al
decimal:
        addb    $'0', %al
        call    putc
        popw    %ax
        loop    digit
        popw    %cx
        ret

# Sends the byte in al to the serial port. One exit to the monitor.
putc:
        pushw   %dx
        movw    $0x3f8, %dx
        outb    %al, %dx
        popw    %dx
        ret
