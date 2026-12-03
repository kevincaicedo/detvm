//! Everything the agent asks of the kernel.

use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::net::{Ipv4Addr, TcpStream};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};
use std::time::Duration;

use detvm_guest_dst::Dst;

use crate::plan::{self, Node, Step};

/// Where the plans are. `detvm.plan=NAME` on the kernel's command line picks `NAME.plan`.
const PLANS: &str = "/etc/detvm";
/// The plan when the command line names none.
const DEFAULT_PLAN: &str = "redis";
/// The module that gives the guest its channel to the monitor.
const MODULE: &str = "/lib/dst.ko";
/// Where a node finds its disk.
const DATA: &str = "/data";
/// How long a node gets to accept a connection, and how long to end when told to.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long the agent sleeps between two looks while it waits.
const LOOK_EVERY: Duration = Duration::from_millis(10);
/// The exit code when the agent itself could not do its job.
const AGENT_FAILED: u8 = 70;

/// The agent's own log: every line goes to the console, and to the monitor when there is a
/// channel to it.
struct Log {
    dst: Option<Dst>,
}

impl Log {
    fn line(&mut self, line: &str) {
        println!("DETVM-AGENT: {line}");
        if let Some(dst) = &mut self.dst {
            // A monitor that does not listen is no reason to stop.
            let _ = dst.log(line);
        }
    }
}

/// The last error of a call into the kernel, with the call's name in front.
fn failed(call: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("{call}: {error}"))
}

fn c_string(text: &str) -> io::Result<CString> {
    CString::new(text)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a zero byte in a name"))
}

/// Mounts a file system of kind `kind` at `at`. `what` is the device, or a name nobody
/// reads for a file system that has none.
fn mount(what: &str, at: &str, kind: &str) -> io::Result<()> {
    let (what, at_c, kind) = (c_string(what)?, c_string(at)?, c_string(kind)?);
    // SAFETY: the three pointers are to strings that end in a zero byte and live until the
    // call returns, and the last argument, the file system's own options, may be null.
    let ret =
        unsafe { libc::mount(what.as_ptr(), at_c.as_ptr(), kind.as_ptr(), 0, std::ptr::null()) };
    if ret == 0 { Ok(()) } else { Err(failed(&format!("mount {at}"))) }
}

/// What every program expects to find mounted.
fn mount_the_usual() -> io::Result<()> {
    for dir in ["/proc", "/sys", "/dev", DATA] {
        std::fs::create_dir_all(dir)?;
    }
    mount("proc", "/proc", "proc")?;
    mount("sys", "/sys", "sysfs")?;
    mount("dev", "/dev", "devtmpfs")
}

/// Loads a kernel module from a file.
fn load_module(path: &str) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: the descriptor is open for the length of the call, and the second argument,
    // the module's parameters, is an empty string that ends in a zero byte.
    let ret = unsafe { libc::syscall(libc::SYS_finit_module, file.as_raw_fd(), c"".as_ptr(), 0) };
    if ret == 0 { Ok(()) } else { Err(failed("finit_module")) }
}

/// A request about one network interface, as the kernel's `ifreq` lays it out: sixteen
/// bytes of name, then twenty-four that mean what the request says they mean.
#[repr(C)]
struct InterfaceRequest {
    name: [u8; 16],
    data: [u8; 24],
}

