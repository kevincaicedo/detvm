//! The plan of a test: which nodes there are and what each runs.
//!
//! A plan is a text file in the guest, one step per line:
//!
//! ```text
//! # kind  name    address   program and its arguments
//! node    server  10.0.0.1  /bin/redis-server /etc/redis.conf
//! ready   6379
//! test    client  10.0.0.2  /bin/workload --server 10.0.0.1:6379 --seed {seed} --ops {ops:400}
//! ```
//!
//! - `node` starts a node and goes on. The node keeps running until the test is over.
//! - `ready PORT` waits until the node of the line before accepts a connection on that TCP
//!   port.
//! - `test` starts a node and waits for it to end. Its exit code is the run's. Just before
//!   the first `test` the agent tells the monitor that set-up is complete.
//!
//! Nodes are numbered in the order of their lines. Node `k` gets the machine's `k`-th
//! network card and its `k`-th disk, when the machine has them. The disk is mounted on
//! the node's `/data` when it holds a file system. A bare disk is left alone, and a
//! program may open it by its name, `/dev/vdb` for the second.
//!
//! **Words in braces** are filled in. `{ops:400}` is the value of the word `detvm.ops=N`
//! on the kernel's command line, or 400 without that word. `{seed}` is a number the agent
//! asks the monitor for, unless the command line has `detvm.seed=N`. `{boot}` is how many
//! times the machine has lost its power: 0 in its first boot.
//!
//! **A plan runs once per boot.** After a power cut (milestone M9) the kernel boots again
//! and the agent runs the same plan from its first line, with the same `{seed}` and the
//! next `{boot}`. What a test has to know across the cut it leaves with the monitor: see
//! `Dst::keep` in `guest/dst`.
//!
//! **A node's number is what a fault names.** `kill 0` in a fault schedule ends every
//! process of the plan's first node and starts its program again, `pause 0` stops them
//! where they are until `resume 0`, and `memory 0 8M` is a limit on what they may hold.
//! The agent asks the monitor for such orders while a test runs, when the kernel's
//! command line has the word `detvm.orders`, which the monitor adds by itself.

use std::collections::BTreeMap;

/// One node: a name, an address, and the program it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Its name, which is also its host name.
    pub name: String,
    /// Its IPv4 address. All nodes are on one network, `/24`.
    pub address: [u8; 4],
    /// The program and its arguments.
    pub command: Vec<String>,
}

/// One line of a plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Start a node and go on.
    Node(Node),
    /// Wait until the node before accepts a TCP connection on this port.
    Ready(u16),
    /// Start a node and wait for it. Its exit code is the run's.
    Test(Node),
}

/// The words of the kernel's command line that are meant for the agent: `detvm.NAME=VALUE`
/// gives `NAME` the value `VALUE`, and a bare `detvm.NAME` gives it the empty value.
#[must_use]
pub fn words(cmdline: &str) -> BTreeMap<String, String> {
    cmdline
        .split_whitespace()
        .filter_map(|word| word.strip_prefix("detvm."))
        .map(|word| match word.split_once('=') {
            Some((name, value)) => (name.to_owned(), value.to_owned()),
            None => (word.to_owned(), String::new()),
        })
        .collect()
}

