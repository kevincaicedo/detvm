//! virtio devices behind memory-mapped registers.
//!
//! virtio is the standard way for a guest to talk to devices that exist only in software.
//! Every device has the same two parts:
//!
//! - **A page of registers** at a fixed address ([`Transport`]). Through them the guest
//!   finds out what the device is, agrees on features with it, says where its queues are,
//!   and tells the device to look at a queue. A read or a write of a register is an exit.
//! - **Queues** in the guest's own memory ([`queue`]), through which the requests and the
//!   answers travel with no exit at all.
//!
//! What a request means is the device's own business: [`entropy`], [`block`], [`net`].
//!
//! There is no bus to find the devices on. The monitor names each one on the kernel's
//! command line ([`kernel_words`]), as Firecracker does.
//!
//! The registers are the "virtio over MMIO" transport, version 2, of the virtio
//! specification (section 4.2).

pub mod block;
pub mod entropy;
pub mod net;
pub mod queue;

use detvm_core::StateBytes;

use queue::{QUEUE_MAX, Queue};

/// The guest physical address of the first device's registers.
pub const BASE: u64 = 0xD000_0000;
/// How much address space each device gets: one page.
pub const SPAN: u64 = 0x1000;
/// The interrupt line of each device, by its place among the devices. These are the lines
/// of the two interrupt controllers that nothing else on the board uses. Lines 7 and 15 are
/// left out: a controller reports its own mistakes on them.
pub const IRQS: [u8; 8] = [5, 10, 11, 9, 3, 6, 12, 14];
/// The most devices a board can have: one interrupt line each.
pub const MAX_DEVICES: usize = IRQS.len();

/// The words that tell a kernel where `count` devices are, for its command line. Device 0
/// is `virtio_mmio.device=4K@0xd0000000:5`: a page of registers at that address, on
/// interrupt line 5.
#[must_use]
pub fn kernel_words(count: usize) -> String {
    let words: Vec<String> = (0..count.min(MAX_DEVICES))
        .map(|index| {
            let addr = BASE + SPAN * index as u64;
            format!("virtio_mmio.device=4K@{addr:#x}:{}", IRQS[index])
        })
        .collect();
    words.join(" ")
}

/// Register offsets (virtio specification, table 4.1).
mod register {
    pub const MAGIC: u64 = 0x000;
    pub const VERSION: u64 = 0x004;
    pub const DEVICE_ID: u64 = 0x008;
    pub const VENDOR_ID: u64 = 0x00c;
    pub const DEVICE_FEATURES: u64 = 0x010;
    pub const DEVICE_FEATURES_SEL: u64 = 0x014;
    pub const DRIVER_FEATURES: u64 = 0x020;
    pub const DRIVER_FEATURES_SEL: u64 = 0x024;
    pub const QUEUE_SEL: u64 = 0x030;
    pub const QUEUE_NUM_MAX: u64 = 0x034;
    pub const QUEUE_NUM: u64 = 0x038;
    pub const QUEUE_READY: u64 = 0x044;
    pub const QUEUE_NOTIFY: u64 = 0x050;
    pub const INTERRUPT_STATUS: u64 = 0x060;
    pub const INTERRUPT_ACK: u64 = 0x064;
    pub const STATUS: u64 = 0x070;
    pub const QUEUE_DESC_LOW: u64 = 0x080;
    pub const QUEUE_DESC_HIGH: u64 = 0x084;
    pub const QUEUE_DRIVER_LOW: u64 = 0x090;
    pub const QUEUE_DRIVER_HIGH: u64 = 0x094;
    pub const QUEUE_DEVICE_LOW: u64 = 0x0a0;
    pub const QUEUE_DEVICE_HIGH: u64 = 0x0a4;
    pub const CONFIG_GENERATION: u64 = 0x0fc;
    /// Where the device's own configuration starts.
    pub const CONFIG: u64 = 0x100;
}

