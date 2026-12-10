//! What a machine's devices did in a run, for the person at the terminal, and the two leaks
//! that can be planted in them.

use std::fmt::Write as _;

use detvm_core::twin::{Hash, short};
use detvm_devices::PcBoard;
use detvm_devices::virtio::block::Served;

/// One disk at the end of a run.
pub struct DiskEnd {
    /// The requests it served.
    pub served: Served,
    /// The BLAKE3 hash of its whole content.
    pub hash: Hash,
    /// How many of its bytes the run changed, in whole blocks.
    pub changed_bytes: u64,
    /// Its whole content, when the run was asked to keep it.
    pub image: Option<Vec<u8>>,
}

/// The pages written to in one stretch of the guest's time (experiment E5).
#[derive(Clone, Copy)]
pub struct DirtySample {
    /// How long the stretch was, in nanoseconds of the guest's time.
    pub span_ns: u64,
    /// Pages the guest's own instructions wrote to.
    pub by_guest: u64,
    /// Pages the monitor wrote to for a device.
    pub by_monitor: u64,
    /// Pages written to by either.
    pub either: u64,
}

/// What the devices of a kernel's machine did in one run.
#[derive(Default)]
pub struct Report {
    /// The disks, in order.
    pub disks: Vec<DiskEnd>,
    /// Each network card: frames sent, received, lost, and the most it held at once.
    pub cards: Vec<detvm_devices::virtio::net::Traffic>,
    /// What went through the switch.
    pub switch: detvm_net::Traffic,
    /// How many bytes the entropy device gave, on a machine that has one.
    pub entropy_bytes: Option<u64>,
    /// When the guest said its set-up was complete, in nanoseconds of its time.
    pub setup_complete_ns: Option<u64>,
    /// How many lines the guest sent the monitor.
    pub said: usize,
    /// Assertions the guest reported, by name: times held, times failed.
    pub assertions: Vec<(String, u64, u64)>,
    /// Devices that gave up on their driver.
    pub failed_devices: usize,
    /// The pages written to, stretch by stretch, when the run counted them.
    pub dirty: Vec<DirtySample>,
    /// How many faults were planted in the run.
    pub planted: usize,
    /// How many times the machine lost its power.
    pub power_cuts: u64,
    /// What the monitor broke and when, one line each.
    pub broke: Vec<String>,
}

impl Report {
    /// What `board`'s devices did. `keep_disks` copies each disk's whole content out.
    pub fn of(board: &PcBoard, keep_disks: bool) -> Self {
        Self {
            disks: board
                .disks()
                .map(|block| DiskEnd {
                    served: block.served(),
                    hash: block.disk.hash(),
                    changed_bytes: block.disk.changed_bytes(),
                    image: keep_disks.then(|| block.disk.image()),
                })
                .collect(),
            cards: board.cards().map(detvm_devices::virtio::net::Card::traffic).collect(),
            switch: board.switch().traffic(),
            entropy_bytes: board.entropy().map(detvm_devices::virtio::entropy::Entropy::given),
            setup_complete_ns: board.dst.setup_complete_ns(),
            said: board.dst.journal().len(),
            assertions: board
                .dst
                .assertions()
                .iter()
                .map(|(name, verdicts)| (name.clone(), verdicts.passed, verdicts.failed))
                .collect(),
            failed_devices: board.failed_devices(),
            dirty: Vec::new(),
            planted: board.planted().len(),
            power_cuts: board.power_cuts(),
            broke: board.broke().to_vec(),
        }
    }

    /// How many assertions failed, counting every time.
    pub fn failed_assertions(&self) -> u64 {
        self.assertions.iter().map(|(_, _, failed)| failed).sum()
    }

