// SPDX-License-Identifier: GPL-2.0-or-later
//! Mirror the local membership checks in MM and the .7 owner. Login state,
//! UI availability, environment variables and account numbering play no role.
use crate::{need, Result, DENIED};
use std::collections::BTreeSet;

fn number(field: &str) -> Result<u32> {
    field
        .parse::<u32>()
        .ok()
        .filter(|n| *n != u32::MAX && n.to_string() == field)
        .ok_or(DENIED)
}
fn local_name(name: &str) -> bool {
    let base = name.strip_suffix('$').unwrap_or(name);
    !base.is_empty()
        && name.len() <= 255
        && (base.as_bytes()[0].is_ascii_alphabetic() || base.starts_with('_'))
        && base
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}
fn interactive(shell: &str) -> bool {
    shell.starts_with('/')
        && !matches!(
            shell.rsplit('/').next(),
            Some("nologin" | "false" | "") | None
        )
}
pub(super) fn select(passwd: &str, groups: &str, policy: Option<&str>) -> Result<u32> {
    let choice = policy
        .map(|value| {
            let name = value.strip_suffix('\n').ok_or(DENIED)?;
            need(local_name(name), DENIED)?;
            Ok(name)
        })
        .transpose()?;
    let mut group_names = BTreeSet::new();
    let mut gids = BTreeSet::new();
    let mut members = BTreeSet::new();
    for row in groups.lines() {
        let mut fields = row.split(':');
        let name = fields.next().ok_or(DENIED)?;
        fields.next().ok_or(DENIED)?;
        let gid = fields.next().ok_or(DENIED)?;
        let people = fields.next().ok_or(DENIED)?;
        need(
            !name.is_empty() && fields.next().is_none() && group_names.insert(name),
            DENIED,
        )?;
        if matches!(name, "a22x-phone" | "wheel" | "sudo") {
            gids.insert(number(gid)?);
            members.extend(people.split(',').filter(|s| !s.is_empty()));
        }
    }
    let mut matched = None;
    for row in passwd.lines() {
        let mut fields = row.split(':');
        let name = fields.next().ok_or(DENIED)?;
        fields.next().ok_or(DENIED)?;
        let uid = number(fields.next().ok_or(DENIED)?)?;
        let gid = number(fields.next().ok_or(DENIED)?)?;
        let shell = fields.nth(2).ok_or(DENIED)?;
        need(
            !name.is_empty() && !name.contains(',') && fields.next().is_none(),
            DENIED,
        )?;
        if uid == 0
            || choice.is_some_and(|c| c != name)
            || (choice.is_none() && !interactive(shell))
            || !(gids.contains(&gid) || members.contains(name))
        {
            continue;
        }
        need(local_name(name) && matched.is_none(), DENIED)?;
        matched = Some((uid, name));
    }
    let (uid, selected) = matched.ok_or(DENIED)?;
    // Check aliases even among records excluded from automatic discovery.
    let uid_text = uid.to_string();
    let aliases = passwd
        .lines()
        .filter(|s| {
            let mut f = s.split(':');
            f.next() == Some(selected) || f.nth(1) == Some(&uid_text)
        })
        .count();
    need(aliases == 1, DENIED)?;
    Ok(uid)
}

