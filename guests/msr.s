# msr: read a list of model-specific registers and say what each one gave: its value, or a
# fault. Then try two writes, and the instruction that reads a performance counter.
# Bytes: MSR in guest.rs.

        .code16
start:
        movw    $0x1000, %sp                    # a stack, growing down from below the code
        # The fault handlers, as in rand.s: 6 is "unknown instruction", 13 "not allowed".
        movw    $(0x1000 + fault - start), 6 * 4
        movw    $(0x1000 + fault - start), 13 * 4

        movw    $(0x1000 + list - start), %di   # di walks the list of register numbers
next:
        movl    (%di), %ecx                     # ecx = the register to read
        cmpl    $-1, %ecx
        je      writes                          # the list ends with ffffffff
        movw    $(0x1000 + read_text - start), %si
        call    puts
        movl    %ecx, %eax
        call    hex
        movw    $(0x1000 + after - start), %bp  # where to go on after a fault
        rdmsr                                   # edx:eax = the register
        pushl   %eax
        movw    $(0x1000 + equals_text - start), %si
        call    puts
        movl    %edx, %eax
        call    hex                             # the high half
        popl    %eax
        call    hex                             # the low half
        movb    $'\n', %al
        call    putc
after:
        addw    $4, %di
        jmp     next

writes:
        movl    $0x10, %ecx                     # the time-stamp counter
        call    write
        movl    $0x8b, %ecx                     # the microcode version
        call    write

        movw    $(0x1000 + rdpmc_text - start), %si
        call    puts
        movw    $(0x1000 + done - start), %bp
        xorl    %ecx, %ecx                      # performance counter 0
        rdpmc
        pushl   %eax
        movw    $(0x1000 + equals_text - start), %si
        call    puts
        popl    %eax
        call    hex
        movb    $'\n', %al
        call    putc
done:
        hlt

# Writes zero to register ecx and says whether the CPU took it.
write:
        movw    $(0x1000 + write_text - start), %si
        call    puts
        movl    %ecx, %eax
        call    hex
        popw    %bp                             # after a fault, go straight back to the caller
        xorl    %eax, %eax
        xorl    %edx, %edx
        wrmsr
        movw    $(0x1000 + ok_text - start), %si
        call    puts
        jmp     *%bp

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
list:
        .long   0x00000010                      # the time-stamp counter
        .long   0x00000017                      # which board the CPU is on
        .long   0x0000001b                      # where the local interrupt controller is
        .long   0x0000003a                      # feature control
        .long   0x0000008b                      # the microcode version
        .long   0x000000ce                      # platform information
        .long   0x000000e7                      # a counter that runs with real time
        .long   0x000000e8                      # a counter that runs with the real CPU speed
        .long   0x00000174                      # a system-call register the guest owns
        .long   0x00000198                      # the speed the CPU runs at now
        .long   0x0000019c                      # the temperature
        .long   0x000001a0                      # miscellaneous switches
        .long   0x00000277                      # page attributes, which the guest owns
        .long   0x4b564d01                      # the clock KVM offers its guests
        .long   0xc0000080                      # long-mode switches, which the guest owns
        .long   0xc0000100                      # the FS base, which the guest owns
        .long   0xc0000103                      # the number RDTSCP returns, which the guest owns
        .long   0xffffffff
read_text:
        .asciz  "msr "
equals_text:
        .asciz  " = "
write_text:
        .asciz  "wrmsr "
ok_text:
        .asciz  " ok\n"
fault_text:
        .asciz  " fault\n"
rdpmc_text:
        .asciz  "rdpmc"
