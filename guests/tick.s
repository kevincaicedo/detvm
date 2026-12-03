# tick: a loop with no call to the monitor in it, and a timer that interrupts it.
#
# The guest sets up the interrupt controller and the timer of a PC, switches interrupts on,
# and counts in a loop for ever. About every millisecond of its own time the timer
# interrupts it. The handler prints where the tick found the loop: the address of the next
# instruction, and the count. After eight ticks the guest halts.
#
# Before milestone M5 this guest hung: its clock moved only when it called the monitor, and
# the loop never does. Now the monitor stops it at the instruction the tick is due at, the
# same one in every run, so every run prints the same eight lines.
#
# It needs the devices of a PC, which `detvm run` gives it.
# The bytes are in crates/detvm-core/src/guest.rs as TICK. Check them with guests/check.sh.

        .code16
start:
        cli
        movw    $0x1000, %sp                    # a stack, below the code
        movw    $(0x1000 + handler - start), 0x20  # interrupt 8 is line 0 of the controller
        movw    $0, 0x22
        movb    $0x11, %al                      # the controller: start its set-up
        outb    %al, $0x20
        movb    $0x08, %al                      #   its lines are interrupts 8 to 15
        outb    %al, $0x21
        movb    $0x04, %al                      #   the second chip is on line 2
        outb    %al, $0x21
        movb    $0x01, %al                      #   the mode of a PC
        outb    %al, $0x21
        movb    $0xfe, %al                      #   listen to line 0 only: the timer
        outb    %al, $0x21
        movb    $0x34, %al                      # the timer: counter 0, a tick every N counts
        outb    %al, $0x43
        movb    $0xa9, %al                      #   N = 1193 = 0x04a9: about a millisecond
        outb    %al, $0x40
        movb    $0x04, %al
        outb    %al, $0x40
        xorl    %ebx, %ebx                      # the count
        xorw    %bp, %bp                        # ticks seen
        sti
spin:
        incl    %ebx
        jmp     spin

handler:                                        # interrupts are off in here
        movw    %sp, %si
        movzwl  (%si), %eax                     # where the loop was: the CPU pushed it
        call    hex
        movb    $0x20, %al
        call    putc
        movl    %ebx, %eax                      # how far it had counted
        call    hex
        movb    $0x0a, %al
        call    putc
        movb    $0x20, %al                      # tell the controller the interrupt is done
        outb    %al, $0x20
        incw    %bp
        cmpw    $8, %bp
        jae     done
        iret
done:
        hlt

hex:                                            # print eax as eight hex digits
        pushw   %cx
        movw    $8, %cx
digit:
        roll    $4, %eax
        pushw   %ax
        andb    $0x0f, %al
        cmpb    $10, %al
        jb      decimal
        addb    $0x27, %al
decimal:
        addb    $0x30, %al
        call    putc
        popw    %ax
        loop    digit
        popw    %cx
        ret

putc:
        pushw   %dx
        movw    $0x3f8, %dx
        outb    %al, %dx
        popw    %dx
        ret