    /// The report as lines for the terminal, each starting with `detvm: `. Empty for a
    /// machine with no devices whose guest said nothing.
    pub fn lines(&self) -> String {
        let mut out = String::new();
        if self.said > 0 {
            let held: u64 = self.assertions.iter().map(|(_, held, _)| held).sum();
            let setup = self.setup_complete_ns.map_or_else(
                || "It never said its set-up was complete".to_owned(),
                |ns| format!("Its set-up was complete at {}", crate::seconds(ns)),
            );
            let _ = writeln!(
                out,
                "detvm: the guest told the monitor {} things. {setup}. {} assertions, which \
                 held {held} times and failed {} times.",
                self.said,
                self.assertions.len(),
                self.failed_assertions()
            );
            for (name, _, failed) in self.assertions.iter().filter(|(_, _, failed)| *failed > 0) {
                let _ = writeln!(out, "detvm:   FAILED {failed} times: {name}");
            }
        }
        for (index, disk) in self.disks.iter().enumerate() {
            let served = disk.served;
            let _ = writeln!(
                out,
                "detvm: disk {index}: {} reads ({} bytes), {} writes ({} bytes), {} flushes, {} \
                 requests refused. {} bytes of it changed. Its content has the hash {}",
                served.reads,
                served.bytes_read,
                served.writes,
                served.bytes_written,
                served.flushes,
                served.refused,
                disk.changed_bytes,
                short(&disk.hash)
            );
            if served.faulted > 0 {
                let _ = writeln!(
                    out,
                    "detvm: disk {index}: {} of its requests failed because of a fault",
                    served.faulted
                );
            }
        }
        if !self.cards.is_empty() {
            let switch = self.switch;
            let _ = writeln!(
                out,
                "detvm: the switch: {} frames in ({} bytes), {} copies sent on, {} arrived, {} \
                 refused, {} for nobody",
                switch.frames,
                switch.bytes,
                switch.copies,
                switch.arrived,
                switch.refused,
                switch.unwanted
            );
            if switch.lost + switch.doubled + switch.held_back > 0 {
                let _ = writeln!(
                    out,
                    "detvm: the switch, because of faults: {} copies lost, {} sent a second \
                     time, {} held back",
                    switch.lost, switch.doubled, switch.held_back
                );
            }
            for (index, card) in self.cards.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "detvm: network card {index}: {} frames sent, {} received, {} lost for want \
                     of a buffer (at most {} waiting at once)",
                    card.sent, card.received, card.lost, card.most_held
                );
            }
        }
        if let Some(bytes) = self.entropy_bytes {
            let _ = writeln!(out, "detvm: the entropy device gave {bytes} bytes");
        }
        if self.failed_devices > 0 {
            let _ = writeln!(
                out,
                "detvm: {} device(s) gave up on the guest's driver: it handed them tables that \
                 make no sense",
                self.failed_devices
            );
        }
        if self.planted > 0 {
            let _ = writeln!(
                out,
                "detvm: {} faults were planted, and the machine lost its power {} time(s). \
                 What the monitor broke:",
                self.planted, self.power_cuts
            );
            for line in &self.broke {
                let _ = writeln!(out, "detvm:   {line}");
            }
        }
        out.push_str(&self.dirty_lines());
        out
    }

    /// Experiment E5's numbers: how many pages were written to per stretch of the guest's
    /// time.
    fn dirty_lines(&self) -> String {
        let mut out = String::new();
        if self.dirty.is_empty() {
            return out;
        }
        let spans: Vec<u64> = self.dirty.iter().map(|sample| sample.span_ns).collect();
        let column = |pick: fn(&DirtySample) -> u64| -> Vec<u64> {
            let mut values: Vec<u64> = self.dirty.iter().map(pick).collect();
            values.sort_unstable();
            values
        };
        let describe = |mut values: Vec<u64>| -> String {
            values.sort_unstable();
            let at = |percent: usize| values[(values.len() - 1) * percent / 100];
            let sum: u64 = values.iter().sum();
            format!(
                "least {}, half at most {}, nine in ten at most {}, most {}, mean {}",
                at(0),
                at(50),
                at(90),
                at(100),
                sum / values.len() as u64
            )
        };
        let _ = writeln!(
            out,
            "detvm: pages written to, in {} stretches of the guest's time ({}):",
            self.dirty.len(),
            describe(spans).replace("least", "nanoseconds each: least")
        );
        let _ = writeln!(
            out,
            "detvm:   by the guest or the monitor: {}",
            describe(column(|s| s.either))
        );
        let _ = writeln!(
            out,
            "detvm:   by the guest's instructions:  {}",
            describe(column(|s| s.by_guest))
        );
        let _ = writeln!(
            out,
            "detvm:   by the monitor's devices:     {}",
            describe(column(|s| s.by_monitor))
        );
        let _ = writeln!(
            out,
            "detvm:   every stretch, as time in ns and pages by either: {}",
            self.dirty
                .iter()
                .map(|sample| format!("{}:{}", sample.span_ns, sample.either))
                .collect::<Vec<_>>()
                .join(" ")
        );
        out
    }
}