/// The offset in a device's page where its own configuration starts.
pub const CONFIG: u64 = register::CONFIG;

/// "virt", lowest byte first: how a driver knows there is a virtio device here.
const MAGIC: u32 = 0x7472_6976;
/// The version of the register layout: 2, the one of virtio 1.0 and later.
const VERSION: u32 = 2;
/// The device's maker. Nothing looks at it. "DTVM", lowest byte first.
const VENDOR: u32 = 0x4d56_5444;

/// Feature bit 32: the device follows virtio 1.0 or later. A driver must accept it.
pub const VERSION_1: u64 = 1 << 32;

/// Status bits the driver sets as it brings a device up (specification, section 2.1).
mod status {
    /// The driver has agreed the features. Past this point they are fixed.
    pub const FEATURES_OK: u32 = 8;
    /// The driver is ready: the device may use its queues.
    pub const DRIVER_OK: u32 = 4;
    /// The device has met something it cannot recover from, and wants a reset.
    pub const NEEDS_RESET: u32 = 0x40;
}

/// Interrupt cause: the device handed a buffer back.
const INTERRUPT_USED: u32 = 1;
/// Interrupt cause: the device's configuration changed, which here means it wants a reset.
const INTERRUPT_CONFIG: u32 = 2;

/// What a write to a register asks the device itself to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    /// Nothing: the register belongs to the transport.
    Nothing,
    /// The driver has put something on this queue. Look at it.
    Notify(usize),
    /// The driver reset the device. Forget every request.
    Reset,
}

/// The registers every virtio device has, and its queues.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transport {
    /// What kind of device this is: 1 a network card, 2 a disk, 4 a source of entropy.
    device_id: u32,
    /// The features the device offers.
    features: u64,
    /// Which half of the offered features the driver reads next.
    features_sel: u32,
    /// The features the driver accepted.
    driver_features: u64,
    /// Which half of its features the driver writes next.
    driver_features_sel: u32,
    /// The queue the queue registers speak of.
    queue_sel: u32,
    /// The device's queues.
    pub queues: Vec<Queue>,
    /// Why the device is interrupting, as bits. The interrupt line is high while any is set.
    interrupt_status: u32,
    /// How far the driver has brought the device up.
    status: u32,
}

impl Transport {
    /// The registers of a device of kind `device_id` that offers `features` (the mark of
    /// virtio 1.0 is added) and has `queues` queues.
    #[must_use]
    pub fn new(device_id: u32, features: u64, queues: usize) -> Self {
        Self {
            device_id,
            features: features | VERSION_1,
            features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            queues: vec![Queue::default(); queues],
            interrupt_status: 0,
            status: 0,
        }
    }

    /// The queue the queue registers speak of now, when there is such a queue.
    fn selected(&mut self) -> Option<&mut Queue> {
        self.queues.get_mut(usize::try_from(self.queue_sel).ok()?)
    }

    /// The guest reads the register at `offset` of the device's page.
    #[must_use]
    pub fn read(&self, offset: u64) -> u32 {
        match offset {
            register::MAGIC => MAGIC,
            register::VERSION => VERSION,
            register::DEVICE_ID => self.device_id,
            register::VENDOR_ID => VENDOR,
            register::DEVICE_FEATURES => match self.features_sel {
                0 => self.features as u32,
                1 => (self.features >> 32) as u32,
                _ => 0,
            },
            register::QUEUE_NUM_MAX => {
                let exists = usize::try_from(self.queue_sel).is_ok_and(|q| q < self.queues.len());
                if exists { u32::from(QUEUE_MAX) } else { 0 }
            }
            register::QUEUE_READY => usize::try_from(self.queue_sel)
                .ok()
                .and_then(|queue| self.queues.get(queue))
                .map_or(0, |queue| u32::from(queue.ready)),
            register::INTERRUPT_STATUS => self.interrupt_status,
            register::STATUS => self.status,
            register::CONFIG_GENERATION => 0,
            // A register that is write-only, or not there.
            _ => 0,
        }
    }

