//! The timer: an 8254, the chip that gives a PC its periodic tick.
//!
//! The chip holds three 16-bit counters fed by one fixed clock of 1,193,182 Hz. The guest
//! loads a counter with a number, the counter counts down, and something happens when it
//! reaches zero. Counter 0's output is wired to interrupt line 0, so loading it with 4,773
//! gives an interrupt 250 times a second. Counter 2 can be started and watched through port
//! `0x61`, and a kernel uses it as a stopwatch to measure how fast the CPU is.
//!
//! Nothing here counts. A counter remembers when it was loaded, and its value at any moment
//! is computed from the time handed in. So the model is exact at every instant without any
//! work in between, and it follows whatever clock drives it: the host's in M1, the virtual
//! one from M3.

use detvm_core::StateBytes;

/// How many times a second the chip's input clock ticks.
pub const PIT_HZ: u64 = 1_193_182;

const NS_PER_SEC: u128 = 1_000_000_000;

/// How many input ticks fit in `ns` nanoseconds.
fn ticks_in(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(PIT_HZ) / NS_PER_SEC) as u64
}

/// The first moment, in nanoseconds, by which `ticks` input ticks have passed.
fn ns_for(ticks: u64) -> u64 {
    (u128::from(ticks) * NS_PER_SEC).div_ceil(u128::from(PIT_HZ)) as u64
}

/// Which byte of a 16-bit counter a read or write of its port moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    /// The low byte only.
    Low,
    /// The high byte only.
    High,
    /// The low byte, then the high byte.
    Both,
}

/// One of the three counters.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Counter {
    /// How the counter behaves at zero. Mode 2 and 3 start over, the others stop.
    mode: u8,
    access: Access,
    /// The number the guest loaded, 1 to 65,536.
    reload: u64,
    /// When counting started, or `None` while the counter stands still.
    started_ns: Option<u64>,
    /// The first byte of a two-byte write.
    low_byte: Option<u8>,
    /// The second byte of a two-byte read.
    high_byte: Option<u8>,
    /// A value frozen by the latch command, until it has been read.
    latched: Option<u16>,
}

impl Counter {
    fn new() -> Self {
        Self {
            mode: 0,
            access: Access::Both,
            reload: 0x1_0000,
            started_ns: None,
            low_byte: None,
            high_byte: None,
            latched: None,
        }
    }

    /// Whether the counter starts over when it reaches zero.
    fn repeats(&self) -> bool {
        matches!(self.mode, 2 | 3)
    }

    /// Input ticks since counting started.
    fn elapsed(&self, now_ns: u64) -> Option<u64> {
        self.started_ns.map(|started| ticks_in(now_ns.saturating_sub(started)))
    }

    /// The value a guest would read from the counter now.
    fn value(&self, now_ns: u64) -> u16 {
        let Some(elapsed) = self.elapsed(now_ns) else {
            return self.reload as u16;
        };
        let value = match self.mode {
            2 => self.reload - elapsed % self.reload,
            // The square-wave mode counts down by two, twice per period.
            3 => (self.reload - (elapsed * 2) % self.reload) & !1,
            // The one-shot modes keep counting after zero, wrapping round.
            _ => self.reload.wrapping_sub(elapsed),
        };
        // A full 65,536 reads as 0, as on the chip.
        value as u16
    }

    /// The level of the counter's output pin now.
    fn output(&self, now_ns: u64) -> bool {
        let Some(elapsed) = self.elapsed(now_ns) else {
            return self.mode != 0;
        };
        match self.mode {
            // Low until the count runs out, then high for good.
            0 => elapsed >= self.reload,
            // High, with one tick low at the end of every period.
            2 => elapsed % self.reload != self.reload - 1,
            // High for the first half of every period.
            3 => elapsed % self.reload < self.reload.div_ceil(2),
            // High, with one tick low when the count runs out.
            _ => elapsed != self.reload,
        }
    }

    /// How many times the output has risen at the end of a count by now.
    fn expirations(&self, now_ns: u64) -> u64 {
        match self.elapsed(now_ns) {
            Some(elapsed) if self.repeats() => elapsed / self.reload,
            Some(elapsed) => u64::from(elapsed >= self.reload),
            None => 0,
        }
    }

    /// When expiration number `number` (counting from 1) happens.
    fn expiration_ns(&self, number: u64) -> Option<u64> {
        if number > 1 && !self.repeats() {
            return None;
        }
        Some(self.started_ns? + ns_for(number.checked_mul(self.reload)?))
    }

