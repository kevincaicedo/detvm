//! A worker: one thread that owns machines and serves commands for them.
//!
//! A machine cannot leave the thread that made it: the counter of its guest's work
//! belongs to that thread (milestone M7). So an orchestrator has one worker for each core
//! it runs guests on, and sends every command to the worker that owns the machine.
//!
//! **A command is served between two bursts.** The worker's thread is the one that runs
//! the guest, so while a burst lasts it does nothing else. At each burst boundary of a
//! run it looks at what has arrived:
//!
//! * [`Command::Stop`], [`Command::Look`] and [`Command::Snapshot`] for the machine that
//!   is running are served there.
//! * Everything else waits for the run to end, in the order it came. A command for a
//!   machine never overtakes an earlier command for the same machine.
//!
//! What a command in the middle of a run finds depends on when it arrived, and that is
//! the host's doing. So a campaign that is to be the same campaign twice must not let
//! such a command decide anything: it gives a run its length when it starts it.

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;

use detvm_core::{Seeds, Stop};

use crate::command::{Command, Error, MachineId, Ran, Reply, Until, Why};
use crate::engine::{Engine, Machine, Point, Seen};
use crate::run::is_news;

/// Something a worker hands back, or why it could not.
pub type Fallible<T, E> = Result<T, Error<<E as Engine>::Error>>;

/// What a command comes to.
pub type Answer<E> = Fallible<Reply<E>, E>;

/// A command on its way to a worker, with the way back for its answer.
struct Envelope<E: Engine> {
    command: Command<E>,
    reply: Sender<Answer<E>>,
}

/// A thread that owns machines, and the way to send it commands.
///
/// Dropping it ends the thread: a run in progress stops at its next burst boundary, and
/// the worker's machines are dropped on their own thread.
pub struct Worker<E: Engine> {
    cpu: usize,
    outbox: Option<Sender<Envelope<E>>>,
    thread: Option<JoinHandle<()>>,
}

/// An answer that has not come yet.
pub struct Pending<E: Engine> {
    answer: Receiver<Answer<E>>,
}

impl<E: Engine> Pending<E> {
    /// Waits for the answer.
    ///
    /// # Errors
    ///
    /// The command's own, and [`Error::Gone`] when the worker ended before it answered.
    pub fn wait(self) -> Answer<E> {
        self.answer.recv().unwrap_or(Err(Error::Gone))
    }

    /// The answer, if it has come.
    #[must_use]
    pub fn poll(&self) -> Option<Answer<E>> {
        match self.answer.try_recv() {
            Ok(answer) => Some(answer),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::Gone)),
        }
    }
}

impl<E: Engine> Worker<E> {
    /// Starts a worker whose machines run on CPU `cpu`.
    ///
    /// # Errors
    ///
    /// Fails when the system cannot start a thread.
    pub fn start(engine: Arc<E>, cpu: usize) -> io::Result<Self> {
        let (outbox, inbox) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name(format!("detvm worker, CPU {cpu}"))
            .spawn(move || Serving::new(engine, cpu, inbox).serve())?;
        Ok(Self { cpu, outbox: Some(outbox), thread: Some(thread) })
    }

    /// The CPU the worker's machines run on.
    #[must_use]
    pub fn cpu(&self) -> usize {
        self.cpu
    }

    /// Sends a command, and does not wait for its answer.
    pub fn send(&self, command: Command<E>) -> Pending<E> {
        let (reply, answer) = mpsc::channel();
        if let Some(outbox) = &self.outbox {
            // A worker that is gone drops the envelope, and waiting for the answer says so.
            let _ = outbox.send(Envelope { command, reply });
        }
        Pending { answer }
    }

    /// Sends a command and waits for its answer.
    ///
    /// # Errors
    ///
    /// The command's own, and [`Error::Gone`] when the worker has ended.
    pub fn ask(&self, command: Command<E>) -> Answer<E> {
        self.send(command).wait()
    }

