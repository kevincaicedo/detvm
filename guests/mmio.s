# mmio: write one byte just above the end of guest memory (1 MiB).
# No memory is there, so the write comes to the monitor. Bytes: MMIO in guest.rs.

        .code16
start:
        movw    $0xffff, %ax
        movw    %ax, %ds                        # data segment starts at 0xffff0
        movb    $0x5a, 0x10                     # 0xffff0 + 0x10 = 0x100000
        hlt                                     # never reached in M0