/// The planted leaks in the devices. Each brings something of the host into a run, which
/// is what a monitor does that was not built to keep it out, and each must turn a twin
/// check red.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub mod leaks {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Instant;

    use detvm_devices::PacketRelay;

    /// The most a disk request is slowed by, in nanoseconds.
    const DELAY_SPAN_NS: u128 = 500_000;

    /// A delay for every disk request that comes from the host's clock: how far into the
    /// current half millisecond of real time the request happened to arrive.
    pub fn host_disk_delay() -> impl FnMut() -> u64 {
        // This is the leak: the host's clock, read on purpose.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        move || (started.elapsed().as_nanos() % DELAY_SPAN_NS) as u64
    }

    /// A delay for every planted fault that comes from the host's clock: how far into the
    /// current half millisecond of real time the run happened to be set up. A fault then
    /// begins when the monitor got to it, and not at a time of the guest's clock.
    pub fn host_fault_delay() -> impl FnMut() -> u64 {
        // This is the leak: the host's clock, read on purpose.
        #[allow(clippy::disallowed_methods)]
        let started = Instant::now();
        #[allow(clippy::disallowed_methods)]
        let since_1970 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |time| time.as_nanos());
        move || ((since_1970 + started.elapsed().as_nanos()) % DELAY_SPAN_NS) as u64
    }

    /// Frames that travel through a second thread: the board hands one over, the thread
    /// hands it back when the host lets it run, and the frame arrives then.
    pub struct ThreadRelay {
        to_thread: Sender<u64>,
        from_thread: Receiver<u64>,
    }

    impl ThreadRelay {
        /// Starts the thread. It ends when the relay is dropped.
        pub fn start() -> Self {
            let (to_thread, in_thread) = channel::<u64>();
            let (out_of_thread, from_thread) = channel::<u64>();
            std::thread::spawn(move || {
                for id in in_thread {
                    if out_of_thread.send(id).is_err() {
                        break;
                    }
                }
            });
            Self { to_thread, from_thread }
        }
    }

    impl PacketRelay for ThreadRelay {
        fn hand_over(&mut self, id: u64) {
            // A thread that is gone would lose the frame. It cannot be gone: it ends only
            // when this relay is dropped.
            let _ = self.to_thread.send(id);
        }

        fn handed_back(&mut self) -> Vec<u64> {
            self.from_thread.try_iter().collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use detvm_core::PortIo;
    use detvm_devices::dst;

    use super::*;

    #[test]
    fn a_board_without_devices_that_said_nothing_has_nothing_to_report() {
        let report = Report::of(&PcBoard::new(), false);
        assert_eq!(report.lines(), "");
        assert_eq!(report.failed_assertions(), 0);
    }

    #[test]
    fn what_the_guest_told_the_monitor_is_counted_and_a_failed_assertion_is_named() {
        let mut board = PcBoard::new();
        let mut say = |command: u8, message: &[u8]| {
            for byte in message {
                board.port_out(dst::DATA, &[*byte]);
            }
            board.port_out(dst::COMMAND, &[command]);
        };
        say(dst::command::SETUP_COMPLETE, b"");
        say(dst::command::ASSERT_PASSED, b"the counter grows");
        say(dst::command::ASSERT_PASSED, b"the counter grows");
        say(dst::command::ASSERT_FAILED, b"every reply is right");
        let report = Report::of(&board, false);
        assert_eq!(report.failed_assertions(), 1);
        let lines = report.lines();
        assert!(lines.contains("the guest told the monitor 4 things"), "{lines}");
        assert!(lines.contains("2 assertions, which held 2 times and failed 1 times"), "{lines}");
        assert!(lines.contains("detvm:   FAILED 1 times: every reply is right"), "{lines}");
        assert!(lines.lines().all(|line| line.starts_with("detvm: ")), "{lines}");
    }

    #[test]
    fn the_pages_written_to_are_summed_up_stretch_by_stretch() {
        let mut report = Report::of(&PcBoard::new(), false);
        report.dirty = (1..=10)
            .map(|n| DirtySample {
                span_ns: 100_000_000,
                by_guest: n * 10,
                by_monitor: n,
                either: n * 11,
            })
            .collect();
        let lines = report.lines();
        assert!(lines.contains("in 10 stretches of the guest's time"), "{lines}");
        assert!(lines.contains("by the guest's instructions:  least 10, half at most 50, nine in ten at most 90, most 100, mean 55"), "{lines}");
        assert!(lines.contains("by the monitor's devices:     least 1,"), "{lines}");
        assert!(lines.contains("100000000:11 100000000:22"), "{lines}");
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn the_thread_relay_hands_back_every_frame_it_was_given_in_order() {
        use detvm_devices::PacketRelay;
        let mut relay = leaks::ThreadRelay::start();
        for id in 0..100 {
            relay.hand_over(id);
        }
        // When each comes back is up to the host: that is the leak. That all do is not.
        let mut back = Vec::new();
        while back.len() < 100 {
            back.extend(relay.handed_back());
            std::thread::yield_now();
        }
        assert_eq!(back, (0..100).collect::<Vec<_>>());
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn the_leaked_disk_delay_stays_below_its_span() {
        let mut delay = leaks::host_disk_delay();
        for _ in 0..1_000 {
            assert!(delay() < 500_000);
        }
    }
}