#[cfg(test)]
mod tests {
    use super::*;
    const PEOPLE: &str =
        "root:x:0:0::/:/bin/sh\nfirst:x:42001:19::/:/bin/sh\nsecond:x:583:21::/:/bin/fish\n";
    const SINGLE: &str = "a22x-phone:x:221:first\n";
    fn outcome(key: &str, people: &str, groups: &str, policy: Option<&str>, expected: Result<u32>) {
        let result = select(people, groups, policy);
        assert_eq!(result, expected, "{key}");
        println!(
            "ACCOUNT\t{key}\t{}",
            if result.is_ok() { "ok" } else { "refused" }
        );
    }
    #[test]
    fn candidate_must_be_unique_and_locally_authorized() {
        for group in ["a22x-phone", "sudo", "wheel"] {
            outcome(
                &format!("{group}-primary"),
                PEOPLE,
                &format!("{group}:x:21:\n"),
                None,
                Ok(583),
            );
            outcome(
                &format!("{group}-supplementary"),
                PEOPLE,
                &format!("{group}:x:22:root,first\n"),
                None,
                Ok(42001),
            );
            outcome(
                &format!("{group}-ambiguous"),
                PEOPLE,
                &format!("{group}:x:21:first\n"),
                None,
                Err(DENIED),
            );
            outcome(
                &format!("{group}-explicit"),
                PEOPLE,
                &format!("{group}:x:21:first\n"),
                Some("second\n"),
                Ok(583),
            );
        }
        for (key, groups) in [
            ("none", "users:x:19:first\n"),
            ("root-only", "wheel:x:0:root\n"),
            ("unknown-group", "a22x-phones:x:19:second\n"),
            ("partial-name", "sudo:x:90:first1\n"),
            ("name-alias", "sudo:x:90:first\nsudo:x:91:first\n"),
            ("bad-gid", "wheel:x:019:first\n"),
            ("bad-row", "wheel:x:90:first:extra\n"),
            ("missing-field", "wheel:x:90\n"),
        ] {
            outcome(key, PEOPLE, groups, None, Err(DENIED))
        }
        outcome(
            "same-twice",
            PEOPLE,
            "wheel:x:19:first\nsudo:x:32:first\n",
            None,
            Ok(42001),
        );
        outcome(
            "exp-no-group",
            PEOPLE,
            SINGLE,
            Some("second\n"),
            Err(DENIED),
        );
        outcome(
            "exp-no-root",
            PEOPLE,
            "sudo:x:0:root\n",
            Some("root\n"),
            Err(DENIED),
        );
    }
    #[test]
    fn never_guess_if_a_selector_is_present() {
        outcome("explicit-one", PEOPLE, SINGLE, Some("first\n"), Ok(42001));
        for (i, key) in [
            "",
            "\n",
            "first",
            "first\r\n",
            "first\n\n",
            "first\nsecond\n",
            "first \n",
            " first\n",
            "../first\n",
            "first:0\n",
            "42001\n",
            "absent\n",
            "second\n",
            "FIRST\n",
            "first,other\n",
            "-first\n",
        ]
        .into_iter()
        .enumerate()
        {
            outcome(
                &format!("malformed-{i}"),
                PEOPLE,
                SINGLE,
                Some(key),
                Err(DENIED),
            );
        }
    }
    #[test]
    fn desktop_is_independent_of_login_state_and_uid_ranges() {
        for (i, shell) in [
            "/usr/sbin/nologin",
            "/sbin/nologin",
            "/bin/false",
            "/usr/bin/false",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            let people = format!("{PEOPLE}service:x:200:19::/:{shell}\n");
            outcome(
                &format!("service-{i}"),
                &people,
                "sudo:x:19:service\n",
                None,
                Ok(42001),
            );
        }
        for (i, uid) in [
            "1",
            "8",
            "200003",
            "4294967294",
            "0",
            "01",
            "4294967295",
            "4294967296",
            "+7",
            "",
        ]
        .into_iter()
        .enumerate()
        {
            let people = format!("first:x:{uid}:19::/:/bin/sh\n");
            outcome(
                &format!("uid-{i}"),
                &people,
                SINGLE,
                None,
                if i < 4 {
                    Ok(uid.parse().unwrap())
                } else {
                    Err(DENIED)
                },
            );
        }
        for (i, extra) in [
            "alt:x:42001:88::/:/bin/false\n",
            "first:x:66:88::/:/bin/false\n",
            "other:x:00019:1::/:/bin/false\n",
            "bad:x:7:8::/\n",
        ]
        .into_iter()
        .enumerate()
        {
            outcome(
                &format!("alias-{i}"),
                &format!("{PEOPLE}{extra}"),
                SINGLE,
                Some("first\n"),
                Err(DENIED),
            );
        }
    }
}