impl InterfaceRequest {
    fn new(name: &str) -> io::Result<Self> {
        let mut request = Self { name: [0; 16], data: [0; 24] };
        // The last byte stays zero: the name ends there.
        if name.len() >= request.name.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "an interface name too long"));
        }
        request.name[..name.len()].copy_from_slice(name.as_bytes());
        Ok(request)
    }

    /// Puts an IPv4 address into the request, as a `sockaddr_in`: the family, a port of
    /// zero, the four bytes.
    fn address(mut self, address: [u8; 4]) -> Self {
        self.data = [0; 24];
        self.data[..2].copy_from_slice(&(libc::AF_INET as u16).to_ne_bytes());
        self.data[4..8].copy_from_slice(&address);
        self
    }

    fn ask(&mut self, socket: &File, request: libc::c_ulong, call: &str) -> io::Result<()> {
        // SAFETY: the pointer is to a value of the size and layout the kernel reads and
        // writes for these requests (40 bytes), which lives until the call returns.
        let ret = unsafe {
            libc::ioctl(socket.as_raw_fd(), request as libc::Ioctl, std::ptr::from_mut(self))
        };
        if ret == 0 { Ok(()) } else { Err(failed(call)) }
    }
}

/// A socket of the kind the interface requests go through.
fn configuration_socket() -> io::Result<File> {
    // SAFETY: the call takes three numbers and returns a new descriptor or -1.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(failed("socket"));
    }
    // SAFETY: the kernel just returned this descriptor, and nothing else owns it.
    Ok(unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

/// Switches a network interface on, after giving it `address` with a `/24` mask if there
/// is one to give.
fn bring_up(name: &str, address: Option<[u8; 4]>) -> io::Result<()> {
    let socket = configuration_socket()?;
    if let Some(address) = address {
        InterfaceRequest::new(name)?.address(address).ask(
            &socket,
            libc::SIOCSIFADDR,
            "set the address",
        )?;
        InterfaceRequest::new(name)?.address([255, 255, 255, 0]).ask(
            &socket,
            libc::SIOCSIFNETMASK,
            "set the network mask",
        )?;
    }
    let mut flags = InterfaceRequest::new(name)?;
    flags.ask(&socket, libc::SIOCGIFFLAGS, "read the interface flags")?;
    let up = i16::from_ne_bytes([flags.data[0], flags.data[1]]) | libc::IFF_UP as i16;
    flags.data[..2].copy_from_slice(&up.to_ne_bytes());
    flags.ask(&socket, libc::SIOCSIFFLAGS, "switch the interface on")
}

/// The kernel's number for the interface called `name`, or `None` when there is none.
fn interface_index(name: &str) -> Option<u32> {
    let name = c_string(name).ok()?;
    // SAFETY: the pointer is to a string that ends in a zero byte.
    let index = unsafe { libc::if_nametoindex(name.as_ptr()) };
    (index != 0).then_some(index)
}

/// A socket for talking to the kernel about network interfaces. It belongs to the network
/// namespace it is opened in, and stays there when its owner moves to another.
fn route_socket() -> io::Result<File> {
    // SAFETY: the call takes three numbers and returns a new descriptor or -1.
    let fd = unsafe {
        libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE)
    };
    if fd < 0 {
        return Err(failed("socket (netlink)"));
    }
    // SAFETY: the kernel just returned this descriptor, and nothing else owns it.
    Ok(unsafe { <File as std::os::fd::FromRawFd>::from_raw_fd(fd) })
}

