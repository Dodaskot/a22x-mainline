// SPDX-License-Identifier: GPL-2.0-or-later
mod support;

use a22x_n084_io::*;
use std::fs::{File, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use support::{Files, ONE, TWO};

const IDLE: &str =
    "type=0x06 apn=old.test auth=0x00 user_len=0 pass_len=0 pending=0 set=7 reopen=0\n";

fn fixture(row: &[u8]) -> (Files, Io) {
    let f = Files::new();
    f.file("apn").write_all(row).unwrap();
    let mut io = Io::new(f.file("lock"), f.file("calls")).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    (f, io)
}

fn fd(f: &Files, name: &str, write: bool) -> File {
    OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(f.0.join(name))
        .unwrap()
}

fn read(f: &Files, io: &mut Io) -> Result<usize, Error> {
    io.read_apn(ONE, &mut fd(f, "apn", false), &mut [0; APN_LIMIT])
}

fn send(io: &mut Io, file: File) -> Result<Delivery, Error> {
    let set = ApnSet::new(6, "data.test", false)?.allow_session_close();
    io.set_apn_on(ONE, 2, 1, 10, file, set)
}

#[test]
fn set_shares_the_command_serial_and_requires_a_new_cut_after_any_write() {
    let (f, mut io) = fixture(IDLE.as_bytes());
    read(&f, &mut io).unwrap();
    assert_eq!(
        io.submit(TWO, 1, 1, 10, Command::VoiceList),
        Ok(Delivery::Written)
    );
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
    read(&f, &mut io).unwrap();
    for (serial, now, end, why) in [
        (1, 2, 10, Error::Stale),
        (2, 0, 10, Error::Protocol),
        (2, 3, 3, Error::Timeout),
    ] {
        let set = ApnSet::new(6, "x", false).unwrap().allow_session_close();
        assert_eq!(
            io.set_apn_on(ONE, serial, now, end, fd(&f, "apn", true), set),
            Err(why)
        );
    }
    assert_eq!(f.bytes("apn"), IDLE.as_bytes());
    read(&f, &mut io).unwrap();
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Ok(Delivery::Written));
    assert_eq!(
        io.ack_inbox(TWO, 2, 1, 10, f.file("ack"), 1),
        Err(Error::Stale)
    );
    assert!(f.bytes("ack").is_empty());
}

#[test]
fn primary_only_exact_frames_without_newline_or_truncation() {
    assert_eq!(FileName::Apn.directory(), "a22x_sms");
    assert_eq!(FileName::Apn.name(), "apn");
    for (kind, tag) in [(2, "ip"), (5, "ipv6"), (6, "ipv4v6")] {
        for reopen in [false, true] {
            for name in [
                "x-1.test",
                &format!("{}.{}", "a".repeat(63), "b".repeat(35)),
            ] {
                let (f, mut io) = fixture(IDLE.as_bytes());
                assert_eq!(read(&f, &mut io), Ok(IDLE.len()));
                let set = ApnSet::from_fields((tag, name, None), reopen).unwrap();
                let result = io.set_apn_on(
                    ONE,
                    1,
                    1,
                    10,
                    fd(&f, "apn", true),
                    set.allow_session_close(),
                );
                assert_eq!(result, Ok(Delivery::Written));
                let suffix = if reopen { " reopen" } else { "" };
                let expected = format!("{tag} {name} - -{suffix}");
                let bytes = f.bytes("apn");
                assert!(bytes.starts_with(expected.as_bytes()));
                assert_eq!(bytes.len(), expected.len().max(IDLE.len()));
                if expected.len() < IDLE.len() {
                    assert_eq!(&bytes[expected.len()..], &IDLE.as_bytes()[expected.len()..]);
                }
                assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
                assert!(f.bytes("calls").is_empty());
                assert_eq!(io.uncertain(), None);
                println!("APN\t{kind}\t{reopen}\t{}\t{}", name.len(), expected.len());
            }
        }
    }
}

#[test]
fn no_manual_credentials_raw_commands_or_noncanonical_names() {
    for name in [
        "",
        "A",
        "a..b",
        "-a",
        "a-",
        "a_1",
        "x y",
        "x\n",
        "x\0y",
        "é",
        &"a".repeat(64),
        &format!("{}.{}", "a".repeat(63), "b".repeat(36)),
    ] {
        assert!(ApnSet::new(6, name, false).is_err());
    }
    for kind in 0..=u8::MAX {
        assert_eq!(
            ApnSet::new(kind, "a", true).is_ok(),
            matches!(kind, 2 | 5 | 6)
        );
    }
    assert!(ApnSet::from_fields(("ip", "a", Some(("", ""))), false).is_err());
    assert!(ApnSet::from_fields(("ip", "a", Some(("-", "-"))), false).is_err());
    assert!(ApnSet::from_fields(("ipv4", "a", None), false).is_err());
}

