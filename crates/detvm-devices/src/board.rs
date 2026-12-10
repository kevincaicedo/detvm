//! The board: the devices of a small PC, wired together.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use detvm_core::faults::What;
use detvm_core::{
    Board, ClockOrder, EventId, EventQueue, Fault, Journal, Log, Memory, PortIo, Seed, StateBytes,
    StatePart, msr,
};
use detvm_net::Switch;

use crate::disk::Disk;
use crate::dst::{self, Dst};
use crate::pic::Pic;
use crate::pit::Pit;
use crate::rtc::Rtc;
use crate::serial::Serial;
use crate::virtio::block::Block;
use crate::virtio::entropy::Entropy;
use crate::virtio::net::Card;
use crate::virtio::{self, Transport, Wrote};

/// The first serial port's eight registers.
const SERIAL_PORTS: std::ops::RangeInclusive<u16> = 0x3f8..=0x3ff;
/// The serial port's interrupt line.
const SERIAL_IRQ: u8 = 4;
/// The timer's interrupt line.
const TIMER_IRQ: u8 = 0;
/// The keyboard controller's command port. A PC's reset line hangs off this chip, so this is
/// where a kernel asks for a reboot.
const KEYBOARD_COMMAND: u16 = 0x64;
/// The keyboard controller's data port.
const KEYBOARD_DATA: u16 = 0x60;
/// The command that pulses the reset line.
const PULSE_RESET: u8 = 0xfe;
/// A port that firmware uses for progress codes. Kernels write to it to waste a little time.
const DELAY_PORT: u16 = 0x80;
/// Where a CPU with a local interrupt controller (APIC) keeps that controller's registers.
const LOCAL_APIC: std::ops::RangeInclusive<u64> = 0xfee0_0000..=0xfee0_0fff;
/// Where a board with the newer board-level interrupt controller (I/O APIC) keeps it.
const IO_APIC: std::ops::RangeInclusive<u64> = 0xfec0_0000..=0xfec0_0fff;
/// How many addresses that nothing answers are remembered. A guest can walk through any
/// number of them, and the list is for a person to read.
const UNANSWERED_ADDRESSES_KEPT: usize = 64;

/// How far ahead a board with a planted packet relay looks for the frames it gave away,
/// in nanoseconds of the guest's time. See [`PcBoard::plant_packet_relay`].
const RELAY_POLL_NS: u64 = 10_000;

/// The names of the pieces of state the disks, the cards and the entropy device give, by
/// their number. A piece's name is fixed text, so there is one for each device a board can
/// have.
const DISK_NAMES: [&str; virtio::MAX_DEVICES] =
    ["disk 0", "disk 1", "disk 2", "disk 3", "disk 4", "disk 5", "disk 6", "disk 7"];
const CARD_NAMES: [&str; virtio::MAX_DEVICES] = [
    "network card 0",
    "network card 1",
    "network card 2",
    "network card 3",
    "network card 4",
    "network card 5",
    "network card 6",
    "network card 7",
];

/// The devices a board gets beyond the ones every PC has: disks, network cards plugged
/// into one switch, a source of entropy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Devices {
    /// The seed of everything the guest takes for random: the entropy device's bytes, and
    /// the numbers its programs ask the monitor for.
    pub seed: Seed,
    /// The seed of everything that takes time: how long each disk request takes, how long
    /// each frame is on its way.
    pub timing: Seed,
    /// The disks, in the order the guest finds them (`vda`, `vdb`, ...).
    pub disks: Vec<Disk>,
    /// How many network cards (`eth0`, `eth1`, ...). All are on one switch.
    pub cards: usize,
    /// Whether there is an entropy device.
    pub entropy: bool,
}

impl Devices {
    /// No device at all, and `seed` for what the guest asks the monitor for.
    #[must_use]
    pub fn none(seed: Seed) -> Self {
        Self { seed, timing: seed, disks: Vec::new(), cards: 0, entropy: false }
    }

    /// How many virtio devices that makes.
    #[must_use]
    pub fn count(&self) -> usize {
        self.disks.len() + self.cards + usize::from(self.entropy)
    }

    /// The words for the kernel's command line that say where the devices are: see
    /// [`virtio::kernel_words`]. Empty when there are none.
    #[must_use]
    pub fn kernel_words(&self) -> String {
        virtio::kernel_words(self.count())
    }
}

/// The name of the board's journal of faults: each fault as it begins and ends, and what
/// a power cut did to each disk.
pub const BROKE: &str = "what the monitor broke";

/// One virtio device of a board.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Device {
    /// A disk. In a box, because it is several times the size of the others: it holds
    /// the answers on their way and what a power cut may still lose.
    Disk(Box<Block>),
    /// A card, and the port of the switch it is plugged into.
    Card(Card, usize),
    Entropy(Entropy),
}

impl Device {
    fn transport(&self) -> &Transport {
        match self {
            Self::Disk(block) => &block.transport,
            Self::Card(card, _) => &card.transport,
            Self::Entropy(entropy) => &entropy.transport,
        }
    }

    fn transport_mut(&mut self) -> &mut Transport {
        match self {
            Self::Disk(block) => &mut block.transport,
            Self::Card(card, _) => &mut card.transport,
            Self::Entropy(entropy) => &mut entropy.transport,
        }
    }

    /// The device's own configuration, from `offset` on.
    fn config(&self, offset: u64, data: &mut [u8]) {
        match self {
            Self::Disk(block) => block.config(offset, data),
            Self::Card(card, _) => card.config(offset, data),
            Self::Entropy(_) => data.fill(0),
        }
    }

    fn reset(&mut self) {
        match self {
            Self::Disk(block) => block.reset(),
            Self::Card(card, _) => card.reset(),
            Self::Entropy(entropy) => entropy.reset(),
        }
    }
}

/// What a board keeps of the faults planted in it (milestone M9): the list, what is still
/// to be done about those whose time has come, and a journal of what was broken.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Faults {
    /// Every fault that was planted, in the order they were. An event of the board names
    /// one by its place here.
    planted: Vec<Fault>,
    /// For how long the power stays off, when it has gone and the machine has not been
    /// made a cold one yet.
    power_off_ns: Option<u64>,
    /// How many times the machine has lost its power.
    power_cuts: u64,
    /// What faults want done to the clock, which the run loop has not asked for yet.
    clock_orders: VecDeque<ClockOrder>,
    /// How far faults have moved the clock on at a stroke, in all.
    jumped_ns: u64,
    /// What was broken and when, one line each. It grows with the run, so it is a list
    /// whose copies share their lines.
    journal: Log<String>,
}

/// A way for frames to leave the board and come back that is not the board's own event
/// queue: the hook of a planted leak. See [`PcBoard::plant_packet_relay`].
pub trait PacketRelay {
    /// The board gives frame `id` away.
    fn hand_over(&mut self, id: u64);
    /// The frames that have come back since the last call, in the order they came.
    fn handed_back(&mut self) -> Vec<u64>;
}

/// A PC with a serial console, an interrupt controller, a timer and a clock, and since
/// milestone M6 a channel to the monitor and whatever virtio devices it was built with:
/// disks, network cards on a switch, a source of entropy. No screen, no keyboard, no bus to
/// find more devices on.
pub struct PcBoard {
    /// The interrupt controller.
    pub pic: Pic,
    /// The timer.
    pub pit: Pit,
    /// The console.
    pub serial: Serial,
    /// The date.
    pub rtc: Rtc,
    /// The guest's channel to the monitor: the DST port.
    pub dst: Dst,
    now_ns: u64,
    /// Everything the board has coming at a known time: the timer's next tick, the answers
    /// of the disks, the frames on their way through the switch.
    events: EventQueue<BoardEvent>,
    /// The tick that is waiting in the queue, when the timer has one coming.
    tick: Option<EventId>,
    reset: bool,
    /// Guest memory, which a virtio device reads its requests from and writes its answers
    /// to. A board without devices has none.
    memory: Option<Rc<dyn Memory>>,
    /// The virtio devices, in the order of their pages of registers.
    devices: Vec<Device>,
    /// The switch every card is plugged into.
    switch: Switch,
    /// The device each port of the switch leads to.
    card_devices: Vec<usize>,
    /// A planted leak: nanoseconds to add to each disk request, from outside the run.
    disk_delay: Option<Box<dyn FnMut() -> u64>>,
    /// A planted leak: frames travel through this and not through the event queue.
    relay: Option<Box<dyn PacketRelay>>,
    /// How many frames the relay holds.
    relayed: usize,
    /// The faults planted in this run.
    faults: Faults,
    unanswered: BTreeSet<u16>,
    unanswered_addresses: BTreeSet<u64>,
    msr_accesses: BTreeMap<MsrAccess, u64>,
}

impl Default for PcBoard {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything a board is at one moment, as plain data: what a snapshot holds of it.
///
/// Every device, with its registers, its queues and what it has in flight. The event
/// queue: the tick, the disk answers and the frames that are still to come, each with its
/// time. The generators, at the place they have got to. The console and the journals, as
/// far as they have been written. What the guest looked for and did not find.
///
/// It leaves out what is not the board's own: the handle to guest memory, which belongs to
/// the VM, and the hooks of planted leaks. So a state can be put into another board, on
/// another thread, over another memory: that is a branch.
///
/// Making one costs a copy of all of that, except for the disks' content: see
/// [`crate::disk`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoardState {
    pic: Pic,
    pit: Pit,
    serial: Serial,
    rtc: Rtc,
    dst: Dst,
    now_ns: u64,
    events: EventQueue<BoardEvent>,
    tick: Option<EventId>,
    reset: bool,
    devices: Vec<Device>,
    switch: Switch,
    card_devices: Vec<usize>,
    relayed: usize,
    faults: Faults,
    unanswered: BTreeSet<u16>,
    unanswered_addresses: BTreeSet<u64>,
    msr_accesses: BTreeMap<MsrAccess, u64>,
}

/// Adds `faults` to a board's list and to its queue: each begins at its time, and one
/// that lasts ends that much later. A time that has passed is due at once.
fn plant(planted: &mut Vec<Fault>, events: &mut EventQueue<BoardEvent>, faults: &[Fault]) {
    for fault in faults {
        let index = planted.len();
        events.schedule(fault.at_ns, BoardEvent::FaultBegins { index });
        if let Some(for_ns) = fault.what.for_ns() {
            let ends_ns = fault.at_ns.saturating_add(for_ns);
            events.schedule(ends_ns, BoardEvent::FaultEnds { index });
        }
        planted.push(fault.clone());
    }
}

impl BoardState {
    /// The board's clock when the state was saved, in nanoseconds.
    #[must_use]
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// The same state with other seeds from here on: `seed` for what the guest takes for
    /// random, `timing` for how long disk requests and frames take. Every generator starts
    /// the row of its new seed at the beginning. What was already drawn stays as it is: an
    /// answer that is on its way arrives when it was going to.
    ///
    /// This is how a branch goes its own way from a snapshot.
    #[must_use]
    pub fn reseeded(mut self, seed: Seed, timing: Seed) -> Self {
        self.dst.reseed(seed);
        for device in &mut self.devices {
            match device {
                Device::Disk(block) => block.reseed(timing),
                Device::Card(..) => {}
                Device::Entropy(entropy) => entropy.reseed(seed),
            }
        }
        self.switch.reseed(timing);
        self
    }

