// SPDX-License-Identifier: GPL-2.0-or-later
//! The fixed policy in a22x-modem/firewall.sh, followed by the single link
//! setting used by both connect methods. No shell, caller argv or bus traffic.
use a22x_bearer_core::INTERFACE as DEV;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Tool {
    V4,
    V6,
    /// The link's IPv6 addr_gen_mode, written directly: no `ip` program is
    /// needed on the system (Mobian ships none, 2026-12-19).
    Mode,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Command {
    pub tool: Tool,
    pub args: &'static [&'static str],
}

#[derive(Clone, Copy)]
enum Change {
    New(Command),
    Must(Command),
    Ensure(Command, Command),
}

macro_rules! cmd {
    ($tool:ident, $($arg:expr),+ $(,)?) => {
        Command {tool: Tool::$tool, args: &[$($arg),+]}
    };
}
macro_rules! ensure {
    ($tool:ident, $($arg:expr),+) => {
        Change::Ensure(cmd!($tool, "-C", $($arg),+), cmd!($tool, "-I", $($arg),+))
    };
}
macro_rules! legacy {
    ($($arg:expr),+) => {
        (cmd!(V4, "-C", $($arg),+), cmd!(V4, "-D", $($arg),+))
    };
}

const HOOKS: &[Command] = &[
    cmd!(V6, "-C", "INPUT", "-i", DEV, "-j", "A22XIN"),
    cmd!(V4, "-C", "INPUT", "-i", DEV, "-j", "A22XIN4"),
    cmd!(V4, "-C", "FORWARD", "-i", DEV, "-j", "A22XFWD4"),
];

const INSTALL: &[Change] = &[
    Change::New(cmd!(V6, "-N", "A22XIN")),
    Change::Must(cmd!(V6, "-F", "A22XIN")),
    Change::Must(cmd!(
        V6,
        "-A",
        "A22XIN",
        "-m",
        "conntrack",
        "--ctstate",
        "ESTABLISHED,RELATED",
        "-j",
        "ACCEPT"
    )),
    Change::Must(cmd!(V6, "-A", "A22XIN", "-p", "icmpv6", "-j", "ACCEPT")),
    Change::Must(cmd!(V6, "-A", "A22XIN", "-j", "DROP")),
    ensure!(V6, "FORWARD", "-i", DEV, "-j", "DROP"),
    ensure!(V6, "FORWARD", "-o", DEV, "-j", "DROP"),
    ensure!(V6, "INPUT", "-i", DEV, "-j", "A22XIN"),
    Change::New(cmd!(V4, "-N", "A22XIN4")),
    Change::Must(cmd!(V4, "-F", "A22XIN4")),
    Change::New(cmd!(V4, "-N", "A22XFWD4")),
    Change::Must(cmd!(V4, "-F", "A22XFWD4")),
    Change::Must(cmd!(
        V4,
        "-A",
        "A22XIN4",
        "-m",
        "conntrack",
        "--ctstate",
        "ESTABLISHED,RELATED",
        "-j",
        "ACCEPT"
    )),
    Change::Must(cmd!(V4, "-A", "A22XIN4", "-p", "icmp", "-j", "ACCEPT")),
    Change::Must(cmd!(V4, "-A", "A22XIN4", "-j", "DROP")),
    Change::Must(cmd!(
        V4,
        "-A",
        "A22XFWD4",
        "-m",
        "conntrack",
        "--ctstate",
        "ESTABLISHED,RELATED",
        "-j",
        "ACCEPT"
    )),
    Change::Must(cmd!(V4, "-A", "A22XFWD4", "-j", "DROP")),
    ensure!(V4, "FORWARD", "-i", DEV, "-j", "A22XFWD4"),
    ensure!(V4, "INPUT", "-i", DEV, "-j", "A22XIN4"),
];

// Only obsolete, interface-specific rules, and only after the replacement
// hooks are verified. Each deletion requires a new positive presence check.
const OLD: &[(Command, Command)] = &[
    legacy!("INPUT", "-i", DEV, "-j", "DROP"),
    legacy!("FORWARD", "-i", DEV, "-j", "DROP"),
    legacy!("FORWARD", "-o", DEV, "-j", "DROP"),
];

// What `ip link set dev a22x0 addrgenmode none` did: addr_gen_mode 1 (none).
pub(super) const ADDRESS: Command = cmd!(Mode, "addr_gen_mode", "1");

#[derive(Clone, Copy)]
pub(super) enum Step {
    Probe(usize),
    Install(usize),
    Insert(Command, usize),
    Verify(usize),
    Legacy(usize),
    Remove(usize),
    Address,
}

impl Step {
    pub fn command(self) -> Command {
        match self {
            Self::Probe(n) | Self::Verify(n) => HOOKS[n],
            Self::Install(n) => match INSTALL[n] {
                Change::New(c) | Change::Must(c) | Change::Ensure(c, _) => c,
            },
            Self::Insert(c, _) => c,
            Self::Legacy(n) => OLD[n].0,
            Self::Remove(n) => OLD[n].1,
            Self::Address => ADDRESS,
        }
    }

    fn next_rule(n: usize) -> Self {
        if n + 1 == INSTALL.len() {
            Self::Verify(0)
        } else {
            Self::Install(n + 1)
        }
    }

    /// After the first probe only -C exit 1 denotes absence. Never interpret a
    /// lock or invocation error as permission to insert or delete a rule.
    pub fn advance(self, code: i32) -> Result<Option<Self>, ()> {
        use Step::*;
        let next = match self {
            Probe(n) if code == 0 => {
                if n + 1 == HOOKS.len() {
                    Address
                } else {
                    Probe(n + 1)
                }
            }
            // nf_tables answers 2 while the chain itself does not exist, so on
            // every start of the phone. A real fault ends the installation.
            Probe(_) if matches!(code, 1 | 2) => Install(0),
            Install(n) => match (INSTALL[n], code) {
                (_, 0) | (Change::New(_), 1) => Self::next_rule(n),
                (Change::Ensure(_, insert), 1) => Insert(insert, n),
                _ => return Err(()),
            },
            Insert(_, n) if code == 0 => Self::next_rule(n),
            Verify(n) if code == 0 => {
                if n + 1 == HOOKS.len() {
                    Legacy(0)
                } else {
                    Verify(n + 1)
                }
            }
            Legacy(n) if code == 0 => Remove(n),
            Legacy(n) if code == 1 => {
                if n + 1 == OLD.len() {
                    Address
                } else {
                    Legacy(n + 1)
                }
            }
            Remove(n) if code == 0 => Legacy(n),
            // Both Python connectors use check=False here. The kernel's
            // addr_gen_mode readback is authoritative even after a nonzero exit.
            Address => return Ok(None),
            _ => return Err(()),
        };
        Ok(Some(next))
    }
}