    /// The guest writes `value` to the register at `offset`.
    pub fn write(&mut self, offset: u64, value: u32) -> Wrote {
        // The two halves of an address arrive in two writes.
        let low = |old: u64| (old & !0xffff_ffff) | u64::from(value);
        let high = |old: u64| (old & 0xffff_ffff) | (u64::from(value) << 32);
        match offset {
            register::DEVICE_FEATURES_SEL => self.features_sel = value,
            register::DRIVER_FEATURES_SEL => self.driver_features_sel = value,
            register::DRIVER_FEATURES => match self.driver_features_sel {
                0 => self.driver_features = low(self.driver_features),
                1 => self.driver_features = high(self.driver_features),
                _ => {}
            },
            register::QUEUE_SEL => self.queue_sel = value,
            register::QUEUE_NUM => {
                if let Some(queue) = self.selected() {
                    // A size the device cannot hold leaves the queue unusable, which the
                    // driver finds out when nothing comes back.
                    queue.size =
                        u16::try_from(value).ok().filter(|size| *size <= QUEUE_MAX).unwrap_or(0);
                }
            }
            register::QUEUE_READY => {
                if let Some(queue) = self.selected() {
                    queue.ready = value & 1 == 1;
                }
            }
            register::QUEUE_NOTIFY => {
                if let Ok(queue) = usize::try_from(value)
                    && queue < self.queues.len()
                    && self.driver_ok()
                {
                    return Wrote::Notify(queue);
                }
            }
            register::INTERRUPT_ACK => self.interrupt_status &= !value,
            register::STATUS => {
                // Writing zero resets the device.
                if value == 0 {
                    self.reset();
                    return Wrote::Reset;
                }
                let mut wanted = value;
                // The driver may accept only what was offered, and must accept virtio 1.0.
                // Otherwise the device does not confirm, and the driver gives up.
                let acceptable = self.driver_features & !self.features == 0
                    && self.driver_features & VERSION_1 != 0;
                if wanted & status::FEATURES_OK != 0 && !acceptable {
                    wanted &= !status::FEATURES_OK;
                }
                // What the device has set stays set until a reset.
                self.status = wanted | (self.status & status::NEEDS_RESET);
            }
            register::QUEUE_DESC_LOW => {
                if let Some(queue) = self.selected() {
                    queue.descriptors = low(queue.descriptors);
                }
            }
            register::QUEUE_DESC_HIGH => {
                if let Some(queue) = self.selected() {
                    queue.descriptors = high(queue.descriptors);
                }
            }
            register::QUEUE_DRIVER_LOW => {
                if let Some(queue) = self.selected() {
                    queue.available = low(queue.available);
                }
            }
            register::QUEUE_DRIVER_HIGH => {
                if let Some(queue) = self.selected() {
                    queue.available = high(queue.available);
                }
            }
            register::QUEUE_DEVICE_LOW => {
                if let Some(queue) = self.selected() {
                    queue.used = low(queue.used);
                }
            }
            register::QUEUE_DEVICE_HIGH => {
                if let Some(queue) = self.selected() {
                    queue.used = high(queue.used);
                }
            }
            // A register that is read-only, or not there.
            _ => {}
        }
        Wrote::Nothing
    }

    /// Back to the state before any driver touched the device.
    fn reset(&mut self) {
        *self = Self::new(self.device_id, self.features, self.queues.len());
    }

    /// Whether the driver has finished bringing the device up. Before that the device must
    /// not touch its queues.
    #[must_use]
    pub fn driver_ok(&self) -> bool {
        self.status & status::DRIVER_OK != 0 && self.status & status::NEEDS_RESET == 0
    }

    /// Whether the driver accepted `feature` (one bit).
    #[must_use]
    pub fn accepted(&self, feature: u64) -> bool {
        self.driver_features & feature != 0
    }

