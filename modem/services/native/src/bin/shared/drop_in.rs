// SPDX-License-Identifier: GPL-2.0-or-later
//! Drop-ins which systemd applies to every service, as a distribution
//! ships them: Fedora's /usr/lib/systemd/system/service.d/10-timeout-abort.conf
//! sets TimeoutStopFailureMode=abort, and systemd lists it on each of our
//! units, ordered by file name among our own drop-ins.
//!
//! One rule, kept byte-identical in every crate which compares DropInPaths
//! (admission-native, layout-native, ofono-prepare-native and native's
//! src/bin/shared/drop_in.rs in both trees). A drop-in which is not ours is
//! ignored if and only if
//!  1. its path is a `.conf` directly in `<unit directory>/service.d/`, the
//!     type-wide directory of every service ([`shared_service`]). A prefix
//!     directory aimed at our names (`a22x-.service.d`) or `<unit>.d`
//!     elsewhere is no such path;
//!  2. the caller's own file reader found a regular file (no symlink) with
//!     one link, owned by root and not writable by group or other, under
//!     root-owned directories not writable by group or other;
//!  3. its text, at most [`MAX_BYTES`], only sets the reviewed keys below
//!     ([`inert_settings`]).
//!
//! Our own drop-ins stay exactly as before, in their order ([`split`]), and
//! nothing of the ignored file enters a pin, digest or transcript.
// Identical copies: not every crate uses every function.
#![allow(dead_code)]

/// systemd's unit directories, in its search order.
pub const UNIT_DIRS: [&str; 12] = [
    "/etc/systemd/system.control",
    "/run/systemd/system.control",
    "/run/systemd/transient",
    "/run/systemd/generator.early",
    "/etc/systemd/system",
    "/etc/systemd/system.attached",
    "/run/systemd/system",
    "/run/systemd/system.attached",
    "/run/systemd/generator",
    "/usr/local/lib/systemd/system",
    "/usr/lib/systemd/system",
    "/run/systemd/generator.late",
];

/// Longer files are not examined, but refused.
pub const MAX_BYTES: u64 = 4096;

/// Reviewed keys: what systemd does when a start or stop times out. They do
/// not change what runs, as whom, with which privileges or environment,
/// nor any dependency or ordering. Add a key only after the same review.
const KEYS: [&str; 2] = ["TimeoutStopFailureMode", "TimeoutStartFailureMode"];
const MODES: [&str; 3] = ["terminate", "abort", "kill"];

/// A `.conf` directly in `<unit directory>/service.d`. The name is plain:
/// no hidden file, no space (DropInPaths are joined with spaces).
pub fn shared_service(path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(dir, leaf)| {
        leaf.len() > ".conf".len()
            && leaf.ends_with(".conf")
            && !leaf.starts_with('.')
            && leaf
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b))
            && dir
                .strip_suffix("/service.d")
                .is_some_and(|folder| UNIT_DIRS.contains(&folder))
    })
}

/// Only blank lines, comments ('#' or ';'), the section headers [Service]
/// or [Unit], and assignments of a reviewed key to a reviewed value after
/// a header. UTF-8 without control characters other than tab; no line
/// continuation, also not in a comment.
pub fn inert_settings(data: &[u8]) -> bool {
    if data.len() as u64 > MAX_BYTES {
        return false;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return false;
    };
    let mut section = false;
    for raw in text.split('\n') {
        if raw.chars().any(|c| c.is_control() && c != '\t') {
            return false;
        }
        let line = raw.trim_matches([' ', '\t']);
        if line.ends_with('\\') {
            return false;
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if matches!(line, "[Service]" | "[Unit]") {
            section = true;
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        if !section
            || !KEYS.contains(&key.trim_end_matches([' ', '\t']))
            || !MODES.contains(&value.trim_start_matches([' ', '\t']))
        {
            return false;
        }
    }
    true
}

/// systemd's DropInPaths against our own list: ours exactly and in their
/// order, every other entry a [`shared_service`] path. Returns those other
/// entries, for the caller to check as files; None refuses.
pub fn split<'a, S: AsRef<str>>(paths: &'a [S], ours: &[&str]) -> Option<Vec<&'a str>> {
    sort(paths.iter().map(AsRef::as_ref), ours)
}

