# rand: ask the CPU for hardware random numbers, and say what happened.
# On the fixed CPU both instructions are gone, so each one faults and the guest prints
# "fault". A CPU that still has them prints a number, different on every run.
# Bytes: RAND in guest.rs.

        .code16
start:
        movw    $0x1000, %sp                    # a stack, growing down from below the code
        # Real mode finds its fault handlers in a table at address 0: four bytes for each
        # fault number, the handler's offset and then its segment. The segment stays zero.
        movw    $(0x1000 + fault - start), 6 * 4    # 6: the CPU does not know the instruction
        movw    $(0x1000 + fault - start), 13 * 4   # 13: the instruction is not allowed

        movw    $(0x1000 + rdrand_text - start), %si
        call    puts
        movw    $(0x1000 + second - start), %bp     # where to go on after a fault
        rdrand  %eax
        call    hex
        movb    $'\n', %al
        call    putc
second:
        movw    $(0x1000 + rdseed_text - start), %si
        call    puts
        movw    $(0x1000 + done - start), %bp
        rdseed  %eax
        call    hex
        movb    $'\n', %al
        call    putc
done:
        hlt

# The CPU refused an instruction and jumped here.
fault:
        addw    $6, %sp                         # drop what it pushed: ip, cs and the flags
        movw    $(0x1000 + fault_text - start), %si
        call    puts
        jmp     *%bp

# Prints the text at si, up to its zero byte.
puts:
        lodsb
        testb   %al, %al
        jz      return
        call    putc
        jmp     puts
return:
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

data:
rdrand_text:
        .asciz  "rdrand: "
rdseed_text:
        .asciz  "rdseed: "
fault_text:
        .asciz  "fault\n"