    /// The same state with `faults` planted in it, next to whatever it had planted
    /// already: see [`PcBoard::plant`]. A branch gets the faults of its own run this way.
    #[must_use]
    pub fn planted(mut self, faults: &[Fault]) -> Self {
        plant(&mut self.faults.planted, &mut self.events, faults);
        self
    }

    /// The state without one of its pieces: the timer chip is as `board` has it now. A
    /// planted leak. A board this is put back into keeps its timer, as if a snapshot had
    /// forgotten that the timer has a counter.
    #[must_use]
    pub fn without_timer(mut self, board: &PcBoard) -> Self {
        self.pit = board.pit.clone();
        self
    }
}

impl std::fmt::Debug for PcBoard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PcBoard")
            .field("now_ns", &self.now_ns)
            .field("events", &self.events)
            .field("devices", &self.devices.len())
            .finish_non_exhaustive()
    }
}

/// One kind of access to a model-specific register that reached the monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MsrAccess {
    /// The register's number.
    pub index: u32,
    /// Whether the guest was writing.
    pub write: bool,
    /// Whether the access went through. A read goes through when it gets a value, a write
    /// when it is accepted. The other outcome is a fault in the guest.
    pub ok: bool,
}

/// Something the board has scheduled for a moment of virtual time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoardEvent {
    /// Counter 0 of the timer chip expires and asks for interrupt line 0.
    TimerTick,
    /// A disk's answer to one request reaches the guest.
    DiskAnswer {
        /// The device.
        device: usize,
        /// The request's number among that disk's.
        serial: u64,
    },
    /// A frame comes out of the switch.
    FrameArrives {
        /// The frame's number in the switch.
        id: u64,
    },
    /// A planted fault's time has come.
    FaultBegins {
        /// The fault's place in the board's list.
        index: usize,
    },
    /// A planted fault that lasts is over.
    FaultEnds {
        /// The fault's place in the board's list.
        index: usize,
    },
}

impl BoardEvent {
    /// The event for the state hash: its kind, and the number that tells it from others
    /// of its kind.
    fn describe(&self) -> (&'static str, u64) {
        match *self {
            Self::TimerTick => ("timer tick", 0),
            Self::DiskAnswer { device, serial } => {
                ("disk answer", ((device as u64) << 48) | serial)
            }
            Self::FrameArrives { id } => ("frame arrives", id),
            Self::FaultBegins { index } => ("fault begins", index as u64),
            Self::FaultEnds { index } => ("fault ends", index as u64),
        }
    }
}

impl PcBoard {
    /// A board in its power-on state, with no virtio device. Its channel to the monitor
    /// gives the random numbers of seed 0.
    #[must_use]
    pub fn new() -> Self {
        Self::build(None, Devices::none(Seed(0)))
    }

    /// A board in its power-on state with `devices`, which find their requests in
    /// `memory`: the guest's.
    ///
    /// The devices come in a fixed order, which is the order of their pages of registers
    /// and of their interrupt lines: the disks, then the cards, then the entropy device.
    /// A board holds at most [`virtio::MAX_DEVICES`]. What is asked for beyond that is left
    /// out: check [`Devices::count`] first.
    #[must_use]
    pub fn with_devices(memory: Rc<dyn Memory>, devices: Devices) -> Self {
        Self::build(Some(memory), devices)
    }

    fn build(memory: Option<Rc<dyn Memory>>, wanted: Devices) -> Self {
        let mut devices = Vec::new();
        let mut card_devices = Vec::new();
        for (index, disk) in wanted.disks.into_iter().enumerate() {
            devices.push(Device::Disk(Box::new(Block::new(index, disk, wanted.timing))));
        }
        for port in 0..wanted.cards {
            card_devices.push(devices.len());
            devices.push(Device::Card(Card::new(port), port));
        }
        if wanted.entropy {
            devices.push(Device::Entropy(Entropy::new(wanted.seed)));
        }
        devices.truncate(virtio::MAX_DEVICES);
        card_devices.retain(|device| *device < virtio::MAX_DEVICES);
        Self {
            pic: Pic::default(),
            pit: Pit::default(),
            serial: Serial::default(),
            rtc: Rtc::default(),
            dst: Dst::new(wanted.seed),
            now_ns: 0,
            events: EventQueue::new(),
            tick: None,
            reset: false,
            memory,
            devices,
            switch: Switch::new(card_devices.len(), wanted.timing),
            card_devices,
            disk_delay: None,
            relay: None,
            relayed: 0,
            faults: Faults::default(),
            unanswered: BTreeSet::new(),
            unanswered_addresses: BTreeSet::new(),
            msr_accesses: BTreeMap::new(),
        }
    }

    /// Everything the board is now, for a snapshot.
    #[must_use]
    pub fn save(&self) -> BoardState {
        BoardState {
            pic: self.pic.clone(),
            pit: self.pit.clone(),
            serial: self.serial.clone(),
            rtc: self.rtc,
            dst: self.dst.clone(),
            now_ns: self.now_ns,
            events: self.events.clone(),
            tick: self.tick,
            reset: self.reset,
            devices: self.devices.clone(),
            switch: self.switch.clone(),
            card_devices: self.card_devices.clone(),
            relayed: self.relayed,
            faults: self.faults.clone(),
            unanswered: self.unanswered.clone(),
            unanswered_addresses: self.unanswered_addresses.clone(),
            msr_accesses: self.msr_accesses.clone(),
        }
    }

    /// Puts a saved state back: the board becomes the board the state was read from. Its
    /// memory and any planted leak stay as they are.
    pub fn restore(&mut self, state: &BoardState) {
        let state = state.clone();
        self.pic = state.pic;
        self.pit = state.pit;
        self.serial = state.serial;
        self.rtc = state.rtc;
        self.dst = state.dst;
        self.now_ns = state.now_ns;
        self.events = state.events;
        self.tick = state.tick;
        self.reset = state.reset;
        self.devices = state.devices;
        self.switch = state.switch;
        self.card_devices = state.card_devices;
        self.relayed = state.relayed;
        self.faults = state.faults;
        self.unanswered = state.unanswered;
        self.unanswered_addresses = state.unanswered_addresses;
        self.msr_accesses = state.msr_accesses;
    }

    /// A new board that is the board `state` was read from, with its devices finding their
    /// requests in `memory`: the memory of the VM this board is for, which must hold what
    /// the first VM's held when the state was saved. A board without devices needs none.
    #[must_use]
    pub fn from_state(memory: Option<Rc<dyn Memory>>, state: &BoardState) -> Self {
        let mut board = Self::build(memory, Devices::none(Seed(0)));
        board.restore(state);
        board
    }

    /// Plants faults (milestone M9): each happens at its time of the guest's clock, as an
    /// event of the board, in the order of [`detvm_core::EventQueue`]. Faults that were
    /// planted before stay. See [`detvm_core::faults`] for what a fault can be.
    ///
    /// A fault for a device the board does not have, a disk it has fewer of or a switch
    /// without ports, does nothing but leave its line in the journal.
    pub fn plant(&mut self, faults: &[Fault]) {
        plant(&mut self.faults.planted, &mut self.events, faults);
    }

    /// Every fault that was planted, in the order they were.
    #[must_use]
    pub fn planted(&self) -> &[Fault] {
        &self.faults.planted
    }

    /// What was broken and when, one line each: every fault as it began and as it ended,
    /// and what each power cut did to each disk.
    #[must_use]
    pub fn broke(&self) -> &Log<String> {
        &self.faults.journal
    }

    /// How many times the machine has lost its power.
    #[must_use]
    pub fn power_cuts(&self) -> u64 {
        self.faults.power_cuts
    }

    /// How far faults have moved the clock on at a stroke, in all: the sum of the jumps
    /// that have begun. This is time that passed for the guest and that the guest spent
    /// on nothing, so whoever gives a run a budget of time leaves it out.
    #[must_use]
    pub fn jumped_ns(&self) -> u64 {
        self.faults.jumped_ns
    }

    /// The disk with number `disk` among the board's disks.
    fn disk_mut(&mut self, disk: usize) -> Option<&mut Block> {
        self.devices
            .iter_mut()
            .filter_map(|device| match device {
                Device::Disk(block) => Some(&mut **block),
                _ => None,
            })
            .nth(disk)
    }

    /// A planted fault's time has come.
    fn fault_begins(&mut self, index: usize) {
        let Some(fault) = self.faults.planted.get(index).cloned() else { return };
        let now_ns = self.now_ns;
        let mut said = format!("t={now_ns} {}", fault.what);
        match fault.what {
            What::PowerCut { off_ns } => self.faults.power_off_ns = Some(off_ns),
            What::Net { fault, .. } if self.switch.ports() > 0 => {
                self.switch.set_fault(fault, now_ns);
            }
            What::Net { .. } => said.push_str(": the machine has no network"),
            What::Disk { disk, fault, .. } => match self.disk_mut(disk) {
                Some(block) => block.set_fault(fault),
                None => said.push_str(": the machine has no such disk"),
            },
            What::ClockRate { ns, per, .. } => {
                self.faults.clock_orders.push_back(ClockOrder::Rate { ns, per });
            }
            What::ClockJump { ns } => {
                self.faults.clock_orders.push_back(ClockOrder::Jump { ns });
                self.faults.jumped_ns = self.faults.jumped_ns.saturating_add(ns);
            }
            What::Kill { node } => self.dst.order(format!("kill {node}")),
            What::Pause { node, .. } => self.dst.order(format!("pause {node}")),
            What::Memory { node, bytes } => self.dst.order(format!("memory {node} {bytes}")),
        }
        self.faults.journal.push(said);
    }

    /// A planted fault that lasts is over.
    fn fault_ends(&mut self, index: usize) {
        let Some(fault) = self.faults.planted.get(index).cloned() else { return };
        let now_ns = self.now_ns;
        match fault.what {
            What::Net { fault, .. } if self.switch.ports() > 0 => {
                self.switch.clear_fault(fault, now_ns);
            }
            What::Disk { disk, fault, .. } => {
                if let Some(block) = self.disk_mut(disk) {
                    block.clear_fault(fault);
                }
            }
            What::ClockRate { .. } => {
                self.faults.clock_orders.push_back(ClockOrder::Rate { ns: 1, per: 1 });
            }
            What::Pause { node, .. } => self.dst.order(format!("resume {node}")),
            _ => {}
        }
        self.faults.journal.push(format!("t={now_ns} over: {}", fault.what));
    }