/// Fills in the words in braces of one argument.
fn fill(argument: &str, words: &BTreeMap<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = argument;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let close = rest[open..]
            .find('}')
            .ok_or_else(|| format!("`{argument}` has a `{{` that is never closed"))?;
        let inside = &rest[open + 1..open + close];
        let (name, default) = match inside.split_once(':') {
            Some((name, default)) => (name, Some(default)),
            None => (inside, None),
        };
        let value = words.get(name).map(String::as_str).or(default).ok_or_else(|| {
            format!("`{{{name}}}` has no value: the kernel's command line has no `detvm.{name}=`")
        })?;
        out.push_str(value);
        rest = &rest[open + close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// An address such as `10.0.0.1`.
fn address(text: &str) -> Option<[u8; 4]> {
    let mut parts = text.split('.');
    let mut address = [0; 4];
    for byte in &mut address {
        *byte = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(address)
}

/// Reads a plan, filling in the words in braces from `words`.
///
/// # Errors
///
/// Fails with the number of the line that is wrong and what is wrong with it.
pub fn parse(text: &str, words: &BTreeMap<String, String>) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let wrong = |what: String| format!("line {} of the plan: {what}", number + 1);
        let line = line.split('#').next().unwrap_or_default();
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else { continue };
        match kind {
            "ready" => {
                let port = parts.next().and_then(|port| port.parse().ok());
                let port = port.ok_or_else(|| wrong("`ready` needs a TCP port".to_owned()))?;
                if !matches!(steps.last(), Some(Step::Node(_))) {
                    return Err(wrong(
                        "`ready` waits for the node before it, and there is none".to_owned(),
                    ));
                }
                steps.push(Step::Ready(port));
            }
            "node" | "test" => {
                let name = parts.next().ok_or_else(|| wrong(format!("`{kind}` needs a name")))?;
                let given =
                    parts.next().ok_or_else(|| wrong(format!("`{kind}` needs an address")))?;
                let address = address(given)
                    .ok_or_else(|| wrong(format!("`{given}` is no address such as 10.0.0.1")))?;
                let command = parts
                    .map(|part| fill(part, words))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(wrong)?;
                if command.is_empty() {
                    return Err(wrong(format!("`{kind}` needs a program to run")));
                }
                let node = Node { name: name.to_owned(), address, command };
                steps.push(if kind == "test" { Step::Test(node) } else { Step::Node(node) });
            }
            other => {
                return Err(wrong(format!("`{other}` is no kind of step: node, ready or test")));
            }
        }
    }
    if !steps.iter().any(|step| matches!(step, Step::Test(_))) {
        return Err("the plan has no `test` step, so the run would never end".to_owned());
    }
    Ok(steps)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_words() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    #[test]
    fn a_plan_is_read_line_by_line_with_comments_and_blank_lines_left_out() {
        let text = "\
# the database, and its client

node server 10.0.0.1 /bin/redis-server /etc/redis.conf   # comes first
ready 6379
test client 10.0.0.2 /bin/workload --server 10.0.0.1:6379
";
        let steps = parse(text, &no_words()).expect("a sound plan");
        assert_eq!(
            steps,
            [
                Step::Node(Node {
                    name: "server".to_owned(),
                    address: [10, 0, 0, 1],
                    command: vec!["/bin/redis-server".to_owned(), "/etc/redis.conf".to_owned()],
                }),
                Step::Ready(6379),
                Step::Test(Node {
                    name: "client".to_owned(),
                    address: [10, 0, 0, 2],
                    command: vec![
                        "/bin/workload".to_owned(),
                        "--server".to_owned(),
                        "10.0.0.1:6379".to_owned()
                    ],
                }),
            ]
        );
    }

    #[test]
    fn the_agents_words_are_the_ones_that_start_with_its_name() {
        let found =
            words("console=ttyS0 detvm.ops=250 panic=-1 detvm.verify detvm.plan=ping x.detvm.y=1");
        let expected: Vec<(&str, &str)> = vec![("ops", "250"), ("plan", "ping"), ("verify", "")];
        let found: Vec<(&str, &str)> =
            found.iter().map(|(name, value)| (name.as_str(), value.as_str())).collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn words_in_braces_are_filled_from_the_command_line_or_from_their_default() {
        let text = "test t 10.0.0.1 /bin/w --ops {ops:400} --seed {seed} x{a:1}y{b:}z";
        let given = words("detvm.seed=7");
        let Step::Test(node) = &parse(text, &given).expect("sound")[0] else { panic!("a test") };
        assert_eq!(node.command, ["/bin/w", "--ops", "400", "--seed", "7", "x1yz"]);

        let given = words("detvm.seed=7 detvm.ops=9 detvm.a=AA");
        let Step::Test(node) = &parse(text, &given).expect("sound")[0] else { panic!("a test") };
        assert_eq!(node.command, ["/bin/w", "--ops", "9", "--seed", "7", "xAAyz"]);
    }

    #[test]
    fn a_plan_that_cannot_work_is_refused_with_its_line() {
        let cases = [
            ("test t 10.0.0.1 /bin/w --seed {seed}", "`{seed}` has no value"),
            ("test t 10.0.0.1 /bin/w {seed", "never closed"),
            ("test t 10.0.0 /bin/w", "no address"),
            ("test t 10.0.0.256 /bin/w", "no address"),
            ("test t 10.0.0.1.5 /bin/w", "no address"),
            ("test t 10.0.0.1", "needs a program"),
            ("test t", "needs an address"),
            ("node", "needs a name"),
            ("ready 6379\ntest t 10.0.0.1 /bin/w", "there is none"),
            ("node a 10.0.0.1 /bin/a\nready port\ntest t 10.0.0.2 /bin/w", "needs a TCP port"),
            ("start t 10.0.0.1 /bin/w", "no kind of step"),
            ("node a 10.0.0.1 /bin/a", "no `test` step"),
            ("", "no `test` step"),
        ];
        for (text, expected) in cases {
            let error = parse(text, &no_words()).expect_err(text);
            assert!(error.contains(expected), "`{text}` gave `{error}`");
        }
        // The line is named, counting from one.
        let error =
            parse("node a 10.0.0.1 /bin/a\nnode b nowhere /bin/b", &no_words()).expect_err("bad");
        assert!(error.starts_with("line 2 of the plan"), "{error}");
    }
}