    fn latch(&mut self, now_ns: u64) {
        if self.latched.is_none() {
            self.latched = Some(self.value(now_ns));
        }
    }

    /// The guest wrote the control word for this counter.
    fn configure(&mut self, value: u8, now_ns: u64) {
        let access = match value >> 4 & 0x3 {
            0 => return self.latch(now_ns),
            1 => Access::Low,
            2 => Access::High,
            _ => Access::Both,
        };
        *self = Self {
            // The chip decodes modes 6 and 7 as 2 and 3.
            mode: match value >> 1 & 0x7 {
                6 => 2,
                7 => 3,
                mode => mode,
            },
            access,
            ..Self::new()
        };
    }

    /// The guest wrote a byte of the count. Returns whether the count is now complete.
    fn write(&mut self, value: u8) -> bool {
        let count = match self.access {
            Access::Low => u64::from(value),
            Access::High => u64::from(value) << 8,
            Access::Both => match self.low_byte.take() {
                None => {
                    self.low_byte = Some(value);
                    return false;
                }
                Some(low) => u64::from(value) << 8 | u64::from(low),
            },
        };
        // The chip takes a count of zero as the largest count there is.
        self.reload = if count == 0 { 0x1_0000 } else { count };
        true
    }

    fn read(&mut self, now_ns: u64) -> u8 {
        if let Some(high) = self.high_byte.take() {
            return high;
        }
        let value = self.latched.take().unwrap_or_else(|| self.value(now_ns));
        match self.access {
            Access::Low => value as u8,
            Access::High => (value >> 8) as u8,
            Access::Both => {
                self.high_byte = Some((value >> 8) as u8);
                value as u8
            }
        }
    }
}

/// The timer chip, with the two bits of port `0x61` that control and observe counter 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pit {
    counters: [Counter; 3],
    /// How many expirations of counter 0 have been reported as interrupts.
    reported: u64,
    /// Counter 2 runs only while this is set. The guest sets it through port `0x61`.
    gate2: bool,
    /// The other writable bit of port `0x61`: the speaker. Kept so that it reads back.
    speaker: bool,
    /// A bit of port `0x61` that flips on every read. Old code uses it as a crude clock.
    toggle: bool,
}

impl Default for Pit {
    fn default() -> Self {
        Self::new()
    }
}

impl Pit {
    /// Everything the chip remembers, as bytes for the state hash.
    ///
    /// The moment each counter was started is part of it. Until virtual time arrives in
    /// milestone M3 that moment comes from the host's clock, so this piece of state differs
    /// between two runs as soon as the guest has started a counter.
    #[must_use]
    pub fn state(&self) -> StateBytes {
        let mut bytes = StateBytes::new();
        for (number, counter) in self.counters.iter().enumerate() {
            bytes = bytes
                .name(format!("counter {number}: mode"))
                .u8(counter.mode)
                .u8(counter.access as u8)
                .name(format!("counter {number}: the number loaded"))
                .u64(counter.reload)
                .name(format!("counter {number}: the time it was started"))
                .option(counter.started_ns)
                .name(format!("counter {number}: a half-done read or write"))
                .option(counter.low_byte.map(u64::from))
                .option(counter.high_byte.map(u64::from))
                .name(format!("counter {number}: the latched value"))
                .option(counter.latched.map(u64::from));
        }
        bytes
            .name("ticks handed on as interrupts")
            .u64(self.reported)
            .name("port 0x61")
            .bool(self.gate2)
            .bool(self.speaker)
            .bool(self.toggle)
    }

    /// A timer with every counter standing still.
    #[must_use]
    pub fn new() -> Self {
        Self {
            counters: [Counter::new(), Counter::new(), Counter::new()],
            reported: 0,
            gate2: false,
            speaker: false,
            toggle: false,
        }
    }

    /// Whether counter 0 has expired since the last call. The caller raises interrupt line 0
    /// when it has. Several expirations between two calls count as one: the line can only
    /// hold one request.
    pub fn advance(&mut self, now_ns: u64) -> bool {
        let expirations = self.counters[0].expirations(now_ns);
        let fired = expirations > self.reported;
        self.reported = expirations;
        fired
    }

    /// When counter 0 expires next, or `None` when it never will.
    #[must_use]
    pub fn next_deadline_ns(&self) -> Option<u64> {
        self.counters[0].expiration_ns(self.reported + 1)
    }