    /// The machine has lost its power ([`Board::power_lost`]), and this is what that does
    /// to the board. Returns for how long the power stays off: the caller moves the
    /// clock on by that much, makes the CPU and the memory those of a cold machine, and
    /// runs on, which is the next boot. `None`, and nothing done, when the power has not
    /// gone.
    ///
    /// - **Each disk** keeps what a real disk would be sure to keep and some of the rest:
    ///   see [`Block::power_cut`]. The journal of faults gets a line for each.
    /// - **Every device** is what it is at power-on: the interrupt controller, the timer,
    ///   the serial port's registers, the cards, the entropy device. Whatever was on its
    ///   way to the guest is gone: a tick, a disk's answer, a frame.
    /// - **What is outside the machine goes on:** the console's text so far, the journals,
    ///   what the guest left with the monitor, the generators at the places they have got
    ///   to, the switch's table, the faults that are on and those still to come.
    pub fn power_cycle(&mut self) -> Option<u64> {
        let off_ns = self.faults.power_off_ns.take()?;
        let now_ns = self.now_ns;
        self.faults.power_cuts += 1;
        let mut disks = 0;
        for device in &mut self.devices {
            match device {
                Device::Disk(block) => {
                    let cut = block.power_cut();
                    let torn = match cut.torn {
                        Some((write, made, of)) => {
                            format!(", write {write} torn after {made} of its {of} sectors")
                        }
                        None => String::new(),
                    };
                    self.faults.journal.push(format!(
                        "t={now_ns} disk {disks}: {} writes were not durable: {} kept, {} lost{torn}",
                        cut.unflushed, cut.kept, cut.lost
                    ));
                    disks += 1;
                }
                Device::Card(card, _) => card.power_cut(),
                Device::Entropy(entropy) => entropy.power_cut(),
            }
        }
        if self.switch.ports() > 0 {
            self.switch.power_cut(now_ns);
        }
        self.dst.power_cut(now_ns);
        self.pic = Pic::default();
        self.pit = Pit::default();
        self.rtc = Rtc::default();
        self.serial.power_cut();
        // Nothing of the old machine is still to come. The faults are.
        self.events.retain(|event| {
            matches!(event, BoardEvent::FaultBegins { .. } | BoardEvent::FaultEnds { .. })
        });
        self.tick = None;
        self.reset = false;
        Some(off_ns)
    }

    /// Plants a leak: every disk request takes as many nanoseconds longer as `delay`
    /// answers when asked. A `delay` that reads the host's clock makes the guest's disk as
    /// slow as the host happens to be, which no two runs repeat. Only a test of the twin
    /// check should call this.
    pub fn plant_disk_delay(&mut self, delay: Box<dyn FnMut() -> u64>) {
        self.disk_delay = Some(delay);
    }

    /// Plants a leak: frames no longer arrive at the times the switch gave them. Each is
    /// handed to `relay`, and arrives whenever the board finds that `relay` has handed it
    /// back. A relay that passes the frames through a second thread makes their arrival
    /// depend on how the host schedules that thread, which is how an ordinary monitor's
    /// network works and why its runs cannot be repeated. Only a test of the twin check
    /// should call this.
    pub fn plant_packet_relay(&mut self, relay: Box<dyn PacketRelay>) {
        self.relay = Some(relay);
    }

    /// The disks, in order, as they are now.
    pub fn disks(&self) -> impl Iterator<Item = &Block> {
        self.devices.iter().filter_map(|device| match device {
            Device::Disk(block) => Some(&**block),
            _ => None,
        })
    }

    /// The network cards, in order.
    pub fn cards(&self) -> impl Iterator<Item = &Card> {
        self.devices.iter().filter_map(|device| match device {
            Device::Card(card, _) => Some(card),
            _ => None,
        })
    }

    /// The entropy device, when the board has one.
    #[must_use]
    pub fn entropy(&self) -> Option<&Entropy> {
        self.devices.iter().find_map(|device| match device {
            Device::Entropy(entropy) => Some(entropy),
            _ => None,
        })
    }

    /// The switch the cards are plugged into.
    #[must_use]
    pub fn switch(&self) -> &Switch {
        &self.switch
    }

    /// The virtual time as of the board's last look at the clock.
    #[must_use]
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// How many virtio devices have given up on their driver: the guest handed them
    /// tables that make no sense. Zero in a run that went well.
    #[must_use]
    pub fn failed_devices(&self) -> usize {
        self.devices.iter().filter(|device| device.transport().failed()).count()
    }

    /// The device whose page of registers holds `addr`, and the offset inside the page.
    fn device_at(&self, addr: u64) -> Option<(usize, u64)> {
        let offset = addr.checked_sub(virtio::BASE)?;
        let device = usize::try_from(offset / virtio::SPAN).ok()?;
        (device < self.devices.len()).then_some((device, offset % virtio::SPAN))
    }

    /// Makes a device's interrupt line follow its registers.
    fn follow_line(&mut self, device: usize) {
        if let Some(found) = self.devices.get(device) {
            self.pic.set_irq(virtio::IRQS[device], found.transport().interrupting());
        }
    }

