# hello64: the same line as hello, from 64-bit code.
# The monitor has already put the CPU in long mode. Bytes: HELLO64 in guest.rs.

        .code64
start:
        leaq    text(%rip), %rsi                # address of the text, relative to here
        movw    $0x3f8, %dx                     # the serial port
        movabsq $0x1122334455667788, %r15       # proof of 64-bit mode: checked after the run
next:
        lodsb                                   # al = [rsi], then rsi += 1
        testb   %al, %al                        # a zero byte ends the text
        jz      done
        outb    %al, %dx                        # exit to the monitor: one byte to the port
        jmp     next
done:
        hlt
text:
        .asciz  "hello from long mode\n"
