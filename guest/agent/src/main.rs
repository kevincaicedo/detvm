//! The agent: the first program of a guest that runs a test.
//!
//! The kernel starts it as PID 1. It turns one kernel into several "machines", the nodes of
//! the test, starts the system under test on them, runs the test, and tells the monitor
//! how it went:
//!
//! 1. It mounts what every Linux program expects (`/proc`, `/sys`, `/dev`) and loads
//!    `dst.ko`, which gives the guest its channel to the monitor, `/dev/dst`.
//! 2. It reads the plan of the test: see [`plan`]. Which plan, the kernel's command line
//!    says with `detvm.plan=NAME`.
//! 3. For every node it makes a set of namespaces: a network stack of its own, with one of
//!    the machine's network cards in it and the node's address on that card. A host name
//!    of its own. And mounts of its own, with one of the machine's disks on `/data`. A
//!    program in a node sees a machine with one card, one disk and nobody else on it. The
//!    other nodes are reachable over the network, which is the monitor's switch.
//! 4. It starts each node's program, waits where the plan says to, tells the monitor that
//!    set-up is complete, and runs the test.
//! 5. When the test ends it stops the other nodes, writes everything to the disks, and
//!    ends the run with the test's exit code, through `/dev/dst`.
//!
//! While the test runs, the agent is also the monitor's hand inside the guest (milestone
//! M9): some faults of a schedule only the guest can do to itself. The agent asks the
//! monitor for orders and carries them out: it kills a node and starts it again, pauses
//! one and lets it go on, and limits the memory a node may hold, through the node's
//! control group.
//!
//! `guest/redis/initramfs.sh` puts it into an initramfs as `/init`.

mod plan;

#[cfg(target_os = "linux")]
mod linux;

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "linux")]
    {
        linux::main()
    }
    #[cfg(not(target_os = "linux"))]
    {
        // The plan's parsing is built and tested everywhere. The rest is Linux's own calls.
        let _ = (plan::parse, plan::words);
        eprintln!("the agent is the first program of a Linux guest, and runs nowhere else");
        std::process::ExitCode::from(2)
    }
}
