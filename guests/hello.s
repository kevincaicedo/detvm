# hello: print a line on the serial port, one byte per exit, then halt.
# The bytes are in crates/detvm-core/src/guest.rs as HELLO. Check them with guests/check.sh.

        .code16
start:
        movw    $(0x1000 + text - start), %si   # address of the text once loaded at 0x1000
        movw    $0x3f8, %dx                     # the serial port
next:
        lodsb                                   # al = [si], then si += 1
        testb   %al, %al                        # a zero byte ends the text
        jz      done
        outb    %al, %dx                        # exit to the monitor: one byte to the port
        jmp     next
done:
        hlt                                     # exit to the monitor: nothing left to do
text:
        .asciz  "hello from the guest\n"
