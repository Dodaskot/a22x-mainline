// SPDX-License-Identifier: GPL-2.0-or-later
//! Which way the system is going down, from systemd's job list.
use std::process::{Command, Stdio};

/// True when one of the targets has a start job. Unknown means no.
pub fn queued(targets: &[&str]) -> bool {
    Command::new("systemctl")
        .args(["list-jobs", "--no-legend", "--no-pager"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|out| starts(&String::from_utf8_lossy(&out.stdout), targets))
}

/// A line is "JOB UNIT TYPE STATE".
fn starts(jobs: &str, targets: &[&str]) -> bool {
    jobs.lines().any(|line| {
        let mut words = line.split_whitespace().skip(1);
        words.next().is_some_and(|unit| targets.contains(&unit)) && words.next() == Some("start")
    })
}

/// An ordinary restart of the phone, without waiting for it.
pub fn restart() -> crate::Result<()> {
    crate::registers::marker("normal", queued)?;
    let done = Command::new("systemctl")
        .args(["--no-block", "reboot"])
        .status()
        .map_err(|e| format!("restart: {e}"))?;
    if done.success() {
        Ok(())
    } else {
        Err("restart refused".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_start_job_of_the_exact_target_counts() {
        let jobs =
            "  812 reboot.target             start waiting\n  813 a22x-x.service stop running\n";
        assert!(starts(jobs, &["reboot.target"]));
        assert!(starts(jobs, &["halt.target", "reboot.target"]));
        assert!(!starts(jobs, &["poweroff.target"]));
        assert!(!starts(jobs, &["a22x-x.service"]));
        assert!(!starts(
            "812 soft-reboot.target start waiting",
            &["reboot.target"]
        ));
        assert!(!starts("", &["reboot.target"]));
        assert!(!starts("No jobs running.", &["reboot.target"]));
    }
}