    /// [`Command::Boot`].
    ///
    /// # Errors
    ///
    /// Fails when the engine cannot make the machine.
    pub fn boot(&self) -> Fallible<MachineId, E> {
        match self.ask(Command::Boot)? {
            Reply::Machine(machine) => Ok(machine),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Branch`].
    ///
    /// # Errors
    ///
    /// Fails when the engine cannot make the machine.
    pub fn branch(&self, from: &Arc<E::Sealed>, seeds: Option<Seeds>) -> Fallible<MachineId, E> {
        match self.ask(Command::Branch { from: Arc::clone(from), seeds })? {
            Reply::Machine(machine) => Ok(machine),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Run`], with no limit on the guest's time.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine, when the machine's run is over, and
    /// when the engine fails.
    pub fn run(&self, machine: MachineId, until: Until) -> Fallible<Ran, E> {
        match self.ask(Command::Run { machine, until, at_most_ns: None })? {
            Reply::Ran(ran) => Ok(ran),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Stop`]. Answers whether the machine was running.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine.
    pub fn stop(&self, machine: MachineId) -> Fallible<bool, E> {
        match self.ask(Command::Stop { machine })? {
            Reply::Stopping { was_running } => Ok(was_running),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Look`]. Answers where the machine stands, what its guest has reported,
    /// and whether it is in the middle of a run.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine.
    pub fn look(&self, machine: MachineId) -> Fallible<(Point, Seen, bool), E> {
        match self.ask(Command::Look { machine })? {
            Reply::Seen { point, seen, running } => Ok((point, seen, running)),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Said`]. Answers what the guest has told the monitor, from the `from`-th
    /// thing on.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine.
    pub fn said(&self, machine: MachineId, from: u64) -> Fallible<Vec<String>, E> {
        match self.ask(Command::Said { machine, from })? {
            Reply::Said(lines) => Ok(lines),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Snapshot`]. Answers the snapshot and where the machine stood.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine, when the machine's run is over or ends
    /// before the machine can be saved, and when the engine fails.
    pub fn snapshot(&self, machine: MachineId) -> Fallible<(Arc<E::Snapshot>, Point), E> {
        match self.ask(Command::Snapshot { machine })? {
            Reply::Snapshot { snapshot, point } => Ok((snapshot, point)),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Restore`]. Answers where the machine stands now.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine, and when the engine fails.
    pub fn restore(
        &self,
        machine: MachineId,
        to: &Arc<E::Snapshot>,
        seeds: Option<Seeds>,
    ) -> Fallible<Point, E> {
        match self.ask(Command::Restore { machine, to: Arc::clone(to), seeds })? {
            Reply::Restored(point) => Ok(point),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Seeds`]. Answers where the machine stood when it got them.
    ///
    /// # Errors
    ///
    /// As [`Worker::snapshot`]: the seeds are given at a place where the machine can be
    /// saved whole.
    pub fn reseed(&self, machine: MachineId, seeds: Seeds) -> Fallible<Point, E> {
        match self.ask(Command::Seeds { machine, seeds })? {
            Reply::Reseeded(point) => Ok(point),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Seal`].
    ///
    /// # Errors
    ///
    /// Fails when the engine fails.
    pub fn seal(&self, snapshot: &Arc<E::Snapshot>) -> Fallible<Arc<E::Sealed>, E> {
        match self.ask(Command::Seal { snapshot: Arc::clone(snapshot) })? {
            Reply::Sealed(sealed) => Ok(sealed),
            _ => Err(Error::Confused),
        }
    }

    /// [`Command::Close`]. Answers the record of the machine's run.
    ///
    /// # Errors
    ///
    /// Fails when the worker has no such machine, and when the engine fails.
    pub fn close(&self, machine: MachineId) -> Fallible<E::Record, E> {
        match self.ask(Command::Close { machine })? {
            Reply::Closed(record) => Ok(record),
            _ => Err(Error::Confused),
        }
    }
}

impl<E: Engine> Drop for Worker<E> {
    fn drop(&mut self) {
        // With the last sender gone the thread stops what it is running, at a burst
        // boundary, and ends.
        drop(self.outbox.take());
        if let Some(thread) = self.thread.take() {
            // A worker whose thread failed has already told whoever was waiting.
            let _ = thread.join();
        }
    }
}

/// A machine a worker holds.
struct Held<M> {
    machine: M,
    /// How its run ended, once it has.
    ended: Option<Stop>,
}

/// The worker's side: the thread's own state.
struct Serving<E: Engine> {
    engine: Arc<E>,
    cpu: usize,
    inbox: Receiver<Envelope<E>>,
    machines: BTreeMap<MachineId, Held<E::Machine>>,
    /// How many machines this worker has made.
    made: u64,
    /// What arrived during a run and has to wait for its end, in the order it came.
    backlog: VecDeque<Envelope<E>>,
    /// A machine whose run was closed, kept for the next branch: see [`Serving::branch`].
    spare: Option<E::Machine>,
}

impl<E: Engine> Serving<E> {
    fn new(engine: Arc<E>, cpu: usize, inbox: Receiver<Envelope<E>>) -> Self {
        Self {
            engine,
            cpu,
            inbox,
            machines: BTreeMap::new(),
            made: 0,
            backlog: VecDeque::new(),
            spare: None,
        }
    }

    /// A machine for a branch of `from`.
    ///
    /// The machine of the last run that was closed is used again when there is one: the
    /// snapshot is put into it. Making a machine and taking one apart are what a short
    /// run costs most of, on a real host, and a worker that runs one branch after another
    /// then does neither. The run is the same run either way: see [`Engine::rebase`].
    fn branch(&mut self, from: &E::Sealed, seeds: Option<Seeds>) -> Result<E::Machine, E::Error> {
        match self.spare.take() {
            Some(mut machine) => {
                self.engine.rebase(&mut machine, from, seeds)?;
                Ok(machine)
            }
            None => self.engine.branch(from, self.cpu, seeds),
        }
    }

    /// Serves commands until nobody holds the worker any more.
    fn serve(mut self) {
        loop {
            let envelope = match self.backlog.pop_front() {
                Some(envelope) => envelope,
                None => match self.inbox.recv() {
                    Ok(envelope) => envelope,
                    Err(_) => return,
                },
            };
            let Envelope { command, reply } = envelope;
            let answer = self.at_rest(command);
            // Whoever sent it may have stopped waiting.
            let _ = reply.send(answer);
        }
    }

    fn keep(&mut self, machine: E::Machine) -> MachineId {
        self.made += 1;
        let name = MachineId(self.made);
        self.machines.insert(name, Held { machine, ended: None });
        name
    }

    fn held(&mut self, machine: MachineId) -> Result<&mut Held<E::Machine>, Error<E::Error>> {
        self.machines.get_mut(&machine).ok_or(Error::NoMachine(machine))
    }

    /// Serves one command with every machine at rest.
    fn at_rest(&mut self, command: Command<E>) -> Answer<E> {
        match command {
            Command::Boot => {
                let machine = self.engine.boot(self.cpu).map_err(Error::Engine)?;
                Ok(Reply::Machine(self.keep(machine)))
            }
            Command::Branch { from, seeds } => {
                let machine = self.branch(&from, seeds).map_err(Error::Engine)?;
                Ok(Reply::Machine(self.keep(machine)))
            }
            Command::Run { machine, until, at_most_ns } => {
                // The machine leaves the table for its run: the worker looks at what
                // arrives meanwhile, and none of that may reach the machine by its name.
                let mut held = self.machines.remove(&machine).ok_or(Error::NoMachine(machine))?;
                let answer = self.run(machine, &mut held, until, at_most_ns);
                self.machines.insert(machine, held);
                answer
            }
            Command::Stop { machine } => {
                self.held(machine)?;
                Ok(Reply::Stopping { was_running: false })
            }
            Command::Look { machine } => {
                let held = self.held(machine)?;
                Ok(Reply::Seen {
                    point: held.machine.point(),
                    seen: held.machine.seen(),
                    running: false,
                })
            }
            Command::Said { machine, from } => {
                Ok(Reply::Said(self.held(machine)?.machine.said(from)))
            }
            Command::Snapshot { machine } => {
                let (snapshot, point) = saved(self.held(machine)?)?;
                Ok(Reply::Snapshot { snapshot: Arc::new(snapshot), point })
            }
            Command::Restore { machine, to, seeds } => {
                let held = self.held(machine)?;
                held.machine.restore(&to, seeds).map_err(Error::Engine)?;
                // A run that was over is not over where the snapshot was taken.
                held.ended = None;
                Ok(Reply::Restored(held.machine.point()))
            }
            Command::Seeds { machine, seeds } => {
                // Other seeds from here on: the machine as it stands, put back with them.
                let held = self.held(machine)?;
                let (snapshot, point) = saved(held)?;
                held.machine.restore(&snapshot, Some(seeds)).map_err(Error::Engine)?;
                Ok(Reply::Reseeded(point))
            }
            Command::Seal { snapshot } => {
                let sealed = self.engine.seal(&snapshot).map_err(Error::Engine)?;
                Ok(Reply::Sealed(Arc::new(sealed)))
            }
            Command::Close { machine } => {
                let mut held = self.machines.remove(&machine).ok_or(Error::NoMachine(machine))?;
                // A machine that is closed before its run is over was stopped by a limit
                // that is not the guest's: the record says so the way a run does that
                // was given a number of exits.
                let stop = held.ended.unwrap_or(Stop::ExitLimit);
                let record = held.machine.finish(stop).map_err(Error::Engine)?;
                // One machine is kept for the next branch. Any other is taken apart.
                if self.spare.is_none() {
                    self.spare = Some(held.machine);
                }
                Ok(Reply::Closed(record))
            }
        }
    }

    /// Runs a machine, one burst after another, and serves what arrives between them.
    fn run(
        &mut self,
        name: MachineId,
        held: &mut Held<E::Machine>,
        until: Until,
        at_most_ns: Option<u64>,
    ) -> Answer<E> {
        if let Some(stop) = &held.ended {
            return Err(Error::Over(stop.clone()));
        }
        let from = held.machine.point();
        let first = held.machine.seen();
        // How much of what the guest said has been read, in a run that looks for news.
        let mut read = first.lines;
        let mut bursts = 0;
        let mut stopped = false;
        let jumped_before = held.machine.jumped_ns();
        // Whoever asked for a snapshot during the run and has not got it yet.
        let mut wanted: Vec<Sender<Answer<E>>> = Vec::new();

        let why = loop {
            // Between two bursts: the guest stands still, and what arrived is served.
            self.arrivals(name, held, &mut stopped, &mut wanted);
            if !wanted.is_empty() {
                match held.machine.snapshot() {
                    Ok(Some(snapshot)) => {
                        let (snapshot, point) = (Arc::new(snapshot), held.machine.point());
                        for reply in wanted.drain(..) {
                            let snapshot = Arc::clone(&snapshot);
                            let _ = reply.send(Ok(Reply::Snapshot { snapshot, point }));
                        }
                    }
                    // Not a place where the machine can be saved whole. The next
                    // boundary almost always is one.
                    Ok(None) => {}
                    Err(error) => break Err(Error::Engine(error)),
                }
            }
            if stopped {
                break Ok(Why::Stopped);
            }

            let idle_before = held.machine.point().idle_ns;
            bursts += 1;
            match held.machine.burst() {
                Ok(Some(stop)) => {
                    held.ended = Some(stop.clone());
                    break Ok(Why::Ended(stop));
                }
                Ok(None) => {}
                Err(error) => break Err(Error::Engine(error)),
            }

            let now = held.machine.point();
            let reached = match &until {
                Until::Bursts(count) => bursts >= *count,
                Until::Time(ns) => now.now_ns.saturating_sub(from.now_ns) >= *ns,
                Until::Work(work) => now.work.saturating_sub(from.work) >= *work,
                Until::Exits(exits) => now.exits.saturating_sub(from.exits) >= *exits,
                Until::Idle(ns) => now.idle_ns.saturating_sub(idle_before) >= *ns,
                Until::Reports => held.machine.seen() != first,
                Until::News(known) => {
                    let lines = held.machine.seen().lines;
                    let said = if lines > read { held.machine.said(read) } else { Vec::new() };
                    read = lines;
                    said.iter().any(|line| is_news(line, known, now.now_ns))
                }
                Until::SetupComplete => held.machine.seen().setup_complete,
                Until::End => false,
            };
            if reached {
                break Ok(Why::Reached);
            }
            // The budget is of time the guest could do something in: what a fault made
            // the clock jump is left out.
            let jumped = held.machine.jumped_ns().saturating_sub(jumped_before);
            let spent = now.now_ns.saturating_sub(from.now_ns).saturating_sub(jumped);
            if at_most_ns.is_some_and(|most| spent >= most) {
                break Ok(Why::OutOfTime);
            }
        };

        // A snapshot that was asked for and not taken is the first thing after the run.
        // It was in turn when it arrived, so nothing for this machine came before it.
        for reply in wanted.into_iter().rev() {
            let command = Command::Snapshot { machine: name };
            self.backlog.push_front(Envelope { command, reply });
        }
        let why = why?;
        Ok(Reply::Ran(Ran {
            why,
            bursts,
            point: held.machine.point(),
            seen: held.machine.seen(),
            jumped_ns: held.machine.jumped_ns().saturating_sub(jumped_before),
        }))
    }

    /// Takes in what has arrived while a machine ran, at a burst boundary of its run.
    fn arrivals(
        &mut self,
        running: MachineId,
        held: &Held<E::Machine>,
        stopped: &mut bool,
        wanted: &mut Vec<Sender<Answer<E>>>,
    ) {
        loop {
            let envelope = match self.inbox.try_recv() {
                Ok(envelope) => envelope,
                Err(TryRecvError::Empty) => return,
                // Nobody holds the worker any more, so nobody waits for this run.
                Err(TryRecvError::Disconnected) => {
                    *stopped = true;
                    return;
                }
            };
            // Commands for one machine are served in the order they came. One that has
            // to wait for the run's end keeps every later one for that machine waiting.
            let in_turn = envelope.command.machine() == Some(running)
                && !self.backlog.iter().any(|earlier| earlier.command.machine() == Some(running));
            match envelope.command {
                Command::Stop { .. } if in_turn => {
                    *stopped = true;
                    let _ = envelope.reply.send(Ok(Reply::Stopping { was_running: true }));
                }
                Command::Look { .. } if in_turn => {
                    let _ = envelope.reply.send(Ok(Reply::Seen {
                        point: held.machine.point(),
                        seen: held.machine.seen(),
                        running: true,
                    }));
                }
                Command::Snapshot { .. } if in_turn => wanted.push(envelope.reply),
                _ => self.backlog.push_back(envelope),
            }
        }
    }
}

/// A snapshot of a machine at rest: taken where it stands, or at the first burst boundary
/// after that where the machine can be saved whole.
fn saved<M: Machine>(held: &mut Held<M>) -> Result<(M::Snapshot, Point), Error<M::Error>> {
    if let Some(stop) = &held.ended {
        return Err(Error::Over(stop.clone()));
    }
    loop {
        if let Some(snapshot) = held.machine.snapshot().map_err(Error::Engine)? {
            return Ok((snapshot, held.machine.point()));
        }
        if let Some(stop) = held.machine.burst().map_err(Error::Engine)? {
            held.ended = Some(stop.clone());
            return Err(Error::Over(stop));
        }
    }
}

#[cfg(test)]
mod tests {
    use detvm_core::Seed;

    use super::*;
    use crate::toy::{Broke, EXITS_A_BURST, Gate, SETUP_AT, Toy};

    fn worker(toy: Toy) -> Worker<Toy> {
        Worker::start(Arc::new(toy), 0).expect("a thread")
    }

    fn other_seeds() -> Seeds {
        Seeds { seed: Seed(70), timing: Seed(80), preempt: Seed(90), faults: Seed(0) }
    }

    /// A toy machine driven by hand: what the worker's runs are compared with.
    fn by_hand(toy: &Toy) -> <Toy as Engine>::Machine {
        toy.boot(0).expect("a toy boots")
    }

    #[test]
    fn a_machine_that_is_booted_run_and_closed_did_the_plain_run() {
        let toy = Toy::new(40);
        let worker = worker(toy.clone());
        let machine = worker.boot().expect("booted");
        let ran = worker.run(machine, Until::End).expect("ran");
        assert_eq!(ran.why, Why::Ended(Stop::Exited { code: 0 }));
        assert_eq!(ran.bursts, 40);
        assert_eq!(ran.point.exits, 40 * EXITS_A_BURST);
        assert_eq!(ran.seen.exit_code, Some(0));
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
    }

    /// How many bursts a new machine runs until `until` holds, found by stepping one by
    /// hand, with no worker.
    fn bursts_by_hand(toy: &Toy, until: &Until) -> u64 {
        let mut machine = by_hand(toy);
        let (from, first) = (machine.point(), machine.seen());
        let mut read = first.lines;
        let mut bursts = 0;
        loop {
            let idle = machine.point().idle_ns;
            assert_eq!(machine.burst(), Ok(None), "the toy ended before {until:?} held");
            bursts += 1;
            let now = machine.point();
            let there = match until {
                Until::Bursts(count) => bursts >= *count,
                Until::Time(ns) => now.now_ns - from.now_ns >= *ns,
                Until::Work(work) => now.work - from.work >= *work,
                Until::Exits(exits) => now.exits - from.exits >= *exits,
                Until::Idle(ns) => now.idle_ns - idle >= *ns,
                Until::Reports => machine.seen() != first,
                Until::News(known) => {
                    let said = machine.said(read);
                    read = machine.seen().lines;
                    said.iter().any(|line| is_news(line, known, now.now_ns))
                }
                Until::SetupComplete => machine.seen().setup_complete,
                Until::End => false,
            };
            if there {
                return bursts;
            }
        }
    }

    #[test]
    fn a_run_stops_at_the_first_boundary_where_what_was_asked_for_holds() {
        let toy = Toy::new(400);
        let worker = worker(toy.clone());
        // What a toy guest says most often. A run that looks for news goes on through it.
        let common = ["log the number ended in 0 zeroes", "assertion held: the number is odd"];
        let news = Until::News(Arc::new(common.map(|line| (line.to_owned(), 0)).into()));
        let goals = [
            Until::Bursts(5),
            Until::Bursts(0),
            Until::Work(25_000),
            Until::Exits(250),
            Until::Time(12_500_000),
            Until::Idle(5_000_000),
            Until::Reports,
            news.clone(),
            Until::SetupComplete,
        ];
        for until in goals {
            let machine = worker.boot().expect("booted");
            let ran = worker.run(machine, until.clone()).expect("ran");
            assert_eq!(ran.why, Why::Reached, "{until:?}");
            assert_eq!(ran.bursts, bursts_by_hand(&toy, &until), "{until:?}");
            assert_eq!(ran.point.exits, ran.bursts * EXITS_A_BURST, "{until:?}");
            worker.close(machine).expect("closed");
        }
        // What the toy is known to do, so that the two ways of counting are not wrong
        // together: a burst is 10,000 of work, a run is never shorter than one burst, and
        // the set-up is complete after a known burst.
        assert_eq!(bursts_by_hand(&toy, &Until::Bursts(5)), 5);
        assert_eq!(bursts_by_hand(&toy, &Until::Bursts(0)), 1);
        assert_eq!(bursts_by_hand(&toy, &Until::Work(25_000)), 3);
        assert_eq!(bursts_by_hand(&toy, &Until::Exits(250)), 3);
        assert_eq!(bursts_by_hand(&toy, &Until::SetupComplete), SETUP_AT);
        assert!(bursts_by_hand(&toy, &Until::Time(12_500_000)) <= 13);
        let reports = bursts_by_hand(&toy, &Until::Reports);
        assert!(reports < 400);
        assert!(bursts_by_hand(&toy, &news) > reports, "the first thing said was news");

        // A run goes on from where the machine stands, not from its boot.
        let machine = worker.boot().expect("booted");
        let first = worker.run(machine, Until::Bursts(5)).expect("ran");
        let second = worker.run(machine, Until::Work(25_000)).expect("ran");
        assert_eq!((second.bursts, second.point.work - first.point.work), (3, 30_000));

        // The guest's time runs out first.
        let machine = worker.boot().expect("booted");
        let ran = worker
            .ask(Command::Run { machine, until: Until::End, at_most_ns: Some(7_000_000) })
            .ok();
        let Some(Reply::Ran(ran)) = ran else { panic!("a run answers with what it came to") };
        assert_eq!(ran.why, Why::OutOfTime);
        assert!(ran.bursts <= 7 && ran.point.now_ns >= 7_000_000);
    }

    #[test]
    fn a_snapshot_changes_nothing_and_a_restore_goes_back() {
        let toy = Toy::new(40);
        let worker = worker(toy.clone());
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(10)).expect("ran");
        let (snapshot, at) = worker.snapshot(machine).expect("saved");
        assert_eq!(at.exits, 10 * EXITS_A_BURST);
        assert_eq!(snapshot.bursts(), 10);

        // On to the end, back, and on to the end again.
        let first = worker.run(machine, Until::End).expect("ran");
        assert_eq!(worker.restore(machine, &snapshot, None).expect("put back"), at);
        let (point, _, running) = worker.look(machine).expect("looked");
        assert_eq!((point, running), (at, false));
        let second = worker.run(machine, Until::End).expect("ran");
        assert_eq!(first, second);
        assert_eq!(second.bursts, 30);
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
    }

    #[test]
    fn other_seeds_give_another_run_and_the_same_seeds_the_same_run_again() {
        let toy = Toy::new(40);
        let worker = worker(toy.clone());
        let plain = toy.plain();

        // Put back with other seeds.
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(10)).expect("ran");
        let (snapshot, at) = worker.snapshot(machine).expect("saved");
        worker.run(machine, Until::Bursts(5)).expect("ran");
        assert_eq!(worker.restore(machine, &snapshot, Some(other_seeds())).expect("back"), at);
        worker.run(machine, Until::End).expect("ran");
        let put_back = worker.close(machine).expect("closed");
        assert_eq!(put_back.steps[..10], plain.steps[..10], "the same up to the snapshot");
        assert_ne!(put_back.steps[10], plain.steps[10], "and another way from there");

        // Given other seeds where it stands: the same run.
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(10)).expect("ran");
        assert_eq!(worker.reseed(machine, other_seeds()).expect("reseeded"), at);
        worker.run(machine, Until::End).expect("ran");
        assert_eq!(worker.close(machine).expect("closed"), put_back);
    }

    #[test]
    fn a_branch_goes_on_from_a_sealed_snapshot_on_another_worker() {
        let toy = Arc::new(Toy::new(40));
        let first = Worker::start(Arc::clone(&toy), 0).expect("a thread");
        let second = Worker::start(Arc::clone(&toy), 1).expect("a thread");
        assert_eq!((first.cpu(), second.cpu()), (0, 1));

        let machine = first.boot().expect("booted");
        first.run(machine, Until::Bursts(7)).expect("ran");
        let (snapshot, _) = first.snapshot(machine).expect("saved");
        // Sealed by the worker that is free to do it.
        let sealed = second.seal(&snapshot).expect("sealed");

        // With the first machine's seeds it is the first machine.
        let branch = second.branch(&sealed, None).expect("branched");
        let ran = second.run(branch, Until::End).expect("ran");
        assert_eq!(ran.bursts, 33);
        assert_eq!(second.close(branch).expect("closed"), toy.plain());

        // With its own it is not, and it is what a restore with those seeds gives.
        let branch = second.branch(&sealed, Some(other_seeds())).expect("branched");
        second.run(branch, Until::End).expect("ran");
        let branched = second.close(branch).expect("closed");
        assert_ne!(branched, toy.plain());
        first.restore(machine, &snapshot, Some(other_seeds())).expect("put back");
        first.run(machine, Until::End).expect("ran");
        assert_eq!(first.close(machine).expect("closed"), branched);
    }

    /// Done-when 1, second half. The gate holds the machine inside a burst, so the test
    /// knows in which burst each command arrived, and so at which boundary it has to be
    /// served.
    #[test]
    fn a_command_that_arrives_during_a_run_is_served_between_two_bursts() {
        let gate = Gate::closed();
        let toy = Toy { gate: Some(Arc::clone(&gate)), ..Toy::new(40) };
        let worker = worker(toy.clone());
        let _open = gate.open_at_the_end();
        let machine = worker.boot().expect("booted");

        let run = worker.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        gate.open(3);
        gate.wait_until_held();
        // Three bursts are over and the worker is inside the fourth.
        let look = worker.send(Command::Look { machine });
        let snapshot = worker.send(Command::Snapshot { machine });
        assert!(look.poll().is_none(), "served inside a burst");
        assert!(snapshot.poll().is_none(), "served inside a burst");

        // The fourth burst ends. Both are served at that boundary, and the run goes on.
        gate.open(1);
        let Ok(Reply::Seen { point, running, .. }) = look.wait() else {
            panic!("a look answers with what it saw")
        };
        assert_eq!((point.exits, running), (4 * EXITS_A_BURST, true));
        let Ok(Reply::Snapshot { snapshot, point }) = snapshot.wait() else {
            panic!("a snapshot answers with the snapshot")
        };
        assert_eq!((point.exits, snapshot.bursts()), (4 * EXITS_A_BURST, 4));
        assert!(run.poll().is_none(), "the run is not over");

        gate.open_for_good();
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!((ran.why, ran.bursts), (Why::Ended(Stop::Exited { code: 0 }), 40));
        // The run with a snapshot in its middle is the plain run, and the snapshot is of
        // that run: a branch of it goes on to the same end.
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
        let sealed = worker.seal(&snapshot).expect("sealed");
        let branch = worker.branch(&sealed, None).expect("branched");
        worker.run(branch, Until::End).expect("ran");
        assert_eq!(worker.close(branch).expect("closed"), toy.plain());
    }

    #[test]
    fn a_stop_ends_a_run_at_the_next_boundary_and_the_machine_can_go_on() {
        let gate = Gate::closed();
        let toy = Toy { gate: Some(Arc::clone(&gate)), ..Toy::new(40) };
        let worker = worker(toy.clone());
        let _open = gate.open_at_the_end();
        let machine = worker.boot().expect("booted");
        assert!(!worker.stop(machine).expect("stopped"), "a machine at rest was not running");

        let run = worker.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        gate.open(2);
        gate.wait_until_held();
        let stop = worker.send(Command::Stop { machine });
        assert!(stop.poll().is_none(), "served inside a burst");
        gate.open(1);
        let Ok(Reply::Stopping { was_running: true }) = stop.wait() else {
            panic!("the machine was running")
        };
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!((ran.why, ran.bursts, ran.point.exits), (Why::Stopped, 3, 3 * EXITS_A_BURST));

        gate.open_for_good();
        let ran = worker.run(machine, Until::End).expect("ran");
        assert_eq!((ran.why, ran.bursts), (Why::Ended(Stop::Exited { code: 0 }), 37));
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
    }

    #[test]
    fn commands_for_one_machine_are_served_in_the_order_they_came() {
        let gate = Gate::closed();
        let toy = Toy { gate: Some(Arc::clone(&gate)), ..Toy::new(40) };
        let worker = worker(toy);
        let _open = gate.open_at_the_end();
        let machine = worker.boot().expect("booted");
        let (start, at) = worker.snapshot(machine).expect("saved");
        assert_eq!(at.exits, 0);

        let run = worker.send(Command::Run { machine, until: Until::Bursts(4), at_most_ns: None });
        gate.wait_until_held();
        // A restore has to wait for the run to end. The look came after it, and waits
        // with it, though a look alone would have been served in the middle of the run.
        let restore = worker.send(Command::Restore { machine, to: start, seeds: None });
        let look = worker.send(Command::Look { machine });
        gate.open_for_good();

        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!((ran.why, ran.point.exits), (Why::Reached, 4 * EXITS_A_BURST));
        let Ok(Reply::Restored(point)) = restore.wait() else { panic!("a restore answers") };
        assert_eq!(point.exits, 0);
        let Ok(Reply::Seen { point, running, .. }) = look.wait() else { panic!("a look answers") };
        assert_eq!((point.exits, running), (0, false), "the look overtook the restore");
    }

    #[test]
    fn a_snapshot_waits_for_a_place_where_the_machine_can_be_saved() {
        // After every fifth burst the machine cannot be saved.
        let gate = Gate::closed();
        let toy = Toy { unclean_every: 5, gate: Some(Arc::clone(&gate)), ..Toy::new(40) };
        let worker = worker(toy.clone());
        let _open = gate.open_at_the_end();

        // At rest: the machine runs one more burst, and the reply says where it was taken.
        gate.open(6);
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(5)).expect("ran");
        let (snapshot, at) = worker.snapshot(machine).expect("saved");
        assert_eq!((at.exits, snapshot.bursts()), (6 * EXITS_A_BURST, 6));

        // In the middle of a run: it waits for the next boundary and the run goes on.
        let run = worker.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        gate.open(3);
        gate.wait_until_held();
        // Nine bursts are over and the worker is inside the tenth.
        let asked = worker.send(Command::Snapshot { machine });
        gate.open(1);
        gate.wait_until_held();
        assert!(asked.poll().is_none(), "saved where it cannot be saved");
        gate.open(1);
        let Ok(Reply::Snapshot { snapshot, point }) = asked.wait() else {
            panic!("a snapshot answers with the snapshot")
        };
        assert_eq!((point.exits, snapshot.bursts()), (11 * EXITS_A_BURST, 11));
        gate.open_for_good();
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!(ran.why, Why::Ended(Stop::Exited { code: 0 }));
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
    }

    #[test]
    fn a_snapshot_asked_for_in_a_run_that_stops_first_is_taken_right_after_it() {
        let gate = Gate::closed();
        let toy = Toy { unclean_every: 5, gate: Some(Arc::clone(&gate)), ..Toy::new(40) };
        let worker = worker(toy);
        let _open = gate.open_at_the_end();
        let machine = worker.boot().expect("booted");

        let run = worker.send(Command::Run { machine, until: Until::Bursts(6), at_most_ns: None });
        gate.open(4);
        gate.wait_until_held();
        // Inside the fifth burst. After it the machine cannot be saved, and after the
        // sixth the run is over: the snapshot is taken then, where the run stopped.
        let asked = worker.send(Command::Snapshot { machine });
        gate.open_for_good();
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!((ran.why, ran.bursts), (Why::Reached, 6));
        let Ok(Reply::Snapshot { snapshot, point }) = asked.wait() else {
            panic!("a snapshot answers with the snapshot")
        };
        assert_eq!((point.exits, snapshot.bursts()), (6 * EXITS_A_BURST, 6));
        let (point, _, _) = worker.look(machine).expect("looked");
        assert_eq!(point.exits, 6 * EXITS_A_BURST, "the machine ran on for the snapshot");
    }

    #[test]
    fn what_cannot_be_done_is_said_and_the_worker_goes_on() {
        let toy = Toy::new(12);
        let worker = worker(toy.clone());
        let machine = worker.boot().expect("booted");
        let (snapshot, _) = worker.snapshot(machine).expect("saved");
        let over = Error::Over(Stop::Exited { code: 0 });

        // A run that is over.
        worker.run(machine, Until::End).expect("ran");
        assert_eq!(worker.run(machine, Until::Bursts(1)).err(), Some(over.clone()));
        assert_eq!(worker.snapshot(machine).err(), Some(over.clone()));
        assert_eq!(worker.reseed(machine, other_seeds()).err(), Some(over));
        // It is not over where a snapshot was taken.
        worker.restore(machine, &snapshot, None).expect("put back");
        let ran = worker.run(machine, Until::End).expect("ran");
        assert_eq!(ran.bursts, 12);

        // A machine that was closed is not there.
        assert_eq!(worker.close(machine).expect("closed"), toy.plain());
        assert_eq!(worker.look(machine).err(), Some(Error::NoMachine(machine)));
        assert_eq!(worker.run(machine, Until::End).err(), Some(Error::NoMachine(machine)));
        assert_eq!(worker.close(machine).err(), Some(Error::NoMachine(machine)));

        // A machine closed before its end says so in its record.
        let machine = worker.boot().expect("booted");
        worker.run(machine, Until::Bursts(4)).expect("ran");
        let record = worker.close(machine).expect("closed");
        assert_eq!((record.steps.len(), record.stop), (4, Stop::ExitLimit));
    }

    #[test]
    fn an_engine_that_fails_fails_the_command_and_not_the_worker() {
        let toy = Toy { breaks_in: Some(4), ..Toy::new(40) };
        let worker = worker(toy);
        let machine = worker.boot().expect("booted");
        let broke = Error::Engine(Broke { burst: 4 });
        assert_eq!(worker.run(machine, Until::End).err(), Some(broke));
        let (point, _, running) = worker.look(machine).expect("looked");
        assert_eq!((point.exits, running), (3 * EXITS_A_BURST, false));
        assert!(worker.boot().is_ok());
    }

    #[test]
    fn a_worker_that_is_dropped_stops_what_it_runs() {
        // A guest that never ends. If dropping the worker did not stop it, the test would
        // not end either.
        let gate = Gate::closed();
        let toy = Toy { gate: Some(Arc::clone(&gate)), ..Toy::new(u64::MAX) };
        let worker = worker(toy);
        let machine = worker.boot().expect("booted");
        let run = worker.send(Command::Run { machine, until: Until::End, at_most_ns: None });
        gate.open(5);
        gate.wait_until_held();
        gate.open_for_good();
        drop(worker);
        let Ok(Reply::Ran(ran)) = run.wait() else { panic!("a run answers with what it came to") };
        assert_eq!(ran.why, Why::Stopped);
        assert!(ran.bursts >= 6);
    }

    #[test]
    fn a_worker_whose_thread_failed_says_so_to_whoever_waits() {
        // The engine panics in the third burst, and the worker's thread with it.
        let worker = worker(Toy { panics_in: Some(3), ..Toy::new(40) });
        let machine = worker.boot().expect("booted");
        assert_eq!(worker.run(machine, Until::End).err(), Some(Error::Gone));
        assert_eq!(worker.look(machine).err(), Some(Error::Gone));
        assert_eq!(worker.boot().err(), Some(Error::Gone));
    }
}
