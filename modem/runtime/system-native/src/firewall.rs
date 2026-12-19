// SPDX-License-Identifier: GPL-2.0-or-later
//! The rules that keep the mobile network out of the phone, before there is
//! a connection. The MM daemon checks the same three hooks and installs the
//! rules itself when they are missing, one command after the other. That took
//! 2 s of every start between the ready session and the desktop's network.
use crate::Result;
use std::io::Write;
use std::process::{Command, Stdio};

/// One family: its command and the whole table part. A chain line empties an
/// older chain of this name, every other rule of the system stays.
struct Family {
    tool: &'static str,
    hooks: &'static [&'static [&'static str]],
    rules: &'static str,
}

const V6: Family = Family {
    tool: "ip6tables",
    hooks: &[&["INPUT", "-i", "a22x0", "-j", "A22XIN"]],
    rules: "*filter
:A22XIN - [0:0]
-A A22XIN -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
-A A22XIN -p icmpv6 -j ACCEPT
-A A22XIN -j DROP
-I FORWARD -i a22x0 -j DROP
-I FORWARD -o a22x0 -j DROP
-I INPUT -i a22x0 -j A22XIN
COMMIT
",
};

const V4: Family = Family {
    tool: "iptables",
    hooks: &[
        &["INPUT", "-i", "a22x0", "-j", "A22XIN4"],
        &["FORWARD", "-i", "a22x0", "-j", "A22XFWD4"],
    ],
    rules: "*filter
:A22XIN4 - [0:0]
:A22XFWD4 - [0:0]
-A A22XIN4 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
-A A22XIN4 -p icmp -j ACCEPT
-A A22XIN4 -j DROP
-A A22XFWD4 -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
-A A22XFWD4 -j DROP
-I FORWARD -i a22x0 -j A22XFWD4
-I INPUT -i a22x0 -j A22XIN4
COMMIT
",
};

/// Runs one fixed program with this input. True for exit code 0.
type Run<'a> = &'a mut dyn FnMut(&str, &[&str], &str) -> bool;

fn system(program: &str, args: &[&str], input: &str) -> bool {
    let Ok(mut child) = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let written = child
        .stdin
        .take()
        .is_some_and(|mut pipe| pipe.write_all(input.as_bytes()).is_ok());
    child.wait().is_ok_and(|status| status.success()) && written
}

fn install(family: &Family, run: Run<'_>) -> Result<()> {
    let mut present = 0;
    for hook in family.hooks {
        let args: Vec<_> = ["-w", "5", "-C"].iter().chain(*hook).copied().collect();
        present += usize::from(run(family.tool, &args, ""));
    }
    if present == family.hooks.len() {
        return Ok(());
    }
    // Half of the hooks is an older state. Only the daemon repairs that, it
    // adds exactly what is missing.
    if present != 0 {
        return Err(format!("{} has only some of the rules", family.tool));
    }
    let restore = format!("{}-restore", family.tool);
    if run(&restore, &["-w", "5", "--noflush"], family.rules) {
        Ok(())
    } else {
        Err(format!("{restore} refused the rules"))
    }
}

pub fn run() -> Result<()> {
    let six = install(&V6, &mut system);
    install(&V4, &mut system)?;
    six
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calls(family: &Family, present: &[bool], restore: bool) -> (Result<()>, Vec<String>) {
        let mut log = Vec::new();
        let mut checks = present.iter();
        let result = install(family, &mut |program, args, input| {
            log.push(format!("{program} {} {}", args.join(" "), input.len()));
            if args.contains(&"-C") {
                *checks.next().unwrap()
            } else {
                restore
            }
        });
        (result, log)
    }

    #[test]
    fn missing_rules_go_in_at_once_and_present_ones_stay() {
        let (result, log) = calls(&V6, &[false], true);
        assert!(result.is_ok());
        assert_eq!(
            log,
            [
                "ip6tables -w 5 -C INPUT -i a22x0 -j A22XIN 0".to_owned(),
                format!("ip6tables-restore -w 5 --noflush {}", V6.rules.len())
            ]
        );
        assert_eq!(calls(&V4, &[false, false], true).1.len(), 3);
        let (result, log) = calls(&V4, &[true, true], false);
        assert!(result.is_ok() && log.len() == 2);
        assert!(calls(&V4, &[true, false], true).0.is_err());
        assert!(calls(&V4, &[false, false], false).0.is_err());
    }

    /// The daemon looks for exactly these hooks and expects these chains.
    #[test]
    fn every_chain_ends_closed_and_every_hook_is_installed() {
        for (family, chains) in [(&V6, &["A22XIN"][..]), (&V4, &["A22XIN4", "A22XFWD4"])] {
            assert!(family.rules.starts_with("*filter\n") && family.rules.ends_with("COMMIT\n"));
            for chain in chains {
                assert!(family.rules.contains(&format!(":{chain} - [0:0]\n")));
                let last = family
                    .rules
                    .lines()
                    .rfind(|l| l.starts_with(&format!("-A {chain} ")))
                    .unwrap();
                assert_eq!(last, format!("-A {chain} -j DROP"));
            }
            for hook in family.hooks {
                assert!(family.rules.contains(&format!("-I {}\n", hook.join(" "))));
            }
        }
    }
}