/// Moves interface `index` into the network namespace of process `pid`, by asking through
/// `socket`, which must belong to the namespace the interface is in now.
///
/// The request is one netlink message: a header, the description of a link, and one
/// attribute that names the process. The kernel answers with an error code, zero for done.
fn move_interface(socket: &File, index: u32, pid: u32) -> io::Result<()> {
    /// "Set this attribute of a link": the namespace it lives in, by a process of it.
    const IFLA_NET_NS_PID: u16 = 19;
    let mut message = Vec::with_capacity(40);
    // The header: length, type, flags, a sequence number, and who sends (zero: us).
    message.extend_from_slice(&40u32.to_ne_bytes());
    message.extend_from_slice(&libc::RTM_NEWLINK.to_ne_bytes());
    message.extend_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16).to_ne_bytes());
    message.extend_from_slice(&1u32.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    // The link: family and padding, type, index, flags, and which flags to change.
    message.extend_from_slice(&[libc::AF_UNSPEC as u8, 0]);
    message.extend_from_slice(&0u16.to_ne_bytes());
    message.extend_from_slice(&(index as i32).to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    message.extend_from_slice(&0u32.to_ne_bytes());
    // The attribute: its length, its type, its value.
    message.extend_from_slice(&8u16.to_ne_bytes());
    message.extend_from_slice(&IFLA_NET_NS_PID.to_ne_bytes());
    message.extend_from_slice(&pid.to_ne_bytes());

    // SAFETY: the pointer and the length describe `message`, which lives until the call
    // returns.
    let sent = unsafe { libc::send(socket.as_raw_fd(), message.as_ptr().cast(), message.len(), 0) };
    if sent != message.len() as isize {
        return Err(failed("send (netlink)"));
    }
    let mut answer = [0u8; 256];
    // SAFETY: the pointer and the length describe `answer`, which the kernel writes into.
    let got =
        unsafe { libc::recv(socket.as_raw_fd(), answer.as_mut_ptr().cast(), answer.len(), 0) };
    // An answer is a header of 16 bytes, then the error code as a negative number.
    if got < 20 {
        return Err(failed("recv (netlink)"));
    }
    let code = i32::from_ne_bytes([answer[16], answer[17], answer[18], answer[19]]);
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(-code)) }
}

/// The disk of node `index`: `/dev/vda` for node 0, `/dev/vdb` for node 1, and so on.
fn disk_of(index: usize) -> Option<String> {
    let letter = char::from(b'a' + u8::try_from(index).ok().filter(|index| *index < 26)?);
    let path = format!("/dev/vd{letter}");
    std::path::Path::new(&path).exists().then_some(path)
}

/// Turns the calling process into node number `index`: namespaces of its own for the
/// network, the mounts and the host name, the node's card with the node's address in the
/// first, the node's disk on `/data` in the second, and the node's name in the third.
///
/// The process that calls this is a fresh child of the agent, between its `fork` and its
/// `exec`. The agent has one thread, so the child may do here whatever a process may.
fn become_node(index: usize, node: &Node) -> io::Result<()> {
    let card = format!("eth{index}");
    // Both are looked up and opened in the agent's namespace, where the card still is.
    let card_index = interface_index(&card);
    let routes = route_socket()?;

    // SAFETY: the call takes one number. It changes which namespaces this process, which
    // has one thread, sees from here on.
    if unsafe { libc::unshare(libc::CLONE_NEWNET | libc::CLONE_NEWNS | libc::CLONE_NEWUTS) } != 0 {
        return Err(failed("unshare"));
    }

    bring_up("lo", None)?;
    if let Some(card_index) = card_index {
        move_interface(&routes, card_index, std::process::id())?;
        bring_up(&card, Some(node.address))?;
    }

    // SAFETY: the pointer and the length describe the name's bytes.
    if unsafe { libc::sethostname(node.name.as_ptr().cast(), node.name.len()) } != 0 {
        return Err(failed("sethostname"));
    }

    // What this process mounts from here on is its own: nothing spreads to the agent.
    // SAFETY: the target is a string that ends in a zero byte, and the three other
    // pointers may be null for a change of how mounts spread.
    let private = unsafe {
        libc::mount(
            std::ptr::null(),
            c"/".as_ptr(),
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        )
    };
    if private != 0 {
        return Err(failed("make the mounts private"));
    }
    if let Some(disk) = disk_of(index) {
        mount(&disk, DATA, "ext4")?;
    }
    Ok(())
}

/// Starts node number `index` and returns its process number.
fn start(index: usize, node: &Node) -> io::Result<u32> {
    let mut command = Command::new(&node.command[0]);
    command.args(&node.command[1..]).current_dir("/");
    let for_child = node.clone();
    // SAFETY: the closure runs in the child, between `fork` and `exec`. The agent has one
    // thread, so the child holds no lock of another thread and may allocate and call the
    // kernel like any process.
    unsafe {
        command.pre_exec(move || become_node(index, &for_child));
    }
    Ok(command.spawn()?.id())
}