/// The same for the space-joined form (`systemctl show`, admission views).
/// The empty string is the empty list.
pub fn split_joined<'a>(paths: &'a str, ours: &[&str]) -> Option<Vec<&'a str>> {
    if paths.is_empty() {
        sort(std::iter::empty(), ours)
    } else {
        sort(paths.split(' '), ours)
    }
}

fn sort<'a>(paths: impl Iterator<Item = &'a str>, ours: &[&str]) -> Option<Vec<&'a str>> {
    let mut own = ours.iter().peekable();
    let mut shared = Vec::new();
    for path in paths {
        if own.peek().is_some_and(|o| **o == path) {
            own.next();
        } else if shared_service(path) {
            shared.push(path);
        } else {
            return None;
        }
    }
    own.next().is_none().then_some(shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
    const FEDORA_TEXT: &[u8] = b"# This file is part of the systemd package.\n\
# See https://fedoraproject.org/wiki/Changes/Shorter_Shutdown_Timer.\n\
#\n\
# To facilitate debugging when a service fails to stop cleanly,\n\
# TimeoutStopFailureMode=abort is set to \"crash\" services that fail to stop in\n\
# the time allotted. This will cause the service to be terminated with SIGABRT\n\
# and a coredump to be generated.\n\
#\n\
# To undo this configuration change, create a mask file:\n\
#   sudo mkdir -p /etc/systemd/system/service.d\n\
#   sudo ln -sv /dev/null /etc/systemd/system/service.d/10-timeout-abort.conf\n\
\n\
[Service]\n\
TimeoutStopFailureMode=abort\n";
    const A: &str = "/run/systemd/system/a22x-conn.service.d/00-a22x-boot-layout.conf";
    const B: &str = "/run/systemd/system/a22x-conn.service.d/90-e4bt-selection.conf";

    #[test]
    fn only_conf_files_directly_in_a_type_wide_service_directory() {
        assert!(shared_service(FEDORA));
        for dir in UNIT_DIRS {
            assert!(shared_service(&format!("{dir}/service.d/x.conf")), "{dir}");
        }
        for path in [
            "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
            "/usr/lib/systemd/system/a22x-conn-.service.d/x.conf",
            "/usr/lib/systemd/system/a22x-conn.service.d/x.conf",
            "/usr/lib/systemd/system/socket.d/x.conf",
            "/usr/lib/systemd/system/service.d/x.txt",
            "/usr/lib/systemd/system/service.d/.conf",
            "/usr/lib/systemd/system/service.d/.hidden.conf",
            "/usr/lib/systemd/system/service.d/a b.conf",
            "/usr/lib/systemd/system/service.d/sub/x.conf",
            "/usr/lib/systemd/system/service.d/../x.conf",
            "/usr/lib/systemd/system/./service.d/x.conf",
            "/lib/systemd/system/service.d/x.conf",
            "/usr/lib/systemd/user/service.d/x.conf",
            "/tmp/service.d/x.conf",
            "/etc/systemd/system//service.d/x.conf",
            "usr/lib/systemd/system/service.d/x.conf",
            "service.d/x.conf",
            "",
        ] {
            assert!(!shared_service(path), "{path}");
        }
    }

    #[test]
    fn fedora_timeout_abort_and_the_reviewed_keys_only() {
        assert!(inert_settings(FEDORA_TEXT));
        for text in [
            "",
            "\n",
            "[Service]\n",
            "[Unit]\nTimeoutStopFailureMode=kill",
            "; comment\n[Service]\nTimeoutStartFailureMode = terminate\n",
            "  [Service]  \n\tTimeoutStopFailureMode=abort\t\n# ünïcode comment\n",
            "[Service]\nTimeoutStopFailureMode=abort\n[Unit]\nTimeoutStartFailureMode=kill\n",
        ] {
            assert!(inert_settings(text.as_bytes()), "{text:?}");
        }
        for text in [
            "[Service]\nExecStartPre=/bin/true\n",
            "[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
            "[Service]\nUser=nobody\n",
            "[Service]\nTimeoutStopSec=1\n",
            "[Unit]\nAfter=network.target\n",
            "[Install]\nWantedBy=multi-user.target\n",
            "[Install]\n",
            "[Socket]\nTimeoutStopFailureMode=abort\n",
            "[service]\nTimeoutStopFailureMode=abort\n",
            "TimeoutStopFailureMode=abort\n",
            "[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
            "[Service]\nTimeoutStopFailureMode=\\\nabort\n",
            "# comment \\\nExecStart=/bin/sh\n[Service]\n",
            "[Service]\nTimeoutStopFailureMode=\n",
            "[Service]\nTimeoutStopFailureMode=abort,kill\n",
            "[Service]\nTimeoutStopFailureMode=Abort\n",
            "[Service]\n-TimeoutStopFailureMode=abort\n",
            "[Service]\nTimeoutStopFailureMode\n",
            "[Service]\r\nTimeoutStopFailureMode=abort\r\n",
            "[Service]\nTimeoutStopFailureMode=abort\0\n",
            "[Service]\0\n",
            "[Service]\n\x0bTimeoutStopFailureMode=abort\n",
            "[Service]\n.include /etc/evil.conf\n",
        ] {
            assert!(!inert_settings(text.as_bytes()), "{text:?}");
        }
        assert!(!inert_settings(
            b"[Service]\nTimeoutStopFailureMode=ab\xffort\n"
        ));
        assert!(!inert_settings(b"# \xc3\n[Service]\n"));
        let mut long = b"[Service]\n".to_vec();
        long.resize(MAX_BYTES as usize, b'\n');
        assert!(inert_settings(&long));
        long.push(b'\n');
        assert!(!inert_settings(&long));
    }

    #[test]
    fn ours_exactly_in_order_with_shared_ones_anywhere() {
        let ours = [A, B];
        for (paths, shared) in [
            (vec![A, B], vec![]),
            (vec![A, FEDORA, B], vec![FEDORA]),
            (vec![FEDORA, A, B], vec![FEDORA]),
            (vec![A, B, FEDORA], vec![FEDORA]),
            (
                vec![A, FEDORA, B, "/etc/systemd/system/service.d/x.conf"],
                vec![FEDORA, "/etc/systemd/system/service.d/x.conf"],
            ),
        ] {
            assert_eq!(split(&paths, &ours), Some(shared.clone()), "{paths:?}");
            assert_eq!(split_joined(&paths.join(" "), &ours), Some(shared));
        }
        assert_eq!(split::<&str>(&[], &[]), Some(vec![]));
        assert_eq!(split_joined("", &[]), Some(vec![]));
        assert_eq!(split_joined(FEDORA, &[]), Some(vec![FEDORA]));
        for paths in [
            vec![],
            vec![A],
            vec![B, A],
            vec![A, B, A],
            vec![A, A, B],
            vec![A, B, "/etc/systemd/system/a22x-conn.service.d/x.conf"],
            vec![A, "/usr/lib/systemd/system/a22x-.service.d/x.conf", B],
            vec![A, B, "/opt/service.d/x.conf"],
            vec![A, B, ""],
        ] {
            assert_eq!(split(&paths, &ours), None, "{paths:?}");
        }
        for joined in [
            format!("{A}  {B}"),
            format!(" {A} {B}"),
            format!("{A} {B} "),
            format!("{A}\n{B}"),
        ] {
            assert_eq!(split_joined(&joined, &ours), None, "{joined:?}");
        }
        assert_eq!(split_joined(A, &[]), None);
        assert_eq!(split_joined("", &[A]), None);
    }
}