    /// The device handed a buffer back and the driver wants to hear of it: the interrupt
    /// line goes high, and stays high until the driver acknowledges.
    pub fn interrupt(&mut self) {
        self.interrupt_status |= INTERRUPT_USED;
    }

    /// Whether the device's interrupt line is high.
    #[must_use]
    pub fn interrupting(&self) -> bool {
        self.interrupt_status != 0
    }

    /// The device met something in the guest's tables it cannot make sense of. It stops
    /// using its queues and tells the driver it wants a reset.
    pub fn fail(&mut self) {
        if self.status & status::NEEDS_RESET == 0 {
            self.status |= status::NEEDS_RESET;
            self.interrupt_status |= INTERRUPT_CONFIG;
        }
    }

    /// Whether the device has given up on its driver: see [`Transport::fail`].
    #[must_use]
    pub fn failed(&self) -> bool {
        self.status & status::NEEDS_RESET != 0
    }

    /// The registers and queues for the state hash.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = StateBytes::new()
            .name("kind of device")
            .u64(u64::from(self.device_id))
            .name("features offered")
            .u64(self.features)
            .name("half of the offered features selected")
            .u64(u64::from(self.features_sel))
            .name("features accepted")
            .u64(self.driver_features)
            .name("half of the accepted features selected")
            .u64(u64::from(self.driver_features_sel))
            .name("queue selected")
            .u64(u64::from(self.queue_sel))
            .name("interrupt causes")
            .u64(u64::from(self.interrupt_status))
            .name("status")
            .u64(u64::from(self.status));
        for (index, queue) in self.queues.iter().enumerate() {
            bytes = queue.state(bytes, &format!("queue {index}"));
        }
        bytes
    }
}

/// A driver bringing a device up through its registers, for tests: the steps of the
/// specification's section 3.1.
#[cfg(test)]
pub(crate) fn bring_up(transport: &mut Transport, drivers: &[queue::driver::Driver]) {
    assert_eq!(transport.write(register::STATUS, 0), Wrote::Reset);
    bring_up_through(
        &mut |offset, value| match value {
            Some(value) => {
                transport.write(offset, value);
                0
            }
            None => transport.read(offset),
        },
        drivers,
    );
    assert!(transport.driver_ok());
}

/// The same steps through any way of reaching a device's registers: `register(offset,
/// None)` reads one, and `register(offset, Some(value))` writes one. A test of the board
/// brings its devices up with this, through the addresses a guest would use.
#[cfg(test)]
pub(crate) fn bring_up_through(
    register: &mut dyn FnMut(u64, Option<u32>) -> u32,
    drivers: &[queue::driver::Driver],
) {
    assert_eq!(register(register::MAGIC, None), MAGIC);
    register(register::STATUS, Some(0));
    register(register::STATUS, Some(1));
    register(register::STATUS, Some(1 | 2));
    // Accept everything that is offered.
    for half in 0..2 {
        register(register::DEVICE_FEATURES_SEL, Some(half));
        let offered = register(register::DEVICE_FEATURES, None);
        register(register::DRIVER_FEATURES_SEL, Some(half));
        register(register::DRIVER_FEATURES, Some(offered));
    }
    register(register::STATUS, Some(1 | 2 | status::FEATURES_OK));
    assert_ne!(register(register::STATUS, None) & status::FEATURES_OK, 0);
    for (index, driver) in drivers.iter().enumerate() {
        register(register::QUEUE_SEL, Some(index as u32));
        assert_eq!(register(register::QUEUE_NUM_MAX, None), u32::from(QUEUE_MAX));
        register(register::QUEUE_NUM, Some(u32::from(driver.size)));
        register(register::QUEUE_DESC_LOW, Some(driver.descriptors as u32));
        register(register::QUEUE_DESC_HIGH, Some((driver.descriptors >> 32) as u32));
        register(register::QUEUE_DRIVER_LOW, Some(driver.available as u32));
        register(register::QUEUE_DRIVER_HIGH, Some((driver.available >> 32) as u32));
        register(register::QUEUE_DEVICE_LOW, Some(driver.used as u32));
        register(register::QUEUE_DEVICE_HIGH, Some((driver.used >> 32) as u32));
        register(register::QUEUE_READY, Some(1));
    }
    register(register::STATUS, Some(1 | 2 | status::FEATURES_OK | status::DRIVER_OK));
    assert_ne!(register(register::STATUS, None) & status::DRIVER_OK, 0);
}