/// Waits until `address:port` accepts a TCP connection, seen from inside the network
/// namespace of process `pid`.
///
/// Entering a namespace changes the thread that asks for it, so a thread is started for
/// the purpose and ends when the wait does.
fn wait_until_ready(pid: u32, address: [u8; 4], port: u16) -> io::Result<()> {
    let waiter = std::thread::spawn(move || -> io::Result<()> {
        let namespace = File::open(format!("/proc/{pid}/ns/net"))?;
        // SAFETY: the descriptor is open, and the call moves only this thread, which
        // nothing else shares its network with.
        if unsafe { libc::setns(namespace.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
            return Err(failed("setns"));
        }
        let mut waited = Duration::ZERO;
        while waited < PATIENCE {
            if TcpStream::connect((Ipv4Addr::from(address), port)).is_ok() {
                return Ok(());
            }
            std::thread::sleep(LOOK_EVERY);
            waited += LOOK_EVERY;
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, "nothing accepted a connection"))
    });
    waiter.join().unwrap_or_else(|_| Err(io::Error::other("the waiting thread panicked")))
}

/// What became of a child, as an exit code: its own, or 128 plus the signal that ended it.
fn code_of(status: libc::c_int) -> u8 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status) as u8
    } else {
        128u8.wrapping_add(libc::WTERMSIG(status) as u8)
    }
}

/// Waits for any child to end. Returns its process number and exit code, or `None` when
/// there is no child left. With `block` false it returns `Some((0, 0))` when children are
/// still running and none has ended.
fn reap(block: bool) -> Option<(u32, u8)> {
    let mut status = 0;
    // SAFETY: the pointer is to a number the kernel writes the child's status into.
    let pid = unsafe { libc::waitpid(-1, &mut status, if block { 0 } else { libc::WNOHANG }) };
    match pid {
        0 => Some((0, 0)),
        pid if pid > 0 => Some((pid as u32, code_of(status))),
        _ => None,
    }
}

/// Tells every node still running to end, and waits for all of them. A node that does not
/// end in time is ended.
fn stop_nodes(nodes: &mut BTreeMap<u32, String>, log: &mut Log) {
    for (signal, patience) in [(libc::SIGTERM, PATIENCE), (libc::SIGKILL, PATIENCE)] {
        for &pid in nodes.keys() {
            // SAFETY: the call takes two numbers. The process is a child of ours that has
            // not been waited for, so the number still names it.
            unsafe { libc::kill(pid as libc::pid_t, signal) };
        }
        let mut waited = Duration::ZERO;
        while !nodes.is_empty() && waited < patience {
            match reap(false) {
                Some((0, _)) => {
                    std::thread::sleep(LOOK_EVERY);
                    waited += LOOK_EVERY;
                }
                Some((pid, code)) => {
                    if let Some(name) = nodes.remove(&pid) {
                        log.line(&format!("node {name} ended with exit code {code}"));
                    }
                }
                None => return,
            }
        }
    }
}

