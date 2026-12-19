// SPDX-License-Identifier: GPL-2.0-or-later
mod support;

use a22x_n084_io::*;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use support::{Files, ONE, TWO};

fn pipe() -> (File, File) {
    let (read, write) = io::pipe().unwrap();
    let files = (
        File::from(OwnedFd::from(read)),
        File::from(OwnedFd::from(write)),
    );
    for file in [&files.0, &files.1] {
        // SAFETY: F_SETFL takes this valid pipe fd and an integer mask.
        assert_eq!(
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
            0
        );
    }
    files
}

#[test]
fn one_owner_even_for_aliased_descriptors() {
    let f = Files::new();
    let lock = f.file("lease");
    let other = lock.try_clone().unwrap();
    let owner = Io::new(lock, f.file("command")).unwrap();
    assert!(matches!(
        Io::new(other, f.file("another")),
        Err(Error::InProgress)
    ));
    assert!(matches!(
        Io::new(f.file("lease"), f.file("another")),
        Err(Error::InProgress)
    ));
    assert!(matches!(
        Io::new(f.file("another"), f.file("command")),
        Err(Error::InProgress)
    ));
    assert!(f.file("lease").try_lock().is_err());
    drop(owner);
    let held = f.file("lease");
    held.try_lock().unwrap();
    assert!(matches!(
        Io::new(f.file("lease"), f.file("command")),
        Err(Error::InProgress)
    ));
    drop(held);
    assert!(matches!(
        Io::new(f.file("lease"), f.file("lease")),
        Err(Error::InvalidArgs)
    ));
    assert!(Io::new(f.file("lease"), f.file("command")).is_ok());
}

#[test]
fn generations_deadlines_and_serials_precede_writes() {
    let f = Files::new();
    let mut io = Io::new(f.file("lease"), f.file("command")).unwrap();
    assert_eq!(
        io.bind(Binding {
            generation: 0,
            ..ONE
        }),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit(ONE, 1, 7, 9, Command::VoiceAnswer),
        Err(Error::Stale)
    );
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    io.interrupt(ONE).unwrap();
    assert_eq!(io.bind(ONE), Err(Error::Stale));
    let next = Binding {
        generation: 2,
        ..ONE
    };
    io.bind(next).unwrap();
    assert_eq!(io.interrupt(ONE), Err(Error::Stale));
    assert_eq!(
        io.submit(ONE, 1, 7, 9, Command::VoiceAnswer),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit(TWO, 1, 9, 9, Command::VoiceList),
        Err(Error::Timeout)
    );
    assert_eq!(
        io.submit(TWO, 0, 7, 9, Command::VoiceList),
        Err(Error::Stale)
    );
    assert!(f.bytes("command").is_empty());
    assert_eq!(
        io.submit(TWO, 1, 7, 9, Command::VoiceAnswer),
        Ok(Delivery::Written)
    );
    assert_eq!(f.bytes("command"), b"answer1");
    assert_eq!(
        io.submit(next, 2, 8, 9, Command::VoiceList),
        Err(Error::WrongState)
    );
    assert_eq!(
        io.submit_on(next, 1, 8, 9, f.file("command"), Command::VoiceList),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit_on(next, 2, 6, 9, f.file("command"), Command::VoiceList),
        Err(Error::Protocol)
    );
    assert_eq!(
        io.submit_on(next, 2, 8, 9, f.file("foreign"), Command::VoiceList),
        Err(Error::Stale)
    );
    assert!(f.bytes("foreign").is_empty());
    assert_eq!(
        io.submit_on(next, 2, 8, 9, f.file("command"), Command::VoiceList),
        Ok(Delivery::Written)
    );
    assert_eq!(f.bytes("command"), b"raw 020602");
    assert_eq!(io.uncertain(), None);
    fs::hard_link(f.0.join("lease"), f.0.join("extra-link")).unwrap();
    assert_eq!(
        io.submit_on(next, 3, 8, 9, f.file("command"), Command::VoiceList),
        Err(Error::Stale)
    );
}