/// The register a driver writes to when it has seen an interrupt, with the bits it saw.
#[cfg(test)]
pub(crate) const INTERRUPT_ACK: u64 = register::INTERRUPT_ACK;

/// The register a driver writes a queue's number to when it has put something on it.
#[cfg(test)]
pub(crate) const NOTIFY: u64 = register::QUEUE_NOTIFY;

#[cfg(test)]
mod tests {
    use super::queue::driver::Driver;
    use super::*;

    #[test]
    fn the_command_line_words_name_each_device_page_and_line() {
        assert_eq!(kernel_words(0), "");
        assert_eq!(
            kernel_words(3),
            "virtio_mmio.device=4K@0xd0000000:5 virtio_mmio.device=4K@0xd0001000:10 \
             virtio_mmio.device=4K@0xd0002000:11"
        );
        // No device shares a line, and none uses a line the board has given away: the
        // timer's 0, the cascade's 2, the serial port's 4.
        let mut lines = IRQS.to_vec();
        lines.sort_unstable();
        lines.dedup();
        assert_eq!(lines.len(), IRQS.len());
        assert!(IRQS.iter().all(|line| ![0, 1, 2, 4, 8, 13].contains(line) && *line < 16));
        assert_eq!(kernel_words(100).split(' ').count(), MAX_DEVICES);
    }

    #[test]
    fn a_driver_finds_the_device_and_reads_its_features_in_two_halves() {
        let mut transport = Transport::new(2, 0b1010, 1);
        assert_eq!(transport.read(register::MAGIC), 0x7472_6976);
        assert_eq!(transport.read(register::VERSION), 2);
        assert_eq!(transport.read(register::DEVICE_ID), 2);
        transport.write(register::DEVICE_FEATURES_SEL, 0);
        assert_eq!(transport.read(register::DEVICE_FEATURES), 0b1010);
        transport.write(register::DEVICE_FEATURES_SEL, 1);
        assert_eq!(transport.read(register::DEVICE_FEATURES), 1, "bit 32: virtio 1.0");
        transport.write(register::DEVICE_FEATURES_SEL, 2);
        assert_eq!(transport.read(register::DEVICE_FEATURES), 0);
    }

    #[test]
    fn features_the_device_did_not_offer_are_not_confirmed() {
        // Accepting a feature that was never offered.
        let mut transport = Transport::new(2, 0b10, 1);
        transport.write(register::DRIVER_FEATURES_SEL, 0);
        transport.write(register::DRIVER_FEATURES, 0b110);
        transport.write(register::DRIVER_FEATURES_SEL, 1);
        transport.write(register::DRIVER_FEATURES, 1);
        transport.write(register::STATUS, 1 | 2 | status::FEATURES_OK);
        assert_eq!(transport.read(register::STATUS) & status::FEATURES_OK, 0);

        // Leaving out virtio 1.0: a driver of the old layout.
        let mut transport = Transport::new(2, 0b10, 1);
        transport.write(register::DRIVER_FEATURES_SEL, 0);
        transport.write(register::DRIVER_FEATURES, 0b10);
        transport.write(register::STATUS, 1 | 2 | status::FEATURES_OK);
        assert_eq!(transport.read(register::STATUS) & status::FEATURES_OK, 0);

        // What was offered, with virtio 1.0.
        let mut transport = Transport::new(2, 0b10, 1);
        bring_up(&mut transport, &[Driver::new(0x1000, 8)]);
        assert!(transport.accepted(0b10) && transport.accepted(VERSION_1));
    }