/// Runs the plan. Returns the exit code of its test.
fn run(steps: &[Step], log: &mut Log) -> Result<u8, String> {
    // The nodes that keep running until the test is over, by process number.
    let mut nodes: BTreeMap<u32, String> = BTreeMap::new();
    let mut last: Option<(u32, [u8; 4])> = None;
    let mut index = 0;
    let mut setup_reported = false;
    let mut code = 0;

    for step in steps {
        match step {
            Step::Node(node) => {
                let pid =
                    start(index, node).map_err(|error| format!("node {}: {error}", node.name))?;
                log.line(&format!("node {} started: {}", node.name, node.command.join(" ")));
                nodes.insert(pid, node.name.clone());
                last = Some((pid, node.address));
                index += 1;
            }
            Step::Ready(port) => {
                let Some((pid, address)) = last else { continue };
                wait_until_ready(pid, address, *port)
                    .map_err(|error| format!("waiting for port {port}: {error}"))?;
                log.line(&format!("port {port} accepts connections"));
            }
            Step::Test(node) => {
                if !std::mem::replace(&mut setup_reported, true)
                    && let Some(dst) = &mut log.dst
                {
                    let _ = dst.setup_complete();
                }
                let test =
                    start(index, node).map_err(|error| format!("test {}: {error}", node.name))?;
                log.line(&format!("test {} started: {}", node.name, node.command.join(" ")));
                index += 1;
                // Wait for the test. A node that ends meanwhile is noted: the test will
                // find out soon enough.
                code = loop {
                    match reap(true) {
                        Some((pid, code)) if pid == test => break code,
                        Some((pid, code)) => {
                            if let Some(name) = nodes.remove(&pid) {
                                log.line(&format!(
                                    "node {name} ended early, with exit code {code}"
                                ));
                            }
                        }
                        None => break AGENT_FAILED,
                    }
                };
                log.line(&format!("test {} ended with exit code {code}", node.name));
                if code != 0 {
                    break;
                }
            }
        }
    }
    stop_nodes(&mut nodes, log);
    Ok(code)
}

/// The steps of the plan the kernel's command line names.
fn read_plan(log: &mut Log) -> Result<Vec<Step>, String> {
    let cmdline = std::fs::read_to_string("/proc/cmdline").map_err(|error| error.to_string())?;
    let mut words = plan::words(&cmdline);
    let name = words.get("plan").cloned().unwrap_or_else(|| DEFAULT_PLAN.to_owned());
    let path = format!("{PLANS}/{name}.plan");
    let text = std::fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
    // The seed of whatever the test draws: the monitor's, unless the command line has one.
    if !words.contains_key("seed")
        && let Some(seed) = log.dst.as_mut().and_then(|dst| dst.random().ok())
    {
        words.insert("seed".to_owned(), seed.to_string());
    }
    log.line(&format!("plan {name}"));
    plan::parse(&text, &words)
}

pub fn main() -> ExitCode {
    let mut log = Log { dst: None };
    if std::process::id() != 1 {
        eprintln!(
            "the agent is a guest's first program (PID 1), and this is process {}",
            std::process::id()
        );
        return ExitCode::from(2);
    }
    if let Err(error) = mount_the_usual() {
        log.line(&format!("could not mount: {error}"));
    }
    // The tools of busybox under their own names, for the plans that run scripts.
    if std::path::Path::new("/bin/busybox").exists() {
        let _ = Command::new("/bin/busybox").args(["--install", "-s", "/bin"]).status();
    }
    match load_module(MODULE).and_then(|()| Dst::open()) {
        Ok(dst) => log.dst = Some(dst),
        Err(error) => log.line(&format!("no channel to the monitor: {error}")),
    }

    let code = match read_plan(&mut log).and_then(|steps| run(&steps, &mut log)) {
        Ok(code) => code,
        Err(error) => {
            log.line(&format!("failed: {error}"));
            AGENT_FAILED
        }
    };

    // Everything the nodes wrote goes to the disks before the machine stops. Their own
    // file systems were unmounted when their last process ended.
    // SAFETY: the call takes nothing and returns nothing.
    unsafe { libc::sync() };
    log.line(&format!("the run ends with exit code {code}"));
    if let Some(dst) = &mut log.dst {
        let _ = dst.exit(code);
    }
    // Still here: no monitor took the exit. Stop the machine the way a PC without a power
    // switch can, which a monitor sees as a halt that nothing can end.
    // SAFETY: the call takes one number. It does not return when it works.
    unsafe { libc::reboot(libc::RB_POWER_OFF) };
    ExitCode::from(code)
}