    /// The guest wrote a register of `device`, and the write asks the device for
    /// something.
    fn device_wrote(&mut self, device: usize, wrote: Wrote) {
        let queue = match wrote {
            Wrote::Nothing => return,
            Wrote::Reset => {
                self.devices[device].reset();
                return;
            }
            Wrote::Notify(queue) => queue,
        };
        let Some(memory) = self.memory.clone() else { return };
        match &mut self.devices[device] {
            Device::Entropy(entropy) => entropy.notify(&*memory),
            Device::Disk(block) => {
                let mut none = || 0;
                let delay: &mut dyn FnMut() -> u64 = match &mut self.disk_delay {
                    Some(delay) => delay.as_mut(),
                    None => &mut none,
                };
                for due in block.notify(&*memory, self.now_ns, delay) {
                    let event = BoardEvent::DiskAnswer { device, serial: due.serial };
                    self.events.schedule(due.at_ns, event);
                }
            }
            Device::Card(card, port) => {
                for frame in card.notify(queue, &*memory) {
                    for delivery in self.switch.send(*port, frame, self.now_ns) {
                        match &mut self.relay {
                            Some(relay) => {
                                relay.hand_over(delivery.id);
                                self.relayed += 1;
                            }
                            None => {
                                let event = BoardEvent::FrameArrives { id: delivery.id };
                                self.events.schedule(delivery.at_ns, event);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Frame `id` comes out of the switch: it goes to the card on its port.
    fn frame_arrives(&mut self, id: u64) {
        let Some((port, frame)) = self.switch.arrive(id, self.now_ns) else { return };
        let Some(&device) = self.card_devices.get(port) else { return };
        if let (Some(memory), Some(Device::Card(card, _))) =
            (self.memory.as_ref(), self.devices.get_mut(device))
        {
            card.receive(frame, &**memory);
        }
        self.follow_line(device);
    }

    /// Makes the queue agree with the timer chip: one tick waiting, at the moment counter 0
    /// expires next, or none when it never will. Called whenever that moment can have
    /// changed: the guest wrote to the chip, or a tick was delivered.
    fn schedule_tick(&mut self) {
        let wanted = self.pit.next_deadline_ns();
        if self.tick.map(EventId::at_ns) == wanted {
            return;
        }
        if let Some(waiting) = self.tick.take() {
            self.events.cancel(waiting);
        }
        self.tick = wanted.map(|at_ns| self.events.schedule(at_ns, BoardEvent::TimerTick));
    }

    /// Every kind of access to a model-specific register that the guest made and the monitor
    /// answered, with how often, lowest register first.
    ///
    /// Registers that stay inside the host's CPU do not show up here: the monitor never sees
    /// those accesses.
    #[must_use]
    pub fn msr_accesses(&self) -> Vec<(MsrAccess, u64)> {
        self.msr_accesses.iter().map(|(access, count)| (*access, *count)).collect()
    }

    /// The ports the guest touched that no device answers, in order. A boot that hangs is
    /// often waiting on one of these.
    #[must_use]
    pub fn unanswered_ports(&self) -> Vec<u16> {
        self.unanswered.iter().copied().collect()
    }

    /// The addresses outside memory that the guest touched, lowest first. Only the first 64
    /// different ones are remembered.
    ///
    /// Nothing answers at any of them. A kernel looks at such addresses to find out what
    /// machine it is on, so the list shows which hardware it went looking for.
    #[must_use]
    pub fn unanswered_addresses(&self) -> Vec<u64> {
        self.unanswered_addresses.iter().copied().collect()
    }

    /// Whether the guest may touch `addr`, an address with no memory and no device.
    ///
    /// It may not touch the two interrupt controllers this board leaves out on purpose. The
    /// CPU tells the guest it has no local APIC, and no table describes an I/O APIC, so a
    /// guest that goes there was told otherwise: the monitor described the CPU wrongly.
    /// Ending the run at that access names the mistake. Reading on would bury it under
    /// whatever the kernel does with a controller made of ones.
    ///
    /// Every other address is an empty place on the bus, and is remembered.
    fn touch_empty_address(&mut self, addr: u64) -> bool {
        if LOCAL_APIC.contains(&addr) || IO_APIC.contains(&addr) {
            return false;
        }
        if self.unanswered_addresses.len() < UNANSWERED_ADDRESSES_KEPT {
            self.unanswered_addresses.insert(addr);
        }
        true
    }

    fn read_byte(&mut self, port: u16) -> u8 {
        match port {
            0x20 | 0x21 | 0xa0 | 0xa1 => self.pic.read(port),
            0x40..=0x43 => self.pit.read(port, self.now_ns),
            0x61 => self.pit.read_port_61(self.now_ns),
            // "No byte waiting, ready for a command": what a kernel checks before it resets.
            KEYBOARD_COMMAND | KEYBOARD_DATA => 0,
            0x70 => self.rtc.selected(),
            0x71 => self.rtc.read(self.now_ns),
            DELAY_PORT => 0,
            dst::BASE..=dst::LAST => self.dst.read(port),
            port if SERIAL_PORTS.contains(&port) => {
                let value = self.serial.read(port - SERIAL_PORTS.start());
                self.pic.set_irq(SERIAL_IRQ, self.serial.interrupt());
                value
            }
            _ => {
                self.unanswered.insert(port);
                // Nothing drives the bus, so every line reads as one.
                0xff
            }
        }
    }

    fn write_byte(&mut self, port: u16, value: u8) {
        match port {
            0x20 | 0x21 | 0xa0 | 0xa1 => self.pic.write(port, value),
            0x40..=0x43 => {
                self.pit.write(port, value, self.now_ns);
                self.schedule_tick();
            }
            0x61 => self.pit.write_port_61(value, self.now_ns),
            KEYBOARD_COMMAND if value == PULSE_RESET => self.reset = true,
            KEYBOARD_COMMAND | KEYBOARD_DATA | DELAY_PORT => {}
            0x70 => self.rtc.select(value),
            // The date cannot be set.
            0x71 => {}
            dst::BASE..=dst::LAST => self.dst.write(port, value, self.now_ns),
            port if SERIAL_PORTS.contains(&port) => {
                self.serial.write(port - SERIAL_PORTS.start(), value);
                self.pic.set_irq(SERIAL_IRQ, self.serial.interrupt());
            }
            _ => {
                self.unanswered.insert(port);
            }
        }
    }
}

impl PortIo for PcBoard {
    fn port_out(&mut self, port: u16, data: &[u8]) {
        // Every device here has one-byte registers. A wider write is one write per byte to
        // the ports that follow, as on the bus of a PC.
        for (offset, &byte) in (0u16..).zip(data) {
            self.write_byte(port.wrapping_add(offset), byte);
        }
    }

    fn port_in(&mut self, port: u16, data: &mut [u8]) {
        for (offset, byte) in (0u16..).zip(data) {
            *byte = self.read_byte(port.wrapping_add(offset));
        }
    }
}

impl Board for PcBoard {
    fn advance(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
        while let Some((_, event)) = self.events.pop_due(now_ns) {
            match event {
                BoardEvent::TimerTick => {
                    self.tick = None;
                    // The chip counts every expiration up to now. Several since the last
                    // look are one request: the line can hold only one.
                    if self.pit.advance(now_ns) {
                        self.pic.pulse(TIMER_IRQ);
                    }
                    self.schedule_tick();
                }
                BoardEvent::DiskAnswer { device, serial } => {
                    if let (Some(memory), Some(Device::Disk(block))) =
                        (self.memory.as_ref(), self.devices.get_mut(device))
                    {
                        block.complete(serial, &**memory);
                    }
                    self.follow_line(device);
                }
                BoardEvent::FrameArrives { id } => self.frame_arrives(id),
                BoardEvent::FaultBegins { index } => self.fault_begins(index),
                BoardEvent::FaultEnds { index } => self.fault_ends(index),
            }
        }
        // The planted leak: whatever the relay has handed back by now arrives now.
        if let Some(relay) = &mut self.relay {
            for id in relay.handed_back() {
                self.relayed = self.relayed.saturating_sub(1);
                self.frame_arrives(id);
            }
        }
    }

    fn next_deadline_ns(&self) -> Option<u64> {
        // A tick that cannot get through the interrupt controller cannot wake the guest, so
        // it is no deadline at all: the guest has masked the timer's line, or the handler of
        // an earlier tick never said it was done. Only the guest can change either, and a
        // halted guest runs no code. Without this rule such a guest would be waited on for
        // ever, in silence. With it the run ends, and says how.
        //
        // A device's event is always a deadline. It happens once, at its time, whether or
        // not its interrupt can get through: the answer has to be in the guest's memory
        // then. After it nothing of it is left to wait for.
        let tick_counts = self.pic.can_deliver(TIMER_IRQ);
        let next = self
            .events
            .next_ns_where(|event| tick_counts || !matches!(event, BoardEvent::TimerTick));
        // The planted leak: frames are somewhere the board cannot see, so it keeps
        // looking.
        if self.relayed > 0 {
            let poll = self.now_ns + RELAY_POLL_NS;
            return Some(next.map_or(poll, |next| next.min(poll)));
        }
        next
    }

    fn interrupt_pending(&self) -> bool {
        self.pic.interrupt_pending()
    }

    fn acknowledge_interrupt(&mut self) -> Option<u8> {
        self.pic.acknowledge()
    }

    fn reset_requested(&self) -> bool {
        self.reset
    }

    fn power_lost(&self) -> bool {
        self.faults.power_off_ns.is_some()
    }

    fn clock_order(&mut self) -> Option<ClockOrder> {
        self.faults.clock_orders.pop_front()
    }

    fn memory_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        if let Some((device, offset)) = self.device_at(addr) {
            let found = &self.devices[device];
            if offset >= virtio::CONFIG {
                found.config(offset - virtio::CONFIG, data);
            } else {
                // A register is 32 bits wide. A narrower read gets the bytes it covers.
                let value = found.transport().read(offset & !3).to_le_bytes();
                for (at, byte) in ((offset & 3) as usize..).zip(data.iter_mut()) {
                    *byte = value.get(at).copied().unwrap_or(0);
                }
            }
            return true;
        }
        // Nothing drives the bus, so every line reads as one, as with a port. A kernel that
        // probes for hardware takes all ones to mean "not there".
        data.fill(0xff);
        self.touch_empty_address(addr)
    }

    fn memory_write(&mut self, addr: u64, data: &[u8]) -> bool {
        if let Some((device, offset)) = self.device_at(addr) {
            // A register takes a whole 32-bit write. Anything else is dropped, and so is
            // a write to a device's configuration: none of these devices has a setting.
            if offset < virtio::CONFIG
                && offset.is_multiple_of(4)
                && let Ok(bytes) = <[u8; 4]>::try_from(data)
            {
                let wrote =
                    self.devices[device].transport_mut().write(offset, u32::from_le_bytes(bytes));
                self.device_wrote(device, wrote);
            }
            self.follow_line(device);
            return true;
        }
        // A write to an address nothing listens on is dropped, as on a real PC.
        self.touch_empty_address(addr)
    }

    fn msr_read(&mut self, index: u32, tsc: u64) -> Option<u64> {
        let value = msr::read(index, tsc);
        *self
            .msr_accesses
            .entry(MsrAccess { index, write: false, ok: value.is_some() })
            .or_default() += 1;
        value
    }

    fn msr_write(&mut self, index: u32, _value: u64) -> bool {
        let ok = msr::write(index);
        *self.msr_accesses.entry(MsrAccess { index, write: true, ok }).or_default() += 1;
        ok
    }

    fn exit_code(&self) -> Option<u8> {
        self.dst.exit_code()
    }

    fn console(&self) -> &[u8] {
        self.serial.output()
    }

    fn journals(&self) -> Vec<Journal> {
        let mut journals = Vec::new();
        if !self.dst.journal().is_empty() {
            journals.push(Journal {
                name: "what the guest told the monitor",
                lines: self.dst.journal().to_vec(),
            });
        }
        if self.switch.ports() > 0 {
            journals.push(Journal {
                name: "packets through the switch",
                lines: self.switch.journal().to_vec(),
            });
        }
        if !self.faults.journal.is_empty() {
            journals.push(Journal { name: BROKE, lines: self.faults.journal.to_vec() });
        }
        journals
    }

    fn state(&self) -> Vec<StatePart> {
        let mut parts = vec![
            // What time the board thinks it is: the virtual clock, as of the last exit.
            StateBytes::new().name("the time in nanoseconds").u64(self.now_ns).part("board clock"),
            self.events.state(BoardEvent::describe).part("event queue"),
            self.pit.state().part("timer chip"),
            self.pic.state().part("interrupt controller"),
            self.serial.state().part("serial port"),
            self.rtc.state().part("date clock"),
            self.dst.state().part("channel to the monitor"),
        ];
        let (mut disks, mut cards) = (0, 0);
        for device in &self.devices {
            parts.push(match device {
                Device::Disk(block) => {
                    disks += 1;
                    block.state().part(DISK_NAMES[disks - 1])
                }
                Device::Card(card, _) => {
                    cards += 1;
                    card.state().part(CARD_NAMES[cards - 1])
                }
                Device::Entropy(entropy) => entropy.state().part("entropy device"),
            });
        }
        if self.switch.ports() > 0 {
            parts.push(self.switch.state().part("switch"));
        }
        // A board with no fault planted has no such piece: it is the board it was before
        // there were faults.
        if !self.faults.planted.is_empty() {
            let faults = &self.faults;
            let mut bytes = StateBytes::new()
                .name("faults planted")
                .u64(faults.planted.len() as u64)
                .name("the power is off for")
                .option(faults.power_off_ns)
                .name("power cuts")
                .u64(faults.power_cuts)
                .name("the clock was moved on by")
                .u64(faults.jumped_ns)
                .name("lines in the journal of faults")
                .u64(faults.journal.len() as u64);
            for (index, fault) in faults.planted.iter().enumerate() {
                bytes = bytes.name(format!("fault {index}")).bytes(fault.to_string().as_bytes());
            }
            for order in &faults.clock_orders {
                let (kind, one, two) = match *order {
                    ClockOrder::Rate { ns, per } => (0, ns, per),
                    ClockOrder::Jump { ns } => (1, ns, 0),
                };
                bytes = bytes.name("an order for the clock").u64(kind).u64(one).u64(two);
            }
            parts.push(bytes.part("faults"));
        }
        parts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(board: &mut PcBoard, port: u16, value: u8) {
        board.port_out(port, &[value]);
    }

    fn inb(board: &mut PcBoard, port: u16) -> u8 {
        let mut data = [0];
        board.port_in(port, &mut data);
        data[0]
    }

    /// The interrupt controller and the 250 Hz tick, set up the way Linux does it.
    fn booted() -> PcBoard {
        let mut board = PcBoard::new();
        for (port, value) in [
            (0x21, 0xff),
            (0x20, 0x11),
            (0x21, 0x30),
            (0x21, 0x04),
            (0x21, 0x01),
            (0xa0, 0x11),
            (0xa1, 0x38),
            (0xa1, 0x02),
            (0xa1, 0x01),
            (0x21, 0x00),
            (0xa1, 0x00),
            (0x43, 0x34),
            (0x40, 0xa5),
            (0x40, 0x12),
        ] {
            out(&mut board, port, value);
        }
        board
    }

    #[test]
    fn the_timer_tick_arrives_as_vector_0x30_once_per_period() {
        let mut board = booted();
        let deadline = board.next_deadline_ns().expect("the tick is programmed");

        board.advance(deadline - 1);
        assert!(!board.interrupt_pending());
        board.advance(deadline);
        assert!(board.interrupt_pending());
        assert_eq!(board.acknowledge_interrupt(), Some(0x30));
        assert!(!board.interrupt_pending());

        // The handler ends the interrupt. The next tick is one period later.
        out(&mut board, 0x20, 0x60);
        let next = board.next_deadline_ns().expect("periodic");
        assert!(next > deadline);
        board.advance(next);
        assert_eq!(board.acknowledge_interrupt(), Some(0x30));
    }

    #[test]
    fn a_masked_timer_is_no_reason_to_wait() {
        let mut board = booted();
        out(&mut board, 0x21, 0x01);
        assert_eq!(board.next_deadline_ns(), None);
        out(&mut board, 0x21, 0x00);
        assert!(board.next_deadline_ns().is_some());
    }

    #[test]
    fn a_tick_whose_handler_never_finished_is_no_reason_to_wait() {
        // The guest was given a tick and never told the controller it was done with it.
        // That is how a lost interrupt looks from here: milestone M2 met one.
        let mut board = booted();
        let deadline = board.next_deadline_ns().expect("the timer runs");
        board.advance(deadline);
        assert_eq!(board.acknowledge_interrupt(), Some(0x30));

        // Later ticks ask, and cannot get through.
        board.advance(deadline + 20_000_000);
        assert!(!board.interrupt_pending());
        assert_eq!(board.next_deadline_ns(), None);

        // The end-of-interrupt command lets them through again.
        out(&mut board, 0x20, 0x60);
        assert!(board.interrupt_pending());
        assert!(board.next_deadline_ns().is_some());
    }

    #[test]
    fn console_output_and_the_serial_interrupt_go_through_the_board() {
        let mut board = booted();
        out(&mut board, 0x3f8, b'h');
        out(&mut board, 0x3f8, b'i');
        assert_eq!(board.console(), b"hi");
        assert!(!board.interrupt_pending(), "the transmit interrupt is not enabled yet");

        // The driver enables it: line 4, vector 0x34.
        out(&mut board, 0x3f9, 0x02);
        assert_eq!(board.acknowledge_interrupt(), Some(0x34));
        // Reading the cause drops the line, and the next byte raises it again.
        assert_eq!(inb(&mut board, 0x3fa) & 0x0f, 0x02);
        out(&mut board, 0x20, 0x64);
        assert!(!board.interrupt_pending());
        out(&mut board, 0x3f8, b'!');
        assert_eq!(board.acknowledge_interrupt(), Some(0x34));
    }

    #[test]
    fn a_wide_port_access_is_one_access_per_byte() {
        let mut board = PcBoard::new();
        // A 16-bit write to the serial data port also writes the register after it.
        board.port_out(0x3f8, &[b'a', 0x02]);
        assert_eq!(board.console(), b"a");
        assert_eq!(inb(&mut board, 0x3f9), 0x02);
    }

    #[test]
    fn the_reset_command_is_seen_and_other_keyboard_commands_are_not() {
        let mut board = PcBoard::new();
        assert_eq!(inb(&mut board, 0x64), 0, "the controller must look ready");
        out(&mut board, 0x64, 0xd1);
        assert!(!board.reset_requested());
        out(&mut board, 0x64, 0xfe);
        assert!(board.reset_requested());
    }

    #[test]
    fn ports_nothing_answers_read_all_ones_and_are_remembered() {
        let mut board = PcBoard::new();
        assert_eq!(inb(&mut board, 0x2f8), 0xff);
        out(&mut board, 0xcf8, 0x00);
        out(&mut board, 0x80, 0x00);
        assert_eq!(inb(&mut board, 0x71), 0x00);
        assert_eq!(board.unanswered_ports(), [0x2f8, 0xcf8]);
    }

    #[test]
    fn addresses_nothing_answers_read_all_ones_and_are_remembered() {
        let mut board = PcBoard::new();
        // Where an AMD chipset keeps the reason for the last reset. A kernel on an AMD CPU
        // reads it, and takes all ones to mean that the register is not there.
        let mut data = [0; 4];
        assert!(board.memory_read(0xfed8_03c0, &mut data));
        assert_eq!(data, [0xff; 4]);
        assert!(board.memory_write(0xd000_0000, &[1]));
        assert!(board.memory_read(0xfed8_03c0, &mut data));
        assert_eq!(board.unanswered_addresses(), [0xd000_0000, 0xfed8_03c0]);
        assert!(board.unanswered_ports().is_empty());
    }

    #[test]
    fn the_interrupt_controllers_the_board_leaves_out_have_no_answer() {
        let mut board = PcBoard::new();
        let mut data = [0; 4];
        // The local APIC's identity register, the first thing a kernel reads there, and both
        // ends of each controller's page.
        for addr in [0xfee0_0020, 0xfee0_0000, 0xfee0_0fff, 0xfec0_0000, 0xfec0_0fff] {
            assert!(!board.memory_read(addr, &mut data), "read of {addr:#x}");
            assert!(!board.memory_write(addr, &data), "write of {addr:#x}");
        }
        // The addresses on either side of the two pages are ordinary empty ones.
        for addr in [0xfebf_ffff, 0xfec0_1000, 0xfedf_ffff, 0xfee0_1000] {
            assert!(board.memory_read(addr, &mut data), "read of {addr:#x}");
        }
        assert_eq!(
            board.unanswered_addresses(),
            [0xfebf_ffff, 0xfec0_1000, 0xfedf_ffff, 0xfee0_1000]
        );
    }

    #[test]
    fn the_list_of_empty_addresses_stops_growing() {
        let mut board = PcBoard::new();
        let mut data = [0; 1];
        for addr in 0..1000 {
            assert!(board.memory_read(0xd000_0000 + addr, &mut data));
            assert_eq!(data, [0xff]);
        }
        let kept = board.unanswered_addresses();
        assert_eq!(kept.len(), UNANSWERED_ADDRESSES_KEPT);
        assert_eq!(kept.first(), Some(&0xd000_0000));
    }

    #[test]
    fn the_date_is_readable_through_the_board() {
        let mut board = PcBoard::new();
        out(&mut board, 0x70, 0x09);
        assert_eq!(inb(&mut board, 0x71), 0x26);
    }

    #[test]
    fn register_accesses_are_counted_by_kind_and_outcome() {
        let mut board = PcBoard::new();
        // The microcode version, read the way a kernel reads it, twice.
        for _ in 0..2 {
            assert!(board.msr_write(0x8b, 0));
            assert_eq!(board.msr_read(0x8b, 0), Some(msr::MICROCODE_REVISION));
        }
        // A register with no rule, and the time-stamp counter, which reads the clock.
        assert_eq!(board.msr_read(0xe7, 0), None);
        assert_eq!(board.msr_read(msr::TIME_STAMP_COUNTER, 42), Some(42));

        assert_eq!(
            board.msr_accesses(),
            [
                (MsrAccess { index: 0x10, write: false, ok: true }, 1),
                (MsrAccess { index: 0x8b, write: false, ok: true }, 2),
                (MsrAccess { index: 0x8b, write: true, ok: true }, 2),
                (MsrAccess { index: 0xe7, write: false, ok: false }, 1),
            ]
        );
    }

    #[test]
    fn the_state_changes_with_what_the_guest_can_observe_and_with_nothing_else() {
        let fresh = PcBoard::new();
        let names: Vec<&str> = fresh.state().iter().map(|part| part.name).collect();
        assert_eq!(
            names,
            [
                "board clock",
                "event queue",
                "timer chip",
                "interrupt controller",
                "serial port",
                "date clock",
                "channel to the monitor"
            ]
        );

        let differing = |board: &PcBoard| -> Vec<&'static str> {
            fresh
                .state()
                .iter()
                .zip(board.state())
                .filter(|(a, b)| a.bytes != b.bytes)
                .map(|(a, _)| a.name)
                .collect()
        };

        // Notes for people are not state: a port nothing answers, a register with no rule.
        let mut board = PcBoard::new();
        inb(&mut board, 0x1234);
        assert_eq!(board.msr_read(0xe7, 0), None);
        assert_eq!(differing(&board), Vec::<&str>::new());

        // One byte on the console.
        let mut board = PcBoard::new();
        out(&mut board, 0x3f8, b'x');
        assert_eq!(differing(&board), ["serial port"]);
        assert_eq!(Board::console(&board), b"x");

        // Time passing, with no timer running.
        let mut board = PcBoard::new();
        board.advance(5);
        assert_eq!(differing(&board), ["board clock"]);

        // A selected clock register, and a masked interrupt line.
        let mut board = PcBoard::new();
        out(&mut board, 0x70, 0x09);
        out(&mut board, 0x21, 0xfe);
        assert_eq!(differing(&board), ["interrupt controller", "date clock"]);

        // The tick programmed at two different moments, looked at at the same moment: the
        // timer differs, and with it the moment its next tick is queued for. Nothing else
        // does. This is the difference two boots showed while the board's time was the
        // host's.
        let mut later = PcBoard::new();
        later.advance(1_000);
        for (port, value) in [(0x43, 0x34), (0x40, 0xa5), (0x40, 0x12)] {
            out(&mut later, port, value);
        }
        let mut sooner = PcBoard::new();
        for (port, value) in [(0x43, 0x34), (0x40, 0xa5), (0x40, 0x12)] {
            out(&mut sooner, port, value);
        }
        sooner.advance(1_000);
        let parts: Vec<&str> = sooner
            .state()
            .iter()
            .zip(later.state())
            .filter(|(a, b)| a.bytes != b.bytes)
            .map(|(a, _)| a.name)
            .collect();
        assert_eq!(parts, ["event queue", "timer chip"]);
    }

    #[test]
    fn the_queue_holds_one_tick_at_the_moment_the_timer_expires() {
        let mut board = PcBoard::new();
        assert!(board.events.is_empty());

        // Programming the timer queues its first tick.
        let mut board_with_timer = booted();
        assert_eq!(board_with_timer.events.len(), 1);
        let first = board_with_timer.next_deadline_ns().expect("the timer runs");
        assert_eq!(board_with_timer.events.next_ns(), Some(first));

        // Reading the timer, and writing to other devices, leaves the queue alone.
        let before = board_with_timer.events.clone();
        out(&mut board_with_timer, 0x43, 0x00);
        inb(&mut board_with_timer, 0x40);
        inb(&mut board_with_timer, 0x40);
        out(&mut board_with_timer, 0x3f8, b'x');
        assert_eq!(board_with_timer.events, before);

        // Delivering the tick queues the next one, a period later.
        board_with_timer.advance(first);
        assert!(board_with_timer.interrupt_pending());
        assert_eq!(board_with_timer.events.len(), 1);
        let second = board_with_timer.events.next_ns().expect("periodic");
        assert_eq!(second - first, first);

        // Programming the timer again replaces the waiting tick: there is never more than one.
        board_with_timer.advance(first + 1_000);
        for (port, value) in [(0x43, 0x34), (0x40, 0x00), (0x40, 0x80)] {
            out(&mut board_with_timer, port, value);
        }
        assert_eq!(board_with_timer.events.len(), 1);
        assert!(board_with_timer.events.next_ns().expect("periodic") > second);

        // A board whose timer was never programmed has nothing coming.
        board.advance(1_000_000_000);
        assert!(board.events.is_empty());
        assert_eq!(board.next_deadline_ns(), None);
    }

    #[test]
    fn ticks_missed_while_the_guest_ran_without_an_exit_are_one_request() {
        let mut board = booted();
        let period = board.next_deadline_ns().expect("the timer runs");
        // Ten periods pass in one step: the line holds one request, and the next tick is
        // queued for the first moment after now.
        board.advance(10 * period + 5);
        assert_eq!(board.acknowledge_interrupt(), Some(0x30));
        assert!(!board.interrupt_pending());
        out(&mut board, 0x20, 0x60);
        let next = board.next_deadline_ns().expect("periodic");
        assert!(next > 10 * period + 5 && next <= 11 * period + 5);
        assert_eq!(board.events.len(), 1);
    }

    // ---- The devices of milestone M6, reached the way a guest reaches them -----------------

    use std::cell::RefCell;

    use detvm_core::VecMemory;

    use crate::virtio::queue::driver::Driver;
    use crate::virtio::{INTERRUPT_ACK, NOTIFY, bring_up_through};

    /// How much memory the test guests have: room for four queues and their buffers.
    const MEMORY_LEN: usize = 0x80000;
    const DISK_LEN: u64 = 64 * 1024;

    /// A board with these devices, its interrupt controller set up the way Linux does it
    /// and every line open, and no timer running: what it waits for is its devices.
    fn machine(disks: usize, cards: usize, entropy: bool, timing: u64) -> (PcBoard, Rc<VecMemory>) {
        let memory = Rc::new(VecMemory::new(MEMORY_LEN));
        let disks = (0..disks).map(|_| Disk::blank(DISK_LEN).expect("whole sectors")).collect();
        let devices = Devices { seed: Seed(3), timing: Seed(timing), disks, cards, entropy };
        let mut board = PcBoard::with_devices(memory.clone(), devices);
        for (port, value) in [
            (0x21, 0xff),
            (0x20, 0x11),
            (0x21, 0x30),
            (0x21, 0x04),
            (0x21, 0x01),
            (0xa0, 0x11),
            (0xa1, 0x38),
            (0xa1, 0x02),
            (0xa1, 0x01),
            (0x21, 0x00),
            (0xa1, 0x00),
        ] {
            out(&mut board, port, value);
        }
        (board, memory)
    }

    /// Reads register `offset` of device `device`, at the address a guest would use.
    fn register(board: &mut PcBoard, device: usize, offset: u64) -> u32 {
        let mut data = [0; 4];
        assert!(board.memory_read(virtio::BASE + device as u64 * virtio::SPAN + offset, &mut data));
        u32::from_le_bytes(data)
    }

    /// Writes register `offset` of device `device`.
    fn set_register(board: &mut PcBoard, device: usize, offset: u64, value: u32) {
        let addr = virtio::BASE + device as u64 * virtio::SPAN + offset;
        assert!(board.memory_write(addr, &value.to_le_bytes()));
    }

    /// Brings device `device` up with one queue per driver, each with its tables at the
    /// next free stretch of memory. Returns the drivers.
    fn bring_up(board: &mut PcBoard, device: usize, queues: usize) -> Vec<Driver> {
        let drivers: Vec<Driver> = (0..queues)
            .map(|queue| Driver::new(0x10000 * (1 + 2 * device as u64 + queue as u64), 16))
            .collect();
        bring_up_through(
            &mut |offset, value| match value {
                Some(value) => {
                    set_register(board, device, offset, value);
                    0
                }
                None => register(board, device, offset),
            },
            &drivers,
        );
        drivers
    }

    /// The header of a request to a disk: what to do, and at which sector.
    fn disk_request(kind: u32, sector: u64) -> Vec<u8> {
        let mut header = vec![0; 16];
        header[..4].copy_from_slice(&kind.to_le_bytes());
        header[8..].copy_from_slice(&sector.to_le_bytes());
        header
    }

    /// An Ethernet frame from card `from` to everybody, behind the header a virtio card's
    /// driver puts in front.
    fn broadcast(from: usize, payload: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 12];
        bytes.extend_from_slice(&[0xff; 6]);
        bytes.extend_from_slice(&crate::virtio::net::address(from));
        bytes.extend_from_slice(&[0x08, 0x06]);
        bytes.extend_from_slice(payload);
        bytes
    }

    /// Asks disk 0 of a new board with timing seed `timing` to read its first sector at
    /// `now_ns`, and returns the board, the driver, the memory and when the answer is due.
    fn one_read(timing: u64, now_ns: u64) -> (PcBoard, Driver, Rc<VecMemory>, u64) {
        let (mut board, memory) = machine(1, 0, false, timing);
        let mut driver = bring_up(&mut board, 0, 1)[0];
        board.advance(now_ns);
        driver.offer(&*memory, &[&disk_request(0, 0)], &[512, 1]);
        set_register(&mut board, 0, NOTIFY, 0);
        let due = board.next_deadline_ns().expect("the answer is on its way");
        (board, driver, memory, due)
    }

    #[test]
    fn a_disk_answers_at_the_time_the_seed_draws_and_then_raises_its_line() {
        use crate::virtio::block::TRANSFER_NS;
        let (mut board, mut driver, memory, due) = one_read(7, 1_000);
        let took = due - 1_000;
        assert!((TRANSFER_NS.0..TRANSFER_NS.0 + TRANSFER_NS.1).contains(&took), "{took}");

        // Until that moment the guest has no answer and no interrupt.
        board.advance(due - 1);
        assert!(driver.handed_back(&*memory).is_empty());
        assert!(!board.interrupt_pending());

        // At that moment it has both: 512 bytes and the verdict, on line 5.
        board.advance(due);
        assert_eq!(driver.handed_back(&*memory), [(0, 513)]);
        assert_eq!(board.acknowledge_interrupt(), Some(0x35));
        assert_eq!(board.next_deadline_ns(), None, "nothing else is coming");

        // The driver says it has seen the interrupt, and the line drops.
        assert_eq!(register(&mut board, 0, 0x060), 1);
        set_register(&mut board, 0, INTERRUPT_ACK, 1);
        out(&mut board, 0x20, 0x65);
        assert!(!board.interrupt_pending());
        assert_eq!(board.failed_devices(), 0);
    }

    #[test]
    fn how_long_a_disk_takes_follows_the_timing_seed_and_nothing_else() {
        let (.., first) = one_read(1, 5_000);
        let (.., again) = one_read(1, 5_000);
        let (.., other) = one_read(2, 5_000);
        assert_eq!(first, again);
        assert_ne!(first, other);
        // The same request later takes as long: the duration is drawn, not the moment.
        let (.., later) = one_read(1, 9_000);
        assert_eq!(later - 9_000, first - 5_000);
    }

    #[test]
    fn a_planted_disk_delay_moves_the_answer() {
        let (.., honest) = one_read(1, 5_000);

        let (mut board, memory) = machine(1, 0, false, 1);
        board.plant_disk_delay(Box::new(|| 1_000_000));
        let mut driver = bring_up(&mut board, 0, 1)[0];
        board.advance(5_000);
        driver.offer(&*memory, &[&disk_request(0, 0)], &[512, 1]);
        set_register(&mut board, 0, NOTIFY, 0);
        assert_eq!(board.next_deadline_ns(), Some(honest + 1_000_000));
    }

    /// Two cards, both up, and card 1 with one buffer to receive into. Returns the board,
    /// the memory, card 0's transmit driver, card 1's receive driver and the address of
    /// its buffer.
    fn two_cards(timing: u64) -> (PcBoard, Rc<VecMemory>, Driver, Driver, u64) {
        use crate::virtio::net::{RECEIVE, TRANSMIT};
        let (mut board, memory) = machine(0, 2, false, timing);
        let sender = bring_up(&mut board, 0, 2)[TRANSMIT];
        let mut receiver = bring_up(&mut board, 1, 2)[RECEIVE];
        // The sender polls for its sent frames, so the only interrupt is the receiver's.
        sender.want_interrupts(&*memory, false);
        let (_, buffers) = receiver.offer(&*memory, &[], &[1526]);
        set_register(&mut board, 1, NOTIFY, RECEIVE as u32);
        (board, memory, sender, receiver, buffers[0])
    }

    #[test]
    fn a_frame_goes_from_one_card_through_the_switch_to_the_other() {
        use crate::virtio::net::TRANSMIT;
        let (mut board, memory, mut sender, mut receiver, buffer) = two_cards(4);
        let sent = broadcast(0, b"who has 10.0.0.2? tell 10.0.0.1 ....");

        board.advance(5_000);
        sender.offer(&*memory, &[&sent], &[]);
        set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);
        // The card has taken the frame: its driver gets the buffer back at once.
        assert_eq!(sender.handed_back(&*memory), [(0, 0)]);

        let due = board.next_deadline_ns().expect("the frame is on its way");
        let took = due - 5_000;
        assert!(
            (detvm_net::DELAY_NS.0..detvm_net::DELAY_NS.0 + detvm_net::DELAY_NS.1).contains(&took)
        );
        board.advance(due - 1);
        assert!(receiver.handed_back(&*memory).is_empty());
        assert!(!board.interrupt_pending());

        // It arrives whole, behind an empty header, with an interrupt on card 1's line.
        board.advance(due);
        assert_eq!(receiver.handed_back(&*memory), [(0, sent.len() as u32)]);
        let mut arrived = vec![0; sent.len()];
        assert!(memory.read(buffer, &mut arrived));
        assert_eq!(arrived[12..], sent[12..]);
        assert_eq!(board.acknowledge_interrupt(), Some(0x3a));
        assert_eq!(board.next_deadline_ns(), None);

        // The switch wrote both moments down.
        let journals = board.journals();
        let packets =
            journals.iter().find(|j| j.name == "packets through the switch").expect("kept");
        assert_eq!(packets.lines.len(), 2);
        assert!(
            packets.lines[0].starts_with("t=5000 port 0 sends 50 bytes"),
            "{}",
            packets.lines[0]
        );
        assert_eq!(packets.lines[1], format!("t={due} packet 0 arrives at port 1"));
        assert_eq!(board.switch().traffic().arrived, 1);
        assert_eq!(board.cards().map(|card| card.traffic().received).collect::<Vec<_>>(), [0, 1]);
    }

    #[test]
    fn how_long_a_frame_takes_follows_the_timing_seed() {
        use crate::virtio::net::TRANSMIT;
        let due = |timing: u64| {
            let (mut board, memory, mut sender, ..) = two_cards(timing);
            board.advance(5_000);
            sender.offer(&*memory, &[&broadcast(0, &[0; 30])], &[]);
            set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);
            board.next_deadline_ns().expect("on its way")
        };
        assert_eq!(due(1), due(1));
        assert_ne!(due(1), due(2));
    }

    /// A relay that keeps what it is given until a test lets it go.
    #[derive(Default)]
    struct HeldRelay {
        held: Rc<RefCell<Vec<u64>>>,
        let_go: Rc<RefCell<bool>>,
    }

    impl PacketRelay for HeldRelay {
        fn hand_over(&mut self, id: u64) {
            self.held.borrow_mut().push(id);
        }

        fn handed_back(&mut self) -> Vec<u64> {
            if *self.let_go.borrow() {
                std::mem::take(&mut *self.held.borrow_mut())
            } else {
                Vec::new()
            }
        }
    }

    #[test]
    fn a_planted_packet_relay_decides_when_a_frame_arrives() {
        use crate::virtio::net::TRANSMIT;
        let (mut board, memory, mut sender, mut receiver, _) = two_cards(4);
        let relay = HeldRelay::default();
        let let_go = Rc::clone(&relay.let_go);
        board.plant_packet_relay(Box::new(relay));

        board.advance(5_000);
        sender.offer(&*memory, &[&broadcast(0, &[0; 30])], &[]);
        set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);

        // The board does not know when the frame comes back, so it keeps looking.
        assert_eq!(board.next_deadline_ns(), Some(5_000 + RELAY_POLL_NS));
        // Long after the switch's own time for it, the frame is still not there.
        board.advance(10_000_000);
        assert!(receiver.handed_back(&*memory).is_empty());
        assert_eq!(board.next_deadline_ns(), Some(10_000_000 + RELAY_POLL_NS));

        // It arrives when the relay says so, which is whenever the host got to it.
        *let_go.borrow_mut() = true;
        board.advance(10_000_001);
        assert_eq!(receiver.handed_back(&*memory).len(), 1);
        assert_eq!(board.next_deadline_ns(), None);
    }

    #[test]
    fn the_entropy_device_fills_a_buffer_at_once_on_its_own_line() {
        // One disk, two cards, then the entropy device: the fourth page, and line 9.
        let (mut board, memory) = machine(1, 2, true, 1);
        let mut driver = bring_up(&mut board, 3, 1)[0];
        let (_, buffers) = driver.offer(&*memory, &[], &[32]);
        set_register(&mut board, 3, NOTIFY, 0);
        assert_eq!(driver.handed_back(&*memory), [(0, 32)]);
        let mut bytes = [0; 32];
        assert!(memory.read(buffers[0], &mut bytes));
        assert_ne!(bytes, [0; 32]);
        assert_eq!(board.entropy().map(Entropy::given), Some(32));
        assert_eq!(board.acknowledge_interrupt(), Some(0x39));
        // Nothing was scheduled for it: the answer took no time.
        assert_eq!(board.next_deadline_ns(), None);
    }

    #[test]
    fn a_board_reads_as_empty_where_it_has_no_device() {
        let (mut board, _) = machine(1, 0, false, 1);
        // The first page is the disk: the magic number of a virtio device.
        assert_eq!(register(&mut board, 0, 0), 0x7472_6976);
        // The second page has nothing behind it: all ones, like any empty place on the bus,
        // which a kernel that looks for a device takes to mean "not there".
        let mut data = [0; 4];
        assert!(board.memory_read(virtio::BASE + virtio::SPAN, &mut data));
        assert_eq!(data, [0xff; 4]);
        // And a board without devices says nothing for the kernel's command line.
        assert_eq!(Devices::none(Seed(0)).kernel_words(), "");
        let three = Devices { cards: 2, entropy: true, ..Devices::none(Seed(0)) };
        assert_eq!(three.count(), 3);
        assert_eq!(three.kernel_words().split_whitespace().count(), 3);
    }

    #[test]
    fn the_guest_ends_the_run_through_the_channel_to_the_monitor() {
        let mut board = PcBoard::new();
        assert_eq!(inb(&mut board, dst::COMMAND), dst::MAGIC);
        assert_eq!(board.exit_code(), None);

        board.advance(1_000);
        for byte in b"ready" {
            out(&mut board, dst::DATA, *byte);
        }
        out(&mut board, dst::COMMAND, dst::command::LOG);
        assert_eq!(board.exit_code(), None, "a line for the log ends nothing");

        board.advance(2_000);
        out(&mut board, dst::DATA, 3);
        out(&mut board, dst::COMMAND, dst::command::EXIT);
        assert_eq!(board.exit_code(), Some(3));

        let journals = board.journals();
        let said =
            journals.iter().find(|j| j.name == "what the guest told the monitor").expect("kept");
        assert_eq!(said.lines, ["t=1000 log ready", "t=2000 exit 3"]);
    }

    #[test]
    fn every_device_has_its_piece_of_the_state_and_the_piece_moves_with_it() {
        let (mut board, memory) = machine(1, 2, true, 1);
        let names: Vec<&str> = board.state().iter().map(|part| part.name).collect();
        for name in [
            "channel to the monitor",
            "disk 0",
            "network card 0",
            "network card 1",
            "entropy device",
            "switch",
        ] {
            assert!(names.contains(&name), "no piece called `{name}` in {names:?}");
        }
        let piece = |board: &PcBoard, name: &str| -> Vec<u8> {
            let state = board.state();
            let part = state.iter().find(|part| part.name == name).expect("named above");
            part.bytes.clone()
        };

        // A request to the disk moves the disk's piece, and no card's.
        let (disk, card) = (piece(&board, "disk 0"), piece(&board, "network card 0"));
        let mut driver = bring_up(&mut board, 0, 1)[0];
        driver.offer(&*memory, &[&disk_request(0, 0)], &[512, 1]);
        set_register(&mut board, 0, NOTIFY, 0);
        assert_ne!(piece(&board, "disk 0"), disk);
        assert_eq!(piece(&board, "network card 0"), card);

        // A word to the monitor moves the channel's piece.
        let channel = piece(&board, "channel to the monitor");
        out(&mut board, dst::COMMAND, dst::command::SETUP_COMPLETE);
        assert_ne!(piece(&board, "channel to the monitor"), channel);
    }
    // ---- Milestone M7: a board saved and put back ------------------------------------------

    /// A copy of `memory` that shares nothing with it: the memory of another VM that
    /// started from the same content.
    fn copy_of(memory: &VecMemory) -> Rc<VecMemory> {
        let copy = Rc::new(VecMemory::new(MEMORY_LEN));
        assert!(copy.write(0, &memory.to_vec()));
        copy
    }

    /// The whole of a memory.
    fn all_of(memory: &VecMemory) -> Vec<u8> {
        memory.to_vec()
    }

    #[test]
    fn a_saved_state_can_go_to_another_thread() {
        fn plain<T: Send + Sync + 'static>() {}
        plain::<BoardState>();
    }

    #[test]
    fn a_board_put_back_answers_the_disk_request_that_was_on_its_way() {
        // A read is on its way, and the timer is counting.
        let (mut board, mut driver, memory, due) = one_read(7, 1_000);
        out(&mut board, 0x43, 0x34);
        out(&mut board, 0x40, 0x00);
        out(&mut board, 0x40, 0x10);
        let saved = board.save();
        let memory_then = all_of(&memory);
        let next_then = board.next_deadline_ns();
        assert_eq!(saved.now_ns(), 1_000);
        assert_eq!(board.save(), saved, "saving changes nothing");

        // The first time through: the answer arrives, and the board goes on a while.
        let finish = |board: &mut PcBoard, driver: &mut Driver, memory: &VecMemory| {
            board.advance(due);
            let back = driver.handed_back(memory);
            board.advance(due + 3_000_000);
            (back, board.state(), board.next_deadline_ns())
        };
        let mut first_driver = driver;
        let first = finish(&mut board, &mut first_driver, &memory);
        assert_eq!(first.0, [(0, 513)]);
        assert_ne!(board.save(), saved);

        // Put back, with memory put back too, it does the same again.
        board.restore(&saved);
        assert!(memory.write(0, &memory_then));
        assert_eq!(board.save(), saved);
        assert_eq!(board.next_deadline_ns(), next_then);
        // The driver is the guest's side: in a machine it comes back with the guest's
        // memory. Here it is a copy from before.
        let mut second_driver = driver;
        let again = finish(&mut board, &mut second_driver, &memory);
        assert_eq!(again, first);

        // And so does a new board made from the state, over a memory of its own.
        let other_memory = copy_of(&memory);
        assert!(other_memory.write(0, &memory_then));
        let mut other = PcBoard::from_state(Some(other_memory.clone()), &saved);
        assert_eq!(other.save(), saved);
        let branch = finish(&mut other, &mut driver, &other_memory);
        assert_eq!(branch, first);
        assert_eq!(all_of(&other_memory), all_of(&memory));
    }

    #[test]
    fn a_board_put_back_delivers_the_frame_that_was_on_its_way_once() {
        use crate::virtio::net::TRANSMIT;
        let (mut board, memory, mut sender, mut receiver, _) = two_cards(4);
        let sent = broadcast(0, b"who has 10.0.0.2? tell 10.0.0.1 ....");
        board.advance(5_000);
        sender.offer(&*memory, &[&sent], &[]);
        set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);
        let due = board.next_deadline_ns().expect("the frame is on its way");

        let saved = board.save();
        let memory_then = all_of(&memory);
        let receiver_then = receiver;

        board.advance(due);
        assert_eq!(receiver.handed_back(&*memory), [(0, sent.len() as u32)]);
        let first = (board.state(), board.journals(), all_of(&memory));
        assert_eq!(board.next_deadline_ns(), None);

        // Back to the moment the frame was in the switch: it arrives again, once, at the
        // same time, and the journal has it once.
        board.restore(&saved);
        assert!(memory.write(0, &memory_then));
        let mut receiver = receiver_then;
        assert_eq!(board.next_deadline_ns(), Some(due));
        board.advance(due - 1);
        assert!(receiver.handed_back(&*memory).is_empty());
        board.advance(due);
        assert_eq!(receiver.handed_back(&*memory), [(0, sent.len() as u32)]);
        assert_eq!((board.state(), board.journals(), all_of(&memory)), first);
        assert_eq!(board.next_deadline_ns(), None);
    }

    #[test]
    fn a_branch_with_seeds_of_its_own_draws_other_numbers_from_there_on() {
        let (board, memory) = machine(1, 2, true, 3);
        let saved = board.save();
        let from = |state: &BoardState| PcBoard::from_state(Some(copy_of(&memory)), state).save();
        assert_eq!(from(&saved), saved, "the same state is the same board");
        let other = saved.clone().reseeded(Seed(99), Seed(98));
        assert_ne!(other, saved);
        assert_eq!(saved.clone().reseeded(Seed(99), Seed(98)), other);
        assert_ne!(saved.clone().reseeded(Seed(100), Seed(98)), other);
        assert_ne!(saved.clone().reseeded(Seed(99), Seed(97)), other);

        // The pieces that hold a generator are the pieces that differ.
        let (before, after) =
            (board.state(), PcBoard::from_state(None, &saved.reseeded(Seed(99), Seed(98))).state());
        let differing: Vec<&str> = before
            .iter()
            .zip(&after)
            .filter(|(one, two)| one != two)
            .map(|(one, _)| one.name)
            .collect();
        assert_eq!(differing, ["channel to the monitor", "disk 0", "entropy device", "switch"]);
    }

    #[test]
    fn a_state_without_its_timer_leaves_the_timer_where_it_is() {
        let mut board = booted();
        let saved = board.save();
        board.advance(7_000_000);
        // The timer has gone on. Put back whole, it has not.
        let moved_on = board.state();
        let mut whole = PcBoard::from_state(None, &board.save());
        whole.restore(&saved);
        assert_eq!(whole.save(), saved);

        let leaky = saved.clone().without_timer(&board);
        board.restore(&leaky);
        let differing: Vec<&str> = board
            .state()
            .iter()
            .zip(PcBoard::from_state(None, &saved).state().iter())
            .filter(|(one, two)| one != two)
            .map(|(one, _)| one.name)
            .collect();
        assert_eq!(differing, ["timer chip"]);
        assert_ne!(board.state(), moved_on);
    }

    // ---- Faults (milestone M9) ----------------------------------------------------------

    fn fault(line: &str) -> Fault {
        Fault::parse(line).expect("a line of a schedule")
    }

    /// What the board's journal of faults holds.
    fn broke(board: &PcBoard) -> Vec<String> {
        board.broke().to_vec()
    }

    fn piece(board: &PcBoard, name: &str) -> Option<StatePart> {
        board.state().into_iter().find(|part| part.name == name)
    }

    /// Sends the monitor's port a command with no message and returns the reply.
    fn ask(board: &mut PcBoard, command: u8) -> Vec<u8> {
        out(board, dst::COMMAND, command);
        let len = inb(board, dst::REPLY_LEN);
        (0..len).map(|_| inb(board, dst::DATA)).collect()
    }

    #[test]
    fn a_fault_begins_and_ends_at_its_time_and_the_journal_says_so() {
        let (mut board, _memory) = machine(1, 2, false, 1);
        let quiet = piece(&board, "switch");
        board.plant(&[fault("at 1ms net drop 100% for 2ms"), fault("at 2ms disk 0 full for 1ms")]);
        assert_eq!(board.planted().len(), 2);
        assert_eq!(board.next_deadline_ns(), Some(1_000_000));

        board.advance(999_999);
        assert!(broke(&board).is_empty());
        assert_eq!(piece(&board, "switch"), quiet);

        board.advance(1_000_000);
        assert_eq!(broke(&board), ["t=1000000 net drop 100% for 2ms"]);
        assert_ne!(piece(&board, "switch"), quiet, "the switch has the fault on");
        assert_eq!(board.next_deadline_ns(), Some(2_000_000));

        board.advance(2_000_000);
        board.advance(3_000_000);
        assert_eq!(
            broke(&board)[1..],
            [
                "t=2000000 disk 0 full for 1ms",
                "t=3000000 over: net drop 100% for 2ms",
                "t=3000000 over: disk 0 full for 1ms",
            ]
        );
        assert_eq!(board.next_deadline_ns(), None, "nothing else is planted");
        // The journal is one of the board's journals, by name.
        let journals = board.journals();
        let named = journals.iter().find(|j| j.name == BROKE).expect("kept");
        assert_eq!(named.lines, broke(&board));
    }

    #[test]
    fn a_fault_whose_time_has_passed_begins_at_once_and_one_for_no_device_does_nothing() {
        let (mut board, _memory) = machine(1, 0, false, 1);
        board.advance(5_000_000);
        board.plant(&[fault("at 1ms disk 3 full for 1ms"), fault("at 1ms net drop 10% for 1ms")]);
        board.advance(5_000_000);
        assert_eq!(
            broke(&board),
            [
                "t=5000000 disk 3 full for 1ms: the machine has no such disk",
                "t=5000000 net drop 10% for 1ms: the machine has no network",
                "t=5000000 over: disk 3 full for 1ms",
                "t=5000000 over: net drop 10% for 1ms",
            ]
        );
    }

    #[test]
    fn a_frame_sent_into_a_dropping_switch_is_lost_and_the_next_one_arrives() {
        use crate::virtio::net::TRANSMIT;
        let (mut board, memory, mut sender, mut receiver, _) = two_cards(4);
        board.plant(&[fault("at 1us net drop 100% for 1ms")]);
        board.advance(5_000);
        sender.offer(&*memory, &[&broadcast(0, &[1; 30])], &[]);
        set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);
        assert_eq!(board.switch().traffic().lost, 1);
        // Nothing is on its way: the next thing due is the end of the fault.
        assert_eq!(board.next_deadline_ns(), Some(1_001_000));

        board.advance(1_001_000);
        sender.offer(&*memory, &[&broadcast(0, &[2; 30])], &[]);
        set_register(&mut board, 0, NOTIFY, TRANSMIT as u32);
        let due = board.next_deadline_ns().expect("this one is on its way");
        board.advance(due);
        assert_eq!(receiver.handed_back(&*memory).len(), 1);
        assert_eq!(board.switch().traffic().lost, 1);
    }