#[test]
fn mixed_case_is_visible_but_revokes_even_a_previous_pre_set_read() {
    let (f, mut io) = fixture(IDLE.as_bytes());
    assert_eq!(read(&f, &mut io), Ok(IDLE.len()));
    let row = IDLE.replace("old.test", "Old.TeSt");
    f.file("apn").write_all(row.as_bytes()).unwrap();
    let mut buffer = [0; APN_LIMIT];
    let len = io
        .read_apn(ONE, &mut fd(&f, "apn", false), &mut buffer)
        .unwrap();
    assert_eq!(&buffer[..len], row.as_bytes());
    assert_eq!(apn_idle(&buffer[..len]), Some(7));
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
    assert_eq!(f.bytes("apn"), row.as_bytes());
    assert!(f.bytes("calls").is_empty());
    assert_eq!(io.uncertain(), None);
}

#[test]
fn observable_spelling_does_not_expand_the_wire_alphabet() {
    for middle in 0..=127u8 {
        let bytes = [b'a', middle, b'z'];
        let name = std::str::from_utf8(&bytes).unwrap();
        let canonical =
            middle.is_ascii_lowercase() || middle.is_ascii_digit() || matches!(middle, b'.' | b'-');
        assert_eq!(
            observable_apn(&bytes),
            canonical || middle.is_ascii_uppercase()
        );
        for kind in [2, 5, 6] {
            for reopen in [false, true] {
                assert_eq!(ApnSet::new(kind, name, reopen).is_ok(), canonical);
            }
        }
    }
    for bad in ["A..B", ".A", "-A", "A-", "Aé", &"A".repeat(64)] {
        assert!(!observable_apn(bad.as_bytes()));
        assert_eq!(apn_idle(IDLE.replace("old.test", bad).as_bytes()), None);
    }
}

#[test]
fn final_revision_is_valid_readback_but_cannot_wrap_on_set() {
    for rev in [0, 7, u32::MAX - 1, u32::MAX] {
        let row = IDLE.replace("set=7", &format!("set={rev}"));
        let (f, mut io) = fixture(row.as_bytes());
        let mut buf = [0; APN_LIMIT];
        let n = io
            .read_apn(ONE, &mut fd(&f, "apn", false), &mut buf)
            .unwrap();
        let observed = apn_idle(&buf[..n]);
        assert_eq!(observed, Some(rev));
        let result = send(&mut io, fd(&f, "apn", true));
        if rev == u32::MAX {
            assert_eq!(result, Err(Error::WrongState));
            assert_eq!(f.bytes("apn"), row.as_bytes());
        } else {
            assert_eq!(result, Ok(Delivery::Written));
        }
        println!("IDLE\t{rev}\t{observed:?}\t{result:?}");
    }
}

#[test]
fn only_the_anonymous_idle_n086_shape_can_precede_a_set() {
    for (old, new) in [
        ("pending=0", "pending=1"),
        ("reopen=0", "reopen=1"),
        ("pending=0", "pending=0 pending=0"),
        ("set=7", "epoch=0 set=7"),
        ("set=7", "set=4294967296"),
        ("set=7", "set=007"),
        ("set=7", "set=-1"),
        ("type=0x06", "type=0x00"),
        ("type=0x06", "type=0x6"),
        ("auth=0x00", "auth=0x13"),
        ("user_len=0", "user_len=1"),
        ("pass_len=0", "pass_len=1"),
        ("old.test", ""),
        ("old.test", "n..x"),
        ("old.test", "a\0b"),
        ("\n", ""),
        ("\n", "\n\n"),
    ] {
        let row = IDLE.replace(old, new);
        assert_eq!(apn_idle(row.as_bytes()), None);
        let (f, mut io) = fixture(row.as_bytes());
        assert_eq!(read(&f, &mut io), Ok(row.len()));
        assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
        assert_eq!(f.bytes("apn"), row.as_bytes());
    }
    for kind in ["00", "02", "05", "06"] {
        let row = IDLE
            .replace("0x06", &format!("0x{kind}"))
            .replace("old.test", "")
            .replace("set=7", "set=0");
        assert_eq!(apn_idle(row.as_bytes()), Some(0));
        let (f, mut io) = fixture(row.as_bytes());
        assert_eq!(read(&f, &mut io), Ok(row.len()));
        assert_eq!(send(&mut io, fd(&f, "apn", true)), Ok(Delivery::Written));
    }
}