    #[test]
    fn the_queue_registers_set_up_the_selected_queue() {
        let mut transport = Transport::new(1, 0, 2);
        let drivers = [Driver::new(0x1_0000_1000, 8), Driver::new(0x2_0000_1000, 16)];
        bring_up(&mut transport, &drivers);
        assert_eq!(transport.queues[0].size, 8);
        assert_eq!(transport.queues[0].descriptors, 0x1_0000_1000);
        assert_eq!(transport.queues[1].size, 16);
        assert_eq!(transport.queues[1].available, 0x2_0000_2000);
        assert_eq!(transport.queues[1].used, 0x2_0000_3000);
        assert!(transport.queues.iter().all(|queue| queue.ready));

        // A queue the device does not have: its size reads as zero, and writes go nowhere.
        transport.write(register::QUEUE_SEL, 2);
        assert_eq!(transport.read(register::QUEUE_NUM_MAX), 0);
        transport.write(register::QUEUE_NUM, 8);
        assert_eq!(transport.queues.len(), 2);
        // A size the device cannot hold.
        transport.write(register::QUEUE_SEL, 0);
        transport.write(register::QUEUE_NUM, 1024);
        assert_eq!(transport.queues[0].size, 0);
    }

    #[test]
    fn a_notify_reaches_the_device_only_once_the_driver_is_ready() {
        let mut transport = Transport::new(4, 0, 1);
        assert_eq!(transport.write(register::QUEUE_NOTIFY, 0), Wrote::Nothing);
        bring_up(&mut transport, &[Driver::new(0x1000, 8)]);
        assert_eq!(transport.write(register::QUEUE_NOTIFY, 0), Wrote::Notify(0));
        assert_eq!(transport.write(register::QUEUE_NOTIFY, 1), Wrote::Nothing, "no such queue");
    }

    #[test]
    fn the_interrupt_line_is_high_until_the_driver_acknowledges() {
        let mut transport = Transport::new(4, 0, 1);
        assert!(!transport.interrupting());
        transport.interrupt();
        assert!(transport.interrupting());
        assert_eq!(transport.read(register::INTERRUPT_STATUS), 1);
        transport.write(register::INTERRUPT_ACK, 1);
        assert!(!transport.interrupting());
    }

    #[test]
    fn a_device_that_fails_asks_for_a_reset_and_a_reset_clears_everything() {
        let mut transport = Transport::new(2, 0, 1);
        bring_up(&mut transport, &[Driver::new(0x1000, 8)]);
        transport.fail();
        assert!(transport.failed() && !transport.driver_ok());
        assert_ne!(transport.read(register::STATUS) & status::NEEDS_RESET, 0);
        assert_eq!(transport.read(register::INTERRUPT_STATUS), 2);
        assert_eq!(transport.write(register::QUEUE_NOTIFY, 0), Wrote::Nothing);
        // The driver cannot talk the device out of it.
        transport.write(register::STATUS, 1 | 2 | 4 | 8);
        assert!(transport.failed());

        assert_eq!(transport.write(register::STATUS, 0), Wrote::Reset);
        assert_eq!(transport, Transport::new(2, 0, 1));
    }

    #[test]
    fn the_state_changes_with_every_register_the_guest_can_set() {
        let fresh = Transport::new(2, 0, 1).state().finish();
        let mut transport = Transport::new(2, 0, 1);
        transport.write(register::QUEUE_SEL, 0);
        transport.write(register::QUEUE_NUM, 8);
        let sized = transport.state().finish();
        assert_ne!(sized, fresh);
        transport.interrupt();
        assert_ne!(transport.state().finish(), sized);
    }
}
