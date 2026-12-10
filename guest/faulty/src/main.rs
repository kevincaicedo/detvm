//! Programs for the inside of a guest in which the monitor breaks things on purpose
//! (milestone M9). One file, `/bin/faulty`, and its first argument says which program:
//!
//! - `server` and `client` are the **toy database** and its test: see [`toy`]. The server
//!   comes in two kinds. One makes a write durable before it says so. The other says so
//!   first, which is a bug that only a power cut at the right moment shows.
//! - `kv` is the same test for **a real database** that speaks the Redis protocol: see
//!   [`kv`]. Its server is somebody else's program.
//! - `echo` and `net`, `disk`, `torn`, `clock` and `hog` are **probes**: see [`probes`].
//!   Each one does something simple, measures it, and writes what it saw to the console,
//!   on a line that starts with `FAULTY:`. A fault of the monitor's shows as a line that
//!   is not the line of a run with nothing broken.
//!
//! What a program has to tell the monitor goes through `/dev/dst`: an assertion that
//! held or not, and the numbers a test must still know after a power cut. Lines for
//! people go to the console. They hold numbers that differ from run to run, and a search
//! that takes every new line of the monitor's journal for a new state should not see
//! them.

mod kv;
mod probes;
mod toy;

use std::process::ExitCode;

/// The exit code for a command line that cannot be read.
const USAGE: u8 = 2;
/// The exit code when the program could not do its work: a device that is missing, a
/// call that failed.
const BROKEN: u8 = 3;

/// The time on the guest's clock. In a guest that is the monitor's virtual clock, and
/// reading it is what these programs are for.
#[allow(clippy::disallowed_methods)]
fn now() -> std::time::Instant {
    std::time::Instant::now()
}

/// The value of the option `name` among `args`, if it was given.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2).find(|pair| pair[0] == name).map(|pair| pair[1].as_str())
}

/// Why a program of this file did not do its work.
#[derive(Debug, PartialEq, Eq)]
enum Failed {
    /// The command line cannot be read.
    Usage(String),
    /// A device is missing, or a call failed.
    Broken(String),
}

/// The value of a numeric option, or `default` when it was not given.
fn number(args: &[String], name: &str, default: u64) -> Result<u64, Failed> {
    match option(args, name) {
        None => Ok(default),
        Some(given) => given
            .parse()
            .map_err(|_| Failed::Usage(format!("{name} takes a number, got `{given}`"))),
    }
}

fn run(args: &[String]) -> Result<u8, Failed> {
    let text = |name: &str, default: &str| option(args, name).unwrap_or(default).to_owned();
    let failed = |error: std::io::Error| Failed::Broken(error.to_string());
    let Some(program) = args.first() else {
        return Err(Failed::Usage(
            "which program? server, client, kv, echo, net, disk, torn, clock or hog".to_owned(),
        ));
    };
    match program.as_str() {
        "server" => {
            let sync = match text("--sync", "before").as_str() {
                "before" => toy::Sync::Before,
                "after" => toy::Sync::After,
                other => {
                    return Err(Failed::Usage(format!(
                        "--sync takes `before` or `after`, got `{other}`"
                    )));
                }
            };
            let port = u16::try_from(number(args, "--port", u64::from(toy::PORT))?)
                .map_err(|_| Failed::Usage("--port is no TCP port".to_owned()))?;
            toy::server(port, &text("--file", "/data/log"), sync).map_err(failed)?;
            Ok(0)
        }
        "client" => {
            let server = text("--server", "10.0.0.1:7000");
            toy::client(&server, number(args, "--ops", 200)?).map_err(failed)
        }
        "kv" => {
            let server = text("--server", "10.0.0.1:6379");
            let fsync = text("--fsync", "always");
            let ops = number(args, "--ops", 200)?;
            kv::client(&server, ops, option(args, "--namespace"), &fsync).map_err(failed)
        }
        "echo" => {
            let port = u16::try_from(number(args, "--port", u64::from(probes::ECHO_PORT))?)
                .map_err(|_| Failed::Usage("--port is no UDP port".to_owned()))?;
            probes::echo(port).map_err(failed)?;
            Ok(0)
        }
        "net" => {
            let rounds = number(args, "--rounds", 200)?;
            let burst = number(args, "--burst", 4)?;
            let every_us = number(args, "--every-us", 2_000)?;
            probes::net(&text("--to", "10.0.0.1:7001"), rounds, burst, every_us).map_err(failed)?;
            Ok(0)
        }
        "disk" => {
            let ops = number(args, "--ops", 300)?;
            let every_us = number(args, "--every-us", 500)?;
            probes::disk(&text("--device", "/dev/vdb"), ops, every_us).map_err(failed)?;
            Ok(0)
        }
        "torn" => {
            let sectors = number(args, "--sectors", 64)?;
            let writes = number(args, "--writes", 5_000)?;
            probes::torn(&text("--device", "/dev/vdb"), sectors, writes).map_err(failed)
        }
        "clock" => {
            probes::clock(number(args, "--for-ms", 300)?, number(args, "--spin", 200_000)?);
            Ok(0)
        }
        "hog" => probes::hog(number(args, "--mib", 24)?),
        other => Err(Failed::Usage(format!(
            "`{other}` is no program of this file: server, client, kv, echo, net, disk, \
             torn, clock or hog"
        ))),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => ExitCode::from(code),
        Err(Failed::Usage(why)) => {
            eprintln!("faulty: {why}");
            ExitCode::from(USAGE)
        }
        Err(Failed::Broken(why)) => {
            println!("FAULTY: failed: {why}");
            ExitCode::from(BROKEN)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn an_option_is_the_word_after_its_name() {
        let given = args(&["client", "--server", "10.0.0.1:7000", "--ops", "40"]);
        assert_eq!(option(&given, "--server"), Some("10.0.0.1:7000"));
        assert_eq!(option(&given, "--file"), None);
        assert_eq!(number(&given, "--ops", 200), Ok(40));
        assert_eq!(number(&given, "--port", 7000), Ok(7000));
        assert!(matches!(
            number(&args(&["client", "--ops", "many"]), "--ops", 1),
            Err(Failed::Usage(_))
        ));
    }

    #[test]
    fn a_command_line_that_names_no_program_is_refused() {
        for words in
            [&[][..], &["serve"], &["server", "--sync", "never"], &["net", "--rounds", "x"]]
        {
            assert!(matches!(run(&args(words)), Err(Failed::Usage(_))), "{words:?}");
        }
    }
}
