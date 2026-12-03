//! The board: the devices of a small PC, wired together.

use std::collections::{BTreeMap, BTreeSet};

use detvm_core::{Board, EventId, EventQueue, PortIo, StateBytes, StatePart, msr};

use crate::pic::Pic;
use crate::pit::Pit;
use crate::rtc::Rtc;
use crate::serial::Serial;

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

/// A PC with a serial console, an interrupt controller, a timer and a clock, and nothing
/// else: no screen, no keyboard, no disk, no bus to find more devices on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PcBoard {
    /// The interrupt controller.
    pub pic: Pic,
    /// The timer.
    pub pit: Pit,
    /// The console.
    pub serial: Serial,
    /// The date.
    pub rtc: Rtc,
    now_ns: u64,
    /// Everything the board has coming at a known time. Today that is the timer's next tick.
    events: EventQueue<BoardEvent>,
    /// The tick that is waiting in the queue, when the timer has one coming.
    tick: Option<EventId>,
    reset: bool,
    unanswered: BTreeSet<u16>,
    unanswered_addresses: BTreeSet<u64>,
    msr_accesses: BTreeMap<MsrAccess, u64>,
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
}

impl PcBoard {
    /// A board in its power-on state.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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
            0x71 => self.rtc.read(),
            DELAY_PORT => 0,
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
        // The queue holds nothing but that tick today. When it holds more, each kind of
        // event will have to say whether it can wake the guest.
        if self.pic.can_deliver(TIMER_IRQ) { self.events.next_ns() } else { None }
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

    fn memory_read(&mut self, addr: u64, data: &mut [u8]) -> bool {
        // Nothing drives the bus, so every line reads as one, as with a port. A kernel that
        // probes for hardware takes all ones to mean "not there".
        data.fill(0xff);
        self.touch_empty_address(addr)
    }

    fn memory_write(&mut self, addr: u64, _data: &[u8]) -> bool {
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

    fn console(&self) -> &[u8] {
        self.serial.output()
    }

    fn state(&self) -> Vec<StatePart> {
        vec![
            // What time the board thinks it is: the virtual clock, as of the last exit.
            StateBytes::new().name("the time in nanoseconds").u64(self.now_ns).part("board clock"),
            self.events.state(|BoardEvent::TimerTick| ("timer tick", 0)).part("event queue"),
            self.pit.state().part("timer chip"),
            self.pic.state().part("interrupt controller"),
            self.serial.state().part("serial port"),
            self.rtc.state().part("date clock"),
        ]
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
                "date clock"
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
}