#[test]
fn read_requires_a_fresh_bounded_snapshot_and_invalidates_the_previous_one() {
    for (len, expected) in [
        (0, Err(Error::Protocol)),
        (APN_LIMIT, Ok(APN_LIMIT)),
        (APN_LIMIT + 1, Err(Error::TooMany)),
    ] {
        let (f, mut io) = fixture(&vec![b'x'; len]);
        assert_eq!(read(&f, &mut io), expected);
    }
    let (f, mut io) = fixture(IDLE.as_bytes());
    let mut input = fd(&f, "apn", false);
    let mut buf = [0; 128];
    assert_eq!(
        io.read_apn(TWO, &mut input, &mut buf),
        Err(Error::InvalidArgs)
    );
    let n = io.read_apn(ONE, &mut input, &mut buf).unwrap();
    assert_eq!(&buf[..n], IDLE.as_bytes());
    assert_eq!(io.read_apn(ONE, &mut input, &mut buf), Err(Error::Stale));
    assert_eq!(read(&f, &mut io), Ok(IDLE.len()));
    assert_eq!(
        io.read_apn(ONE, &mut fd(&f, "apn", false), &mut buf[..4]),
        Err(Error::TooMany)
    );
    assert_eq!(&buf[..4], &[0; 4]);
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
}

#[test]
fn pins_one_node_and_excludes_all_other_writers_until_drop() {
    let (f, mut io) = fixture(IDLE.as_bytes());
    let mut other = Io::new(f.file("lock2"), f.file("calls2")).unwrap();
    other.bind(ONE).unwrap();
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::WrongState));
    assert_eq!(read(&f, &mut io), Ok(IDLE.len()));
    assert_eq!(read(&f, &mut other), Err(Error::InProgress));
    assert_eq!(
        io.ack_inbox(ONE, 1, 1, 10, fd(&f, "apn", true), 1),
        Err(Error::Stale)
    );
    let _ = f.file("other");
    assert_eq!(send(&mut io, fd(&f, "other", true)), Err(Error::Stale));
    for name in ["other", "calls", "lock"] {
        assert_eq!(
            io.read_apn(ONE, &mut fd(&f, name, false), &mut [0; 128]),
            Err(Error::Stale)
        );
    }
    assert_eq!(f.bytes("apn"), IDLE.as_bytes());
    drop(io);
    assert_eq!(read(&f, &mut other), Ok(IDLE.len()));
}

#[test]
fn rejects_aliases_wrong_modes_and_replaced_owners() {
    let (f, mut io) = fixture(IDLE.as_bytes());
    for mut bad in [
        f.file("apn"),
        fd(&f, "apn", true),
        File::open(f.0.join("apn")).unwrap(),
    ] {
        assert_eq!(
            io.read_apn(ONE, &mut bad, &mut [0; 128]),
            Err(Error::InvalidArgs)
        );
    }
    for bad in [f.file("apn"), fd(&f, "apn", false)] {
        read(&f, &mut io).unwrap();
        assert_eq!(send(&mut io, bad), Err(Error::InvalidArgs));
    }
    read(&f, &mut io).unwrap();
    let next = Binding {
        generation: 2,
        ..ONE
    };
    io.interrupt(ONE).unwrap();
    io.bind(next).unwrap();
    assert_eq!(send(&mut io, fd(&f, "apn", true)), Err(Error::Stale));
    let set = || ApnSet::new(2, "x", false).unwrap().allow_session_close();
    assert_eq!(
        io.set_apn_on(next, 2, 1, 10, fd(&f, "apn", true), set()),
        Err(Error::WrongState)
    );
    assert_eq!(
        io.set_apn_on(TWO, 2, 1, 10, fd(&f, "apn", true), set()),
        Err(Error::InvalidArgs)
    );
    io.read_apn(next, &mut fd(&f, "apn", false), &mut [0; 128])
        .unwrap();
    fd(&f, "apn", true)
        .set_permissions(Permissions::from_mode(0o644))
        .unwrap();
    assert_eq!(
        io.set_apn_on(next, 2, 1, 10, fd(&f, "apn", true), set()),
        Err(Error::InvalidArgs)
    );
    assert_eq!(f.bytes("apn"), IDLE.as_bytes());
}