    #[test]
    fn a_request_to_a_disk_that_fails_every_request_comes_back_as_an_error() {
        let (mut board, memory) = machine(1, 0, false, 7);
        let mut driver = bring_up(&mut board, 0, 1)[0];
        board.plant(&[fault("at 0 disk 0 errors 100% for 1s")]);
        board.advance(1_000);
        let (_, buffers) = driver.offer(&*memory, &[&disk_request(0, 0)], &[512, 1]);
        set_register(&mut board, 0, NOTIFY, 0);
        let due = board.next_deadline_ns().expect("an error is an answer too");
        board.advance(due);
        assert_eq!(driver.handed_back(&*memory).len(), 1);
        let mut said = [0xee];
        assert!(memory.read(buffers[1], &mut said));
        // 1 is the verdict of a request that failed.
        assert_eq!(said, [1]);
        assert_eq!(board.disks().next().map(|disk| disk.served().faulted), Some(1));
    }

    #[test]
    fn faults_of_the_guests_own_become_orders_for_its_agent_in_the_order_of_their_times() {
        let (mut board, _memory) = machine(0, 0, false, 1);
        board.plant(&[
            fault("at 3ms memory 0 8M"),
            fault("at 1ms kill 0"),
            fault("at 2ms pause 1 for 3ms"),
        ]);
        board.advance(2_500_000);
        assert_eq!(board.dst.orders_waiting(), 2);
        assert_eq!(ask(&mut board, dst::command::ORDERS), b"kill 0");
        board.advance(6_000_000);
        let mut orders = Vec::new();
        loop {
            let order = ask(&mut board, dst::command::ORDERS);
            if order.is_empty() {
                break;
            }
            orders.push(String::from_utf8(order).expect("text"));
        }
        assert_eq!(orders, ["pause 1", "memory 0 8388608", "resume 1"]);
    }