    /// The guest reads port `0x40` to `0x43`.
    pub fn read(&mut self, port: u16, now_ns: u64) -> u8 {
        match port {
            0x40..=0x42 => self.counters[usize::from(port - 0x40)].read(now_ns),
            // The control word cannot be read back.
            _ => 0xff,
        }
    }

    /// The guest writes port `0x40` to `0x43`.
    pub fn write(&mut self, port: u16, value: u8, now_ns: u64) {
        match port {
            0x40..=0x42 => {
                let index = usize::from(port - 0x40);
                if self.counters[index].write(value) {
                    self.start(index, now_ns);
                }
            }
            0x43 => self.control(value, now_ns),
            _ => {}
        }
    }

    /// A counter has a complete count: it starts counting, if its gate lets it.
    fn start(&mut self, index: usize, now_ns: u64) {
        let running = index != 2 || self.gate2;
        self.counters[index].started_ns = running.then_some(now_ns);
        if index == 0 {
            self.reported = 0;
        }
    }

    fn control(&mut self, value: u8, now_ns: u64) {
        let select = usize::from(value >> 6);
        if select == 3 {
            // The read-back command: latch the counters named in bits 1 to 3, unless bit 5
            // says not to.
            if value & 0x20 == 0 {
                for (index, counter) in self.counters.iter_mut().enumerate() {
                    if value & (0x02 << index) != 0 {
                        counter.latch(now_ns);
                    }
                }
            }
            return;
        }
        self.counters[select].configure(value, now_ns);
        if select == 0 && self.counters[0].started_ns.is_none() {
            self.reported = 0;
        }
    }

    /// The guest reads port `0x61`.
    pub fn read_port_61(&mut self, now_ns: u64) -> u8 {
        self.toggle = !self.toggle;
        u8::from(self.gate2)
            | u8::from(self.speaker) << 1
            | u8::from(self.toggle) << 4
            | u8::from(self.counters[2].output(now_ns)) << 5
    }

