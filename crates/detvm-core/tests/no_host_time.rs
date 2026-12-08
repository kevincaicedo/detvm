//! Nothing that decides what a guest sees may read the host's clock.
//!
//! The run loop, the devices, the switch, the boot code and the snapshots live in five
//! crates. This test reads their source and fails when one of them names a way to read host
//! time, or depends on the library that makes system calls. The workspace's lint (`clippy.toml`) refuses the
//! same calls when the code is checked. This test says no on any machine that can run
//! `cargo test`, and it covers ways the lint does not, such as sleeping.

use std::fs;
use std::path::{Path, PathBuf};

/// The crates a guest's behaviour comes from.
///
/// `detvm-snap` is the newest of them (milestone M7): a snapshot that held a host time, or
/// a restore that took as long as the host's clock said, would put the host into the guest
/// by another door. It reaches KVM through `detvm-kvm` and makes no system call of its own.
const CRATES: &[&str] =
    &["detvm-core", "detvm-devices", "detvm-net", "detvm-boot", "detvm-snap", "detvm-explore"];

/// Words that code which reads or waits on the host's time has to use.
const FORBIDDEN: &[&str] = &[
    "std::time",
    "Instant",
    "SystemTime",
    "UNIX_EPOCH",
    "clock_gettime",
    "gettimeofday",
    "thread::sleep",
    "libc::",
];

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("the source directory can be read") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

#[test]
fn the_crates_a_guest_depends_on_cannot_read_the_hosts_clock() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut checked = 0;
    for name in CRATES {
        let manifest = fs::read_to_string(workspace.join(name).join("Cargo.toml"))
            .expect("the crate has a manifest");
        assert!(!manifest.contains("libc"), "{name} must not depend on libc");

        let mut files = Vec::new();
        rust_files(&workspace.join(name).join("src"), &mut files);
        assert!(!files.is_empty(), "{name} has no source files where they were expected");
        for file in files {
            let text = fs::read_to_string(&file).expect("a source file can be read");
            for (number, line) in text.lines().enumerate() {
                // Comments may talk about clocks. Code may not use one.
                let code = line.split("//").next().unwrap_or("");
                for word in FORBIDDEN {
                    assert!(
                        !code.contains(word),
                        "{}:{}: `{word}` in a crate that must not read host time:\n{line}",
                        file.display(),
                        number + 1
                    );
                }
            }
            checked += 1;
        }
    }
    // The run loop itself is among them.
    assert!(checked >= 20, "only {checked} files were checked");
}
