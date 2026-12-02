# tsc: read the time-stamp counter and send its low four bytes to the serial port.
# Real time leaks into the guest here, so two runs differ. Bytes: TSC in guest.rs.

        .code16
start:
        rdtsc                                   # edx:eax = ticks since the CPU started
        movw    $0x3f8, %dx                     # the serial port (the high half is dropped)
        movw    $4, %cx                         # four bytes to send
again:
        outb    %al, %dx                        # lowest byte first
        shrl    $8, %eax                        # next byte into al
        loop    again                           # cx -= 1, jump while it is not zero
        hlt