    /// The guest writes port `0x61`.
    pub fn write_port_61(&mut self, value: u8, now_ns: u64) {
        let gate = value & 0x01 != 0;
        self.speaker = value & 0x02 != 0;
        if gate != self.gate2 {
            self.gate2 = gate;
            // Opening the gate starts the count from the top. Closing it stops the counter.
            self.counters[2].started_ns = gate.then_some(now_ns);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Linux's tick: counter 0, both bytes, mode 2, a count of 4,773 for 250 ticks a second.
    const LATCH: u64 = 4773;

    fn ticking() -> Pit {
        let mut pit = Pit::new();
        pit.write(0x43, 0x34, 0);
        pit.write(0x40, (LATCH & 0xff) as u8, 0);
        pit.write(0x40, (LATCH >> 8) as u8, 0);
        pit
    }

    #[test]
    fn a_timer_nobody_programmed_never_fires() {
        let mut pit = Pit::new();
        assert_eq!(pit.next_deadline_ns(), None);
        assert!(!pit.advance(u64::MAX / 2));
    }

    #[test]
    fn the_periodic_tick_fires_250_times_a_second_without_drifting() {
        let mut pit = ticking();
        let period = pit.next_deadline_ns().expect("the tick is programmed");
        // 4,773 ticks of a 1,193,182 Hz clock: a hair over 4 milliseconds.
        assert_eq!(period, 4_000_228);

        let mut fired = 0;
        while let Some(deadline) = pit.next_deadline_ns().filter(|&at| at <= 1_000_000_000) {
            assert!(!pit.advance(deadline - 1), "fired a nanosecond early");
            assert!(pit.advance(deadline));
            fired += 1;
        }
        assert_eq!(fired, 249);
        // Tick 1,000 is where 1,000 periods end, to the nanosecond: errors do not add up.
        for _ in 249..999 {
            let deadline = pit.next_deadline_ns().expect("periodic");
            pit.advance(deadline);
        }
        assert_eq!(pit.next_deadline_ns(), Some(ns_for(1000 * LATCH)));
    }

    #[test]
    fn ticks_missed_while_the_monitor_was_away_count_as_one() {
        let mut pit = ticking();
        assert!(pit.advance(50_000_000));
        assert!(!pit.advance(50_000_001));
        let next = pit.next_deadline_ns().expect("periodic");
        assert!(next > 50_000_001 && next <= 50_000_001 + 4_000_228);
    }

    #[test]
    fn the_counter_reads_as_a_value_falling_from_the_count() {
        let mut pit = ticking();
        let read_both = |pit: &mut Pit, now| {
            let low = pit.read(0x40, now);
            u16::from(pit.read(0x40, now)) << 8 | u16::from(low)
        };
        assert_eq!(read_both(&mut pit, 0), 4773);
        // 1,000 input ticks later.
        assert_eq!(read_both(&mut pit, ns_for(1000)), 3773);
        // At the end of the period it is back at the top.
        assert_eq!(read_both(&mut pit, ns_for(LATCH)), 4773);
    }

    #[test]
    fn a_latched_value_stays_frozen_until_it_is_read() {
        let mut pit = ticking();
        pit.write(0x43, 0x00, ns_for(1000));
        // Read much later: still the value at the moment of the latch.
        let low = pit.read(0x40, ns_for(3000));
        let high = pit.read(0x40, ns_for(3000));
        assert_eq!(u16::from(high) << 8 | u16::from(low), 3773);
        // The next read is live again.
        let low = pit.read(0x40, ns_for(3000));
        let high = pit.read(0x40, ns_for(3000));
        assert_eq!(u16::from(high) << 8 | u16::from(low), 1773);
    }

    #[test]
    fn a_one_shot_fires_once() {
        let mut pit = Pit::new();
        // Counter 0, both bytes, mode 0.
        pit.write(0x43, 0x30, 100);
        assert_eq!(pit.next_deadline_ns(), None, "no count loaded yet");
        pit.write(0x40, 0xe8, 100);
        pit.write(0x40, 0x03, 100);
        let deadline = pit.next_deadline_ns().expect("armed");
        assert_eq!(deadline, 100 + ns_for(1000));
        assert!(!pit.advance(deadline - 1));
        assert!(pit.advance(deadline));
        assert_eq!(pit.next_deadline_ns(), None);
        assert!(!pit.advance(deadline * 100));
    }

    #[test]
    fn a_count_of_zero_means_65536() {
        let mut pit = Pit::new();
        pit.write(0x43, 0x34, 0);
        pit.write(0x40, 0, 0);
        pit.write(0x40, 0, 0);
        assert_eq!(pit.next_deadline_ns(), Some(ns_for(65_536)));
    }

    #[test]
    fn counter_two_is_a_stopwatch_behind_a_gate() {
        // What a kernel does to time 10 ms: open the gate, mode 0, load the count, then poll
        // bit 5 of port 0x61 until it goes high.
        let mut pit = Pit::new();
        let count = PIT_HZ / 100;
        pit.write_port_61(0x01, 0);
        pit.write(0x43, 0xb0, 0);
        pit.write(0x42, (count & 0xff) as u8, 0);
        pit.write(0x42, (count >> 8) as u8, 0);

        assert_eq!(pit.read_port_61(ns_for(count) - 1) & 0x20, 0);
        assert_eq!(pit.read_port_61(ns_for(count)) & 0x20, 0x20);
        // The gate and speaker bits read back as written.
        assert_eq!(pit.read_port_61(0) & 0x03, 0x01);

        // With the gate closed the counter stands still, and its output stays low.
        let mut pit = Pit::new();
        pit.write(0x43, 0xb0, 0);
        pit.write(0x42, 0x10, 0);
        pit.write(0x42, 0x00, 0);
        assert_eq!(pit.read_port_61(1_000_000_000) & 0x20, 0);
        // Opening it starts the count from that moment.
        pit.write_port_61(0x01, 1_000_000_000);
        assert_eq!(pit.read_port_61(1_000_000_000 + ns_for(16) - 1) & 0x20, 0);
        assert_eq!(pit.read_port_61(1_000_000_000 + ns_for(16)) & 0x20, 0x20);
    }

    #[test]
    fn a_bit_of_port_61_flips_on_every_read() {
        let mut pit = Pit::new();
        let first = pit.read_port_61(0) & 0x10;
        let second = pit.read_port_61(0) & 0x10;
        assert_ne!(first, second);
    }

    #[test]
    fn the_same_accesses_at_the_same_times_give_the_same_timer() {
        let run = || {
            let mut pit = ticking();
            let mut seen = Vec::new();
            for step in 0..2000u64 {
                let now = step * 37_003;
                seen.push((pit.advance(now), pit.read(0x40, now), pit.read_port_61(now)));
            }
            (pit, seen)
        };
        assert_eq!(run(), run());
    }
}
