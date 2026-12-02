//! The seam between the monitor and whatever runs guest code.

/// The general registers of an x86-64 CPU. The names are the hardware's.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
}

impl Regs {
    /// Every register with its name, in a fixed order, for comparing and printing.
    #[must_use]
    pub fn named(&self) -> [(&'static str, u64); 18] {
        [
            ("rax", self.rax),
            ("rbx", self.rbx),
            ("rcx", self.rcx),
            ("rdx", self.rdx),
            ("rsi", self.rsi),
            ("rdi", self.rdi),
            ("rsp", self.rsp),
            ("rbp", self.rbp),
            ("r8", self.r8),
            ("r9", self.r9),
            ("r10", self.r10),
            ("r11", self.r11),
            ("r12", self.r12),
            ("r13", self.r13),
            ("r14", self.r14),
            ("r15", self.r15),
            ("rip", self.rip),
            ("rflags", self.rflags),
        ]
    }
}

/// Why guest code stopped and control came back to the monitor.
///
/// The slices point into memory shared with the virtual CPU. An exit must be handled before
/// the CPU runs again, and the borrow makes the compiler enforce that.
#[derive(Debug)]
pub enum Exit<'a> {
    /// The guest wrote to an I/O port. `data` holds one or more items of `size` bytes each:
    /// the host may hand over several items of a string instruction at once.
    PortOut {
        /// The port number.
        port: u16,
        /// Bytes per item: 1, 2 or 4.
        size: u8,
        /// What the guest wrote.
        data: &'a [u8],
    },
    /// The guest reads from an I/O port. The handler fills `data`, and the CPU hands those
    /// bytes to the guest when it runs again.
    PortIn {
        /// The port number.
        port: u16,
        /// Bytes per item: 1, 2 or 4.
        size: u8,
        /// Where the answer goes.
        data: &'a mut [u8],
    },
    /// The guest wrote to an address that no guest memory backs.
    MmioWrite {
        /// The guest physical address.
        addr: u64,
        /// What the guest wrote.
        data: &'a [u8],
    },
    /// The guest read from an address that no guest memory backs. The handler fills `data`.
    MmioRead {
        /// The guest physical address.
        addr: u64,
        /// Where the answer goes.
        data: &'a mut [u8],
    },
    /// The guest executed `hlt`: it has nothing to do until an interrupt arrives.
    Hlt,
    /// The guest faulted three times in a row. A real machine would reset.
    Shutdown,
    /// The CPU refused to enter guest mode. The state the monitor loaded is wrong.
    FailEntry {
        /// The hardware's reason code.
        hardware_reason: u64,
    },
    /// The host could not go on, for example because it met an instruction it cannot emulate.
    InternalError {
        /// The host's code for what went wrong.
        suberror: u32,
    },
    /// The guest has just become able to take an interrupt. The monitor asked for this exit
    /// because an interrupt was waiting while the guest had interrupts off.
    InterruptWindow,
    /// A signal interrupted the host thread. The guest did nothing wrong, and the moment
    /// depends on the host, so this exit must never change what the guest sees.
    Interrupted,
    /// An exit this monitor does not handle yet.
    Unhandled {
        /// The host's number for the exit.
        reason: u32,
    },
}

/// One virtual CPU.
pub trait Vcpu {
    /// What can go wrong on the host side while running the guest.
    type Error;

    /// Runs guest code until the next exit.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot run the CPU. A fault inside the guest is not an error: it
    /// arrives as an [`Exit`].
    fn run(&mut self) -> Result<Exit<'_>, Self::Error>;

    /// Reads the general registers.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot read the CPU's state.
    fn regs(&self) -> Result<Regs, Self::Error>;

    /// Whether the guest would take an interrupt injected now. False while the guest has
    /// interrupts off, for one instruction after it turns them on, and while an injected
    /// interrupt has not been delivered yet. The answer describes the state at the last exit.
    fn ready_for_interrupt(&self) -> bool;

    /// Whether the guest had interrupts enabled at the last exit (its `IF` flag).
    fn interrupts_enabled(&self) -> bool;

    /// Hands the guest an interrupt, as its interrupt controller would: the CPU takes it
    /// before the next instruction. Call it only when [`Vcpu::ready_for_interrupt`] is true.
    ///
    /// # Errors
    ///
    /// Fails when the host refuses the injection.
    fn inject_interrupt(&mut self, vector: u8) -> Result<(), Self::Error>;

    /// Asks for an [`Exit::InterruptWindow`] as soon as the guest can take an interrupt, or
    /// withdraws that request.
    fn request_interrupt_window(&mut self, wanted: bool);
}
