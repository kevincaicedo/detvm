//! What KVM itself counted about a virtual CPU: how often the guest was left, and why.
//!
//! The monitor sees only the exits KVM hands to it. Many more never reach it: a host
//! interrupt arrives while the guest runs, a page of guest memory is not there yet, the guest
//! executes `cpuid`. KVM deals with each and goes straight back into the guest. Those exits
//! happen at moments the host chooses, so they are exactly what a count of guest work must
//! not be disturbed by. Experiment E1 reads these numbers to know how many there were.
//!
//! They are for looking at. Nothing a guest sees may depend on them.

use std::io;
use std::os::fd::{AsRawFd, OwnedFd};

use crate::linux::Error;
use crate::sys;

/// How often a virtual CPU left guest mode, by cause. Every number counts from the CPU's
/// creation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostExits {
    /// Every exit from guest mode, whoever caused it and whoever handled it.
    pub all: u64,
    /// The guest read or wrote an I/O port.
    pub ports: u64,
    /// The guest halted.
    pub halts: u64,
    /// An interrupt for the host arrived while the guest ran.
    pub interrupts: u64,
    /// The guest touched memory that the host had not mapped for it yet, or had taken away.
    pub page_faults: u64,
    /// A signal for the monitor's thread arrived, and `KVM_RUN` returned to deliver it.
    pub signals: u64,
    /// The host's scheduler took the CPU away from the guest's thread.
    pub preemptions: u64,
    /// KVM finished an instruction for the guest by decoding it in software.
    pub emulated: u64,
}

impl HostExits {
    /// What happened between `earlier` and now.
    #[must_use]
    pub fn since(&self, earlier: &Self) -> Self {
        Self {
            all: self.all - earlier.all,
            ports: self.ports - earlier.ports,
            halts: self.halts - earlier.halts,
            interrupts: self.interrupts - earlier.interrupts,
            page_faults: self.page_faults - earlier.page_faults,
            signals: self.signals - earlier.signals,
            preemptions: self.preemptions - earlier.preemptions,
            emulated: self.emulated - earlier.emulated,
        }
    }

    /// The exits that are in none of the named causes. Among them: an interrupt that cannot
    /// be held off (what a hardware counter raises when it overflows), `cpuid`, and
    /// accesses to registers that KVM answers itself.
    #[must_use]
    pub fn others(&self) -> u64 {
        self.all.saturating_sub(self.ports + self.halts + self.interrupts + self.page_faults)
    }
}

/// An open statistics file of one virtual CPU.
#[derive(Debug)]
pub struct VcpuStats {
    fd: OwnedFd,
    /// Where the data starts in the file.
    data_offset: u64,
    /// How long the data is, in bytes.
    data_len: usize,
    /// Where each number of [`HostExits`] is in the data, in the order of [`NAMES`].
    offsets: [usize; NAMES.len()],
}

/// KVM's names for the numbers of [`HostExits`], in the order of its fields.
const NAMES: [&str; 8] = [
    "exits",
    "io_exits",
    "halt_exits",
    "irq_exits",
    "pf_taken",
    "signal_exits",
    "preemption_reported",
    "insn_emulation",
];

/// Reads exactly `buf.len()` bytes at `offset`.
fn read_at(fd: &OwnedFd, buf: &mut [u8], offset: u64) -> Result<(), Error> {
    let offset = libc::off_t::try_from(offset)
        .map_err(|_| Error::BadRunPage("a statistics file larger than a file can be"))?;
    // SAFETY: the kernel writes at most `buf.len()` bytes into `buf`, which is a live,
    // exclusive buffer of that length.
    let len = unsafe { libc::pread(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), offset) };
    match usize::try_from(len) {
        Err(_) => {
            Err(Error::Os { call: "pread the statistics", source: io::Error::last_os_error() })
        }
        Ok(len) if len == buf.len() => Ok(()),
        Ok(_) => Err(Error::BadRunPage("the statistics file is shorter than its header says")),
    }
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

impl VcpuStats {
    /// Reads the file's header and table of contents.
    pub(crate) fn open(fd: OwnedFd) -> Result<Self, Error> {
        let mut header = [0u8; size_of::<sys::kvm_stats_header>()];
        read_at(&fd, &mut header, 0)?;
        // The fields of `kvm_stats_header`, in order: flags, name_size, num_desc, id_offset,
        // desc_offset, data_offset.
        let name_size = u32_at(&header, 4) as usize;
        let count = u32_at(&header, 8) as usize;
        let desc_offset = u64::from(u32_at(&header, 16));
        let data_offset = u64::from(u32_at(&header, 20));

        let desc_len = size_of::<sys::kvm_stats_desc>() + name_size;
        if count > 4096 || name_size > 256 {
            return Err(Error::BadRunPage("a statistics file with an impossible header"));
        }
        let mut table = vec![0u8; count * desc_len];
        read_at(&fd, &mut table, desc_offset)?;

        let mut offsets = [usize::MAX; NAMES.len()];
        let mut data_len = 0;
        for desc in table.chunks_exact(desc_len) {
            // The fields of `kvm_stats_desc`: flags, exponent (2 bytes), size (2 bytes),
            // offset, bucket_size. Then the name, ending in a zero byte.
            let size = usize::from(u16::from_le_bytes([desc[6], desc[7]]));
            let offset = u32_at(desc, 8) as usize;
            data_len = data_len.max(offset + 8 * size);
            let name = &desc[size_of::<sys::kvm_stats_desc>()..];
            let name = &name[..name.iter().position(|byte| *byte == 0).unwrap_or(name.len())];
            if let Some(wanted) = NAMES.iter().position(|wanted| wanted.as_bytes() == name) {
                offsets[wanted] = offset;
            }
        }
        if offsets.contains(&usize::MAX) {
            return Err(Error::Missing("report every statistic detvm reads"));
        }
        Ok(Self { fd, data_offset, data_len, offsets })
    }

    /// The numbers as they stand now.
    ///
    /// # Errors
    ///
    /// Fails when the kernel refuses the read.
    pub fn read(&self) -> Result<HostExits, Error> {
        let mut data = vec![0u8; self.data_len];
        read_at(&self.fd, &mut data, self.data_offset)?;
        let number = |index: usize| {
            let at = self.offsets[index];
            u64::from_le_bytes(data[at..at + 8].try_into().unwrap_or([0; 8]))
        };
        Ok(HostExits {
            all: number(0),
            ports: number(1),
            halts: number(2),
            interrupts: number(3),
            page_faults: number(4),
            signals: number(5),
            preemptions: number(6),
            emulated: number(7),
        })
    }
}