    #[test]
    fn faults_of_the_clock_become_orders_for_the_run_loop() {
        let (mut board, _memory) = machine(0, 0, false, 1);
        board.plant(&[fault("at 1ms clock rate 2/1 for 1ms"), fault("at 3ms clock jump 5s")]);
        assert_eq!(board.clock_order(), None);
        board.advance(1_000_000);
        assert_eq!(board.clock_order(), Some(ClockOrder::Rate { ns: 2, per: 1 }));
        assert_eq!(board.clock_order(), None, "an order is handed over once");
        board.advance(2_000_000);
        assert_eq!(board.clock_order(), Some(ClockOrder::Rate { ns: 1, per: 1 }));
        assert_eq!(board.jumped_ns(), 0);
        board.advance(3_000_000);
        assert_eq!(board.clock_order(), Some(ClockOrder::Jump { ns: 5_000_000_000 }));
        assert_eq!(board.jumped_ns(), 5_000_000_000);
    }

    #[test]
    fn a_power_cut_leaves_the_devices_of_a_cold_machine_and_what_is_outside_it() {
        let (mut board, memory) = machine(1, 2, true, 7);
        // A board nobody has touched: its chips are as they are at power-on.
        let fresh = |name: &str| piece(&PcBoard::new(), name);
        let mut driver = bring_up(&mut board, 0, 1)[0];
        // The timer counts, the guest has said something, and a write is on its way.
        out(&mut board, 0x43, 0x34);
        out(&mut board, 0x40, 0xa5);
        out(&mut board, 0x40, 0x12);
        out(&mut board, 0x3f8, b'x');
        board.advance(1_000);
        driver.offer(&*memory, &[&disk_request(1, 0), &[0x5a; 512]], &[1]);
        set_register(&mut board, 0, NOTIFY, 0);
        board.plant(&[fault("at 2us power cut for 3ms"), fault("at 1s net drop 5% for 1s")]);
        assert!(!board.power_lost());
        assert_eq!(board.power_cycle(), None, "the power has not gone");

        board.advance(2_000);
        assert!(board.power_lost());
        assert_eq!(board.power_cycle(), Some(3_000_000));

        assert!(!board.power_lost());
        assert_eq!((board.power_cuts(), board.dst.power_cuts()), (1, 1));
        assert_eq!(board.power_cycle(), None, "a cut is made good once");
        // The devices are a new machine's.
        for name in ["timer chip", "interrupt controller", "date clock"] {
            assert_eq!(piece(&board, name), fresh(name), "{name}");
        }
        // The device's status register, which a driver sets as it comes up.
        assert_eq!(register(&mut board, 0, 0x070), 0);
        assert!(!board.interrupt_pending());
        // The disk's answer and the timer's tick are gone. The fault to come is not.
        assert_eq!(board.next_deadline_ns(), Some(1_000_000_000));
        // What is outside the machine is as it was: the console's text, the journals.
        assert_eq!(board.console(), b"x");
        let journal = broke(&board);
        assert_eq!(journal[0], "t=2000 power cut for 3ms");
        assert!(
            journal[1].starts_with("t=2000 disk 0: 1 writes were not durable: "),
            "{}",
            journal[1]
        );
        assert_eq!(journal.len(), 2);
        assert_eq!(
            board.dst.journal().to_vec().last().map(String::as_str),
            Some("t=2000 power cut 1")
        );
    }

