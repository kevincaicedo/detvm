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
    /// The registers as bytes, in the order of [`Regs::named`], each lowest byte first.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        self.named().iter().flat_map(|(_, value)| value.to_le_bytes()).collect()
    }

    /// The registers as a piece of state, each one a named field.
    #[must_use]
    pub fn to_part(&self) -> StatePart {
        let mut bytes = crate::StateBytes::new();
        for (name, value) in self.named() {
            bytes = bytes.name(name).u64(value);
        }
        bytes.part("general registers")
    }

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

/// One named piece of a machine's state, as bytes: the general registers, the timer chip,
/// and so on. Two machines in the same state give the same pieces.
///
/// State is kept in pieces so that a comparison can say which one differs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatePart {
    /// What this piece is, in words a person can read.
    pub name: &'static str,
    /// Its content. The layout is whatever the owner chose, as long as it is the same on
    /// every run.
    pub bytes: Vec<u8>,
    /// The names of the fields inside `bytes`: where each one starts, in order. A field
    /// runs to the start of the next. Empty when the owner named nothing. The names are for
    /// people, and take no part in the state hash.
    pub fields: Vec<(usize, String)>,
}

impl StatePart {
    /// A piece named `name` holding `bytes`, with no named fields. A piece with named fields
    /// is built with [`StateBytes`](crate::StateBytes).
    #[must_use]
    pub fn new(name: &'static str, bytes: Vec<u8>) -> Self {
        Self { name, bytes, fields: Vec::new() }
    }

    /// The names of the fields that are not the same in `other`, in order. Empty when the
    /// two pieces are equal, and also when this piece has no named fields.
    #[must_use]
    pub fn differing_fields(&self, other: &Self) -> Vec<String> {
        if self.fields.is_empty() {
            return Vec::new();
        }
        let mut names: Vec<String> = Vec::new();
        let mut note = |name: &str| {
            if names.last().map(String::as_str) != Some(name) {
                names.push(name.to_owned());
            }
        };
        // The field a byte belongs to is the last one that starts at or before it.
        let field_at = |offset: usize| {
            let next = self.fields.partition_point(|(start, _)| *start <= offset);
            next.checked_sub(1).map_or("the part with no name", |field| &self.fields[field].1)
        };
        let shared = self.bytes.len().min(other.bytes.len());
        for offset in (0..shared).filter(|&offset| self.bytes[offset] != other.bytes[offset]) {
            note(field_at(offset));
        }
        // One piece is longer: the difference is in the field where the shorter one ends.
        if self.bytes.len() != other.bytes.len() {
            note(field_at(shared.saturating_sub(1)));
        }
        names
    }
}

/// Where the monitor writes its answer to an access to a model-specific register.
///
/// Like the slices of a port access, it points into memory shared with the virtual CPU.
#[derive(Debug)]
pub struct MsrReply<'a> {
    value: &'a mut u64,
    fault: &'a mut u8,
}

impl<'a> MsrReply<'a> {
    /// A reply that writes a read's value to `value` and the "fault" mark to `fault`.
    pub fn new(value: &'a mut u64, fault: &'a mut u8) -> Self {
        Self { value, fault }
    }

    /// The read succeeds and gives `value`.
    pub fn value(&mut self, value: u64) {
        *self.value = value;
        *self.fault = 0;
    }

    /// The write is accepted.
    pub fn accept(&mut self) {
        *self.fault = 0;
    }