#[test]
fn an_unknown_write_blocks_both_slots_until_exact_reconciliation() {
    let f = Files::new();
    let (reader, mut writer) = pipe();
    // A lost reader makes a real write fail with EPIPE. No device is opened.
    loop {
        match writer.write(&[0; 4096]) {
            Ok(4096) => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            _ => panic!("unexpected pipe result"),
        }
    }
    drop(reader);
    let mut io = Io::new(f.file("lease"), writer.try_clone().unwrap()).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    assert_eq!(
        io.submit(ONE, 2, 4, 9, Command::VoiceHangup),
        Ok(Delivery::Unknown)
    );
    assert_eq!(io.uncertain(), Some((ONE, 2)));
    io.interrupt(ONE).unwrap();
    let next = Binding {
        generation: 2,
        ..ONE
    };
    io.bind(next).unwrap();
    assert_eq!(
        io.submit_on(
            TWO,
            3,
            5,
            9,
            writer.try_clone().unwrap(),
            Command::VoiceAnswer
        ),
        Err(Error::InProgress)
    );
    assert_eq!(
        io.ack_inbox(next, 3, 5, 9, f.file("ack"), 1),
        Err(Error::InProgress)
    );
    assert_eq!(io.reconcile(next, 2, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(io.reconcile(ONE, 3, Outcome::Rejected), Err(Error::Stale));
    assert_eq!(
        io.reconcile(ONE, 2, Outcome::Unknown),
        Err(Error::InProgress)
    );
    assert_eq!(io.uncertain(), Some((ONE, 2)));
    io.reconcile(ONE, 2, Outcome::Confirmed).unwrap();
    assert_eq!(
        io.submit_on(
            TWO,
            2,
            5,
            9,
            writer.try_clone().unwrap(),
            Command::VoiceList
        ),
        Err(Error::Stale)
    );
    let mut reader = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", writer.as_raw_fd()))
        .unwrap();
    while matches!(reader.read(&mut [0; 4096]), Ok(n) if n != 0) {}
    assert_eq!(
        io.submit_on(TWO, 3, 5, 9, writer, Command::VoiceList),
        Ok(Delivery::Written)
    );
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"raw1 020602");
    assert!(f.bytes("ack").is_empty());
}

#[test]
fn inbox_ack_is_pinned_and_shared_with_command_barrier() {
    let f = Files::new();
    let mut io = Io::new(f.file("lease"), f.file("command")).unwrap();
    io.bind(TWO).unwrap();
    assert_eq!(
        io.ack_inbox(TWO, 1, 1, 9, f.file("command"), 0),
        Err(Error::Stale)
    );
    assert_eq!(
        io.ack_inbox(TWO, 1, 1, 9, f.file("ack"), 0),
        Ok(Delivery::Written)
    );
    assert_eq!(f.bytes("ack"), b"0\n");
    assert_eq!(
        io.ack_inbox(TWO, 2, 1, 9, f.file("other"), 1),
        Err(Error::Stale)
    );
    assert_eq!(
        io.ack_inbox(TWO, 2, 1, 9, f.file("ack"), u32::MAX),
        Ok(Delivery::Written)
    );
    assert_eq!(f.bytes("ack"), b"4294967295\n");
    drop(io);
    let mut io = Io::new(f.file("lease"), f.file("command")).unwrap();
    io.bind(TWO).unwrap();
    let (reader, writer) = pipe();
    drop(reader);
    assert_eq!(io.ack_inbox(TWO, 3, 1, 9, writer, 1), Ok(Delivery::Unknown));
    assert_eq!(
        io.submit(TWO, 4, 2, 9, Command::VoiceList),
        Err(Error::InProgress)
    );
    assert_eq!(io.uncertain(), Some((TWO, 3)));
    assert!(f.bytes("command").is_empty());
}

#[test]
fn snapshots_respect_class_cap_and_binding() {
    let f = Files::new();
    let mut io = Io::new(f.file("lease"), f.file("command")).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    assert_eq!(Source::Voice.file_name(Slot::Two).name(), "calls1");
    assert_eq!(Source::Voice.file_name(Slot::One).name(), "calls");
    assert_eq!(
        Source::SimStatus.file_name(Slot::One).directory(),
        "a22x_ccci_runtime_probe"
    );
    assert_eq!(Source::Sim2.file_name(Slot::Two).name(), "sim2_v2");
    assert_eq!(Source::Sms.file_name(Slot::Two).name(), "inbox2");
    assert_eq!(
        io.read(ONE, Source::Sim2, f.file("input"), &mut [0; 32]),
        Err(Error::InvalidArgs)
    );
    for class in [
        Source::State,
        Source::SimStatus,
        Source::Sim2,
        Source::Sms,
        Source::Sec,
        Source::Voice,
    ] {
        let bytes = vec![b'x'; class.limit()];
        fs::write(f.0.join("input"), &bytes).unwrap();
        let mut buf = vec![0; bytes.len()];
        assert_eq!(
            read_source(class, f.file("input"), &mut buf),
            Ok(bytes.len())
        );
        assert_eq!(buf, bytes);
        let len = buf.len() - 1;
        assert_eq!(
            io.read(TWO, class, f.file("input"), &mut buf[..len]),
            Err(Error::TooMany)
        );
        assert!(buf[..len].iter().all(|&b| b == 0));
        fs::write(f.0.join("input"), vec![b'x'; bytes.len() + 1]).unwrap();
        assert_eq!(
            io.read(TWO, class, f.file("input"), &mut buf),
            Err(Error::TooMany)
        );
    }
    io.interrupt(TWO).unwrap();
    assert_eq!(
        io.read(TWO, Source::Voice, f.file("input"), &mut [0; 8]),
        Err(Error::Stale)
    );
}

#[test]
fn partial_or_blocking_pipes_are_never_passed_off_as_snapshots() {
    let (reader, mut writer) = pipe();
    writer.write_all(b"1 0 010203\n").unwrap();
    assert_eq!(
        read_source(Source::Voice, reader, &mut [0; 64]),
        Err(Error::InProgress)
    );
    let (reader, mut writer) = pipe();
    writer.write_all(b"1 0 010203\n").unwrap();
    drop(writer);
    assert_eq!(read_source(Source::Voice, reader, &mut [0; 64]), Ok(11));
    let (reader, _writer) = io::pipe().unwrap();
    assert_eq!(
        read_source(
            Source::State,
            File::from(OwnedFd::from(reader)),
            &mut [0; 8]
        ),
        Err(Error::InvalidArgs)
    );
}

#[test]
fn clock_domains_are_explicit() {
    let start = clock().unwrap();
    let end = clock().unwrap();
    assert!(start.boot_ns > 0 && end.boot_ns >= start.boot_ns);
    assert!(start.monotonic_ns > 0 && end.monotonic_ns >= start.monotonic_ns);
    assert!(end.realtime_ns > 0);
}

#[test]
fn one_session_cannot_claim_another_sessions_receipt_or_command_node() {
    let f = Files::new();
    let mut first = Io::new(f.file("lock1"), f.file("cmd1")).unwrap();
    let mut second = Io::new(f.file("lock2"), f.file("cmd2")).unwrap();
    first.bind(ONE).unwrap();
    second.bind(TWO).unwrap();
    assert_eq!(
        first.ack_inbox(ONE, 1, 1, 2, f.file("ack"), 5),
        Ok(Delivery::Written)
    );
    assert_eq!(
        second.ack_inbox(TWO, 1, 1, 2, f.file("ack"), 7),
        Err(Error::InProgress)
    );
    assert_eq!(
        second.ack_inbox(TWO, 1, 1, 2, f.file("cmd1"), 8),
        Err(Error::InProgress)
    );
    assert!(matches!(
        Io::new(f.file("lock3"), f.file("ack")),
        Err(Error::InProgress)
    ));
    assert_eq!(f.bytes("ack"), b"5\n");
    assert!(f.bytes("cmd1").is_empty());
}

#[test]
fn wrong_access_mode_stale_offset_and_malformed_commands_never_enter_write() {
    let f = Files::new();
    let mut cmd = f.file("cmd");
    cmd.write_all(b"unchanged").unwrap();
    assert!(matches!(Io::new(f.file("owner"), cmd), Err(Error::Stale)));
    let cmd = File::open(f.0.join("cmd")).unwrap();
    assert!(matches!(
        Io::new(f.file("owner"), cmd),
        Err(Error::InvalidArgs)
    ));
    let mut io = Io::new(f.file("owner"), f.file("cmd")).unwrap();
    io.bind(ONE).unwrap();
    assert_eq!(
        io.submit(
            ONE,
            1,
            2,
            3,
            Command::VoiceStart {
                number: "1\nhangup"
            }
        ),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        io.submit(ONE, 2, 2, 3, Command::Ussd(&[0; 185])),
        Err(Error::InvalidArgs)
    );
    assert_eq!(io.uncertain(), None);
    assert_eq!(f.bytes("cmd"), b"unchanged");
}