    #[test]
    fn only_a_board_with_faults_has_a_piece_of_state_for_them() {
        let (mut board, _memory) = machine(1, 2, false, 1);
        assert_eq!(piece(&board, "faults"), None);
        board.plant(&[fault("at 1ms net delay 2ms for 1ms")]);
        let planted = piece(&board, "faults").expect("now there is one");
        // The piece follows what the faults do.
        board.advance(1_000_000);
        assert_ne!(piece(&board, "faults"), Some(planted));
        // Another schedule is another state from the start.
        let (mut other, _memory) = machine(1, 2, false, 1);
        other.plant(&[fault("at 1ms net delay 3ms for 1ms")]);
        other.advance(1_000_000);
        assert_ne!(piece(&other, "faults"), piece(&board, "faults"));
    }

    #[test]
    fn a_board_put_back_has_its_faults_to_come_and_the_ones_that_are_on() {
        let (mut board, memory) = machine(1, 2, false, 1);
        board.plant(&[
            fault("at 1ms net drop 50% for 4ms"),
            fault("at 2ms clock jump 1s"),
            fault("at 3ms kill 0"),
            fault("at 6ms power cut"),
        ]);
        board.advance(1_500_000);
        let saved = board.save();

        let finish = |board: &mut PcBoard| {
            let mut orders = Vec::new();
            for now_ns in [2_000_000, 3_000_000, 5_000_000, 6_000_000] {
                board.advance(now_ns);
                orders.extend(board.clock_order());
            }
            let cycled = board.power_cycle();
            (orders, cycled, broke(board), board.dst.orders_waiting(), board.state())
        };
        let first = finish(&mut board);
        assert_eq!(first.0, [ClockOrder::Jump { ns: 1_000_000_000 }]);
        assert_eq!((first.1, first.3), (Some(detvm_core::faults::POWER_OFF_NS), 0));
        assert_eq!(first.2.len(), 6, "{:?}", first.2);

        board.restore(&saved);
        assert_eq!(board.save(), saved);
        // The fault of 1 ms began when the board first heard of the time, at 1.5.
        assert_eq!(broke(&board), ["t=1500000 net drop 50% for 4ms"]);
        assert_eq!(finish(&mut board), first);
        // A new board made from the state does the same.
        let mut other = PcBoard::from_state(Some(copy_of(&memory)), &saved);
        assert_eq!(finish(&mut other), first);
    }

    #[test]
    fn a_state_with_faults_planted_in_it_is_the_state_of_a_board_they_were_planted_in() {
        let (mut board, memory) = machine(1, 2, false, 1);
        board.plant(&[fault("at 1ms net drop 50% for 4ms")]);
        board.advance(2_000_000);
        let saved = board.save();
        let more = [fault("at 3ms power cut"), fault("at 4ms disk 0 slow 5 for 1ms")];

        let branch = PcBoard::from_state(Some(copy_of(&memory)), &saved.clone().planted(&more));
        board.plant(&more);
        assert_eq!(branch.save(), board.save());
        assert_eq!(branch.planted().len(), 3);
        assert_eq!(branch.next_deadline_ns(), Some(3_000_000));
        // And the state it was made from is untouched.
        assert_eq!(PcBoard::from_state(None, &saved).planted().len(), 1);
    }
}