    /// The access fails. The guest gets a general-protection fault, as it would on a CPU
    /// that does not have the register.
    pub fn fault(&mut self) {
        *self.fault = 1;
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
    /// The guest reads a model-specific register that the host does not answer by itself.
    MsrRead {
        /// The register's number.
        index: u32,
        /// Where the answer goes.
        reply: MsrReply<'a>,
    },
    /// The guest writes a model-specific register that the host does not handle by itself.
    MsrWrite {
        /// The register's number.
        index: u32,
        /// What the guest wrote.
        value: u64,
        /// Where the answer goes.
        reply: MsrReply<'a>,
    },
    /// The guest reads its time-stamp counter with `rdtsc` or `rdtscp`. The handler writes
    /// the counter's value to `value`, and the CPU hands it to the guest when it runs again.
    ///
    /// Only a host that can stop these instructions gives this exit. On any other the guest
    /// reads the host's counter, and the monitor never hears of it.
    Tsc {
        /// Whether the instruction was `rdtscp`, which also reads the CPU's number. The host
        /// supplies that part.
        rdtscp: bool,
        /// Where the answer goes.
        value: &'a mut u64,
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
    /// The guest's work reached the count [`Vcpu::run`] was asked to stop at. This is no
    /// exit of the guest's: it did nothing to cause it, it stands between two of its own
    /// instructions, and it cannot tell that it was stopped. The work that comes with this
    /// is exactly the count that was asked for.
    WorkReached,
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

    /// Runs guest code until the next exit, or until the guest's work reaches `stop_at`,
    /// whichever comes first. Returns W, the work the guest has done since the CPU was
    /// created, and the exit.
    ///
    /// W is what a hardware counter counted while the CPU was in guest mode: instructions
    /// or conditional branches, whichever the CPU was set up to count. A CPU that counts
    /// nothing answers zero every time.
    ///
    /// **Stopping at a count.** With `stop_at` the run ends with [`Exit::WorkReached`] the
    /// moment W is that count: right after the instruction that brought it there, before
    /// the next one starts, whatever that next one is. That is one point of the guest's
    /// execution, the same in every run. Only a CPU for which [`Vcpu::stops_at_work`] is
    /// true does this. Any other ignores `stop_at`. Give a count greater than
    /// [`Vcpu::work`]: a CPU that already stands at the count reports it reached at once.
    ///
    /// **With [`Exit::Interrupted`] the number is the one of the exit before.** How far the
    /// guest had got when the host interrupted it is the host's timing, and must not reach
    /// the monitor.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot run the CPU, or cannot count, or let the guest get past
    /// `stop_at`. A fault inside the guest is not an error: it arrives as an [`Exit`].
    fn run(&mut self, stop_at: Option<u64>) -> Result<(u64, Exit<'_>), Self::Error>;

    /// W as the last [`Vcpu::run`] reported it. Zero before the first run.
    fn work(&self) -> u64;

    /// Whether [`Vcpu::run`] can stop the guest at a chosen W. A CPU that cannot runs the
    /// guest from exit to exit, and whatever is due in between waits for the next exit.
    fn stops_at_work(&self) -> bool {
        false
    }

    /// Reads the general registers, as the guest's last exit or stop left them.
    ///
    /// The run loop asks this between two runs, for the instruction pointer of a line in
    /// the trace. Like [`Vcpu::ready_for_interrupt`], it must not change while the guest
    /// does not run, whatever the host does to the CPU in between.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot read the CPU's state.
    fn regs(&self) -> Result<Regs, Self::Error>;

    /// Everything about the CPU that the guest can observe or that decides what it does
    /// next, in named pieces: the general registers first, then whatever else this CPU has.
    ///
    /// Call it between two runs. It must not change the CPU.
    ///
    /// # Errors
    ///
    /// Fails when the host cannot read the CPU's state.
    fn state(&self) -> Result<Vec<StatePart>, Self::Error>;

    /// Whether the guest would take an interrupt injected now. False while the guest has
    /// interrupts off, for one instruction after it turns them on, and while an injected
    /// interrupt has not been delivered yet. The answer describes the state at the last exit.
    ///
    /// It is also false while the CPU has a fault to deliver: the monitor answered the last
    /// exit, an access to a model-specific register, with a fault, and the CPU has not run
    /// since. The next run delivers that fault, and a CPU delivers one thing at a time. KVM
    /// drops an interrupt that is handed over together with a fault, and says nothing: the
    /// interrupt controller then waits for ever for a handler that never started. Milestone
    /// M2 met that as a guest whose timer stopped.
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
