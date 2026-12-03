# spin-incs: four counters and a jump, for ever. It never calls the monitor.
# After W instructions every register is known: see `detvm_core::spins`. Experiment E2 stops
# this guest at chosen counts and compares.
# The bytes are in crates/detvm-core/src/spins.rs. Check them with guests/check.sh.

        .code64
spin:
        incq    %rax
        incq    %rbx
        incq    %rcx
        incq    %rdx
        jmp     spin
