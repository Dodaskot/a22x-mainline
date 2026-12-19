// SPDX-License-Identifier: GPL-2.0-or-later
mod support;

use a22x_n084_io::*;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use support::{Files, ONE, TWO};

const NOW: u64 = 4_000_000_000;
const UNTIL: u64 = NOW + 100_000_000;

fn writer(f: &Files, name: &str, mode: u32) -> File {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .mode(mode)
        .open(f.0.join(name))
        .unwrap()
}

fn owner(f: &Files, calls: File) -> Io {
    let mut transport = Io::new(f.file("lease"), calls).unwrap();
    transport.bind(ONE).unwrap();
    transport.bind(TWO).unwrap();
    transport
}

// Synthetic version-1 HOME request, 21 unsigned little-endian words.
fn packet(channel: u64) -> [u8; 168] {
    let words = [
        1, channel, 1_000_000, 2_000_000, 2, 10, NOW, UNTIL, 6, 1, 2, 3, 5_000_000, 2, 0, 2, 4, 5,
        6_000_000, 2, 9,
    ];
    let mut bytes = [0; 168];
    for (out, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        out.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn initial(name: &[u8]) -> [u8; 320] {
    let mut body = [0; 320];
    body[..2].copy_from_slice(&[1, 1]);
    body[4..4 + name.len()].copy_from_slice(name);
    body[105..111].copy_from_slice(&[21, 0, 0, 0, 6, 2]);
    body
}

#[test]
fn binary_home_and_ascii_initial_use_separate_endpoints_on_both_slots() {
    assert_eq!(FileName::HomeRequest.name(), "home_request_v1");
    assert_eq!(
        FileName::HomeRequest.directory(),
        FileName::Calls.directory()
    );
    for (binding, channel, prefix) in [(ONE, 193, "raw 0d2503"), (TWO, 195, "raw1 0d2503")] {
        let f = Files::new();
        let mut io = owner(&f, writer(&f, "calls", 0o600));
        let p = packet(channel);
        assert_eq!(
            io.submit(binding, 1, NOW, UNTIL, Command::HomeBegin(&p)),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            io.submit_on(
                binding,
                1,
                NOW,
                UNTIL,
                writer(&f, "home", 0o200),
                Command::HomeBegin(&p)
            ),
            Ok(Delivery::Written)
        );
        assert!(f.bytes("calls").is_empty());
        assert_eq!(
            io.submit_on(
                binding,
                1,
                NOW,
                UNTIL,
                writer(&f, "home", 0o200),
                Command::HomeBegin(&p)
            ),
            Err(Error::Stale)
        );
        let body = initial(b"test-apn.invalid");
        let text = body.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let expected = format!("{prefix}{text}");
        assert_eq!(
            io.submit(binding, 2, NOW, UNTIL, Command::InitialSubmit(&body)),
            Ok(Delivery::Written)
        );
        assert_eq!(f.bytes("calls"), expected.as_bytes());
        assert_eq!(io.uncertain(), None);
        writer(&f, "home", 0o200)
            .set_permissions(Permissions::from_mode(0o600))
            .unwrap();
        assert_eq!(f.bytes("home"), p);
    }
}

#[test]
fn home_checks_channel_words_and_both_deadlines_before_writing() {
    let f = Files::new();
    let mut io = owner(&f, writer(&f, "calls", 0o600));
    let mut begin = |packet: &[u8; 168], now, deadline| {
        io.submit_on(
            TWO,
            1,
            now,
            deadline,
            writer(&f, "home", 0o200),
            Command::HomeBegin(packet),
        )
    };
    let p = packet(195);
    let max = u64::from(u32::MAX);
    for (i, bad) in [
        (0, 2),
        (1, 193),
        (1, 194),
        (2, 0),
        (2, 999_999),
        (2, (1 << 32) * 1_000_000),
        (3, 0),
        (3, NOW + 1),
        (4, 0),
        (4, max),
        (5, max - 1),
        (6, NOW + 1),
        (7, UNTIL - 1),
        (7, UNTIL + 1),
        (8, 7),
        (9, 0),
        (10, 4),
        (11, u64::MAX),
        (12, 999_999),
        (13, 3),
        (14, u64::MAX - 1),
        (15, 5),
        (16, 6),
        (17, 0),
        (18, NOW + 1),
        (19, 5),
        (20, u64::MAX),
    ] {
        let mut bad_packet = p;
        bad_packet[i * 8..i * 8 + 8].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(
            begin(&bad_packet, NOW, UNTIL),
            Err(Error::InvalidArgs),
            "word {i}"
        );
    }
    assert_eq!(begin(&p, NOW - 1, UNTIL), Err(Error::Stale));
    assert_eq!(begin(&p, UNTIL, UNTIL + 1), Err(Error::Timeout));
    assert_eq!(begin(&p, NOW, NOW), Err(Error::Timeout));
    assert_eq!(writer(&f, "home", 0o200).metadata().unwrap().len(), 0);
    // The other slot may be absent only at its boundary.
    let mut absent = p;
    absent[11 * 8..12 * 8].copy_from_slice(&2_u64.to_le_bytes());
    absent[13 * 8..14 * 8].copy_from_slice(&3_u64.to_le_bytes());
    assert_eq!(begin(&absent, UNTIL - 1, UNTIL), Ok(Delivery::Written));
}

#[test]
fn initial_rejects_noncanonical_names_and_nonzero_reserved_bytes() {
    let f = Files::new();
    let mut io = owner(&f, writer(&f, "calls", 0o600));
    let mut send = |body: &[u8; 320]| {
        io.submit_on(
            TWO,
            1,
            NOW,
            UNTIL,
            writer(&f, "calls", 0o600),
            Command::InitialSubmit(body),
        )
    };
    for name in [
        &b""[..],
        b"A",
        b"-a",
        b"b-",
        b"a..b",
        b"a.",
        b".a",
        b"a b",
        b"b_",
        b"b\0a",
        b"a\n",
        b"\x80",
        &[b'a'; 64],
        format!("{}.{}", "a".repeat(63), "b".repeat(36)).as_bytes(),
        &[b'c'; 101],
    ] {
        assert_eq!(send(&initial(name)), Err(Error::InvalidArgs));
    }
    for i in (0..4).chain(6..320) {
        let mut body = initial(b"a");
        body[i] ^= 0xff;
        assert_eq!(send(&body), Err(Error::InvalidArgs), "byte {i}");
    }
    assert!(f.bytes("calls").is_empty());
    let name = format!("{}.{}", "a".repeat(63), "1".repeat(35));
    assert_eq!(send(&initial(name.as_bytes())), Ok(Delivery::Written));
    assert_eq!(f.bytes("calls").len(), 651);
}

#[test]
fn home_pins_a_distinct_write_only_node_and_rejects_replacement() {
    let f = Files::new();
    let mut io = owner(&f, writer(&f, "calls", 0o600));
    let p = packet(193);
    let send =
        |io: &mut Io, fd, serial| io.submit_on(ONE, serial, NOW, UNTIL, fd, Command::HomeBegin(&p));
    for fd in [
        writer(&f, "calls", 0o600),
        f.file("rw"),
        writer(&f, "bad", 0o600),
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o200)
            .open(f.0.join("blocking"))
            .unwrap(),
    ] {
        assert_eq!(send(&mut io, fd, 1), Err(Error::InvalidArgs));
    }
    assert_eq!(
        send(&mut io, writer(&f, "home", 0o200), 1),
        Ok(Delivery::Written)
    );
    assert_eq!(
        send(&mut io, writer(&f, "different", 0o200), 2),
        Err(Error::Stale)
    );
    assert_eq!(
        io.ack_inbox(TWO, 2, NOW, UNTIL, writer(&f, "home", 0o200), 1),
        Err(Error::Stale)
    );
    let mut other = Io::new(f.file("second"), writer(&f, "second-calls", 0o600)).unwrap();
    other.bind(ONE).unwrap();
    assert_eq!(
        send(&mut other, writer(&f, "home", 0o200), 1),
        Err(Error::InProgress)
    );
    assert_eq!(
        io.submit_on(
            TWO,
            2,
            NOW,
            UNTIL,
            writer(&f, "home", 0o200),
            Command::InitialSubmit(&initial(b"a"))
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit_on(
            TWO,
            2,
            NOW,
            UNTIL,
            f.file("calls"),
            Command::InitialSubmit(&initial(b"a"))
        ),
        Err(Error::InvalidArgs)
    );
    assert!(f.bytes("calls").is_empty());
    drop(io);
    assert_eq!(
        send(&mut other, writer(&f, "home", 0o200), 1),
        Ok(Delivery::Written)
    );
}

fn full_pipe() -> (io::PipeReader, File) {
    let (reader, writer) = io::pipe().unwrap();
    let mut file = File::from(OwnedFd::from(writer));
    // SAFETY: F_SETFL takes an integer status mask and a borrowed live fd.
    assert_eq!(
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) },
        0
    );
    loop {
        match file.write(&[0; 4096]) {
            Ok(4096) => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return (reader, file),
            _ => panic!("unexpected pipe result"),
        }
    }
}

#[test]
fn ims2_exact_d18_frames_reject_primary_before_consuming_the_descriptor() {
    let define = format!(
        "raw1 0d0103010606494d53{}03{}",
        "00".repeat(120),
        "00".repeat(15)
    );
    let activate = format!("raw1 0d04030306{}", "00".repeat(239));
    for (first, expected, size) in [(true, define, 295), (false, activate, 493)] {
        for fresh in [false, true] {
            let f = Files::new();
            let mut io = owner(&f, writer(&f, "calls", 0o600));
            let mut send = |b| {
                let command = if first {
                    Command::Ims2Define
                } else {
                    Command::Ims2Activate
                };
                if fresh {
                    io.submit_on(b, 1, NOW, UNTIL, writer(&f, "calls", 0o600), command)
                } else {
                    io.submit(b, 1, NOW, UNTIL, command)
                }
            };
            assert_eq!(send(ONE), Err(Error::InvalidArgs));
            assert!(f.bytes("calls").is_empty());
            assert_eq!(send(TWO), Ok(Delivery::Written));
            assert_eq!(send(TWO), Err(Error::Stale));
            assert_eq!(f.bytes("calls").len(), size);
            assert_eq!(f.bytes("calls"), expected.as_bytes());
        }
    }
}

#[test]
fn ims2_rechecks_bound_slot_serial_clock_and_calls_node() {
    let f = Files::new();
    let mut io = owner(&f, writer(&f, "calls", 0o600));
    for file in [f.file("calls"), writer(&f, "other", 0o600)] {
        assert!(io
            .submit_on(TWO, 1, NOW, UNTIL, file, Command::Ims2Define)
            .is_err());
    }
    let calls = || writer(&f, "calls", 0o600);
    assert_eq!(
        io.submit_on(ONE, 1, NOW, UNTIL, calls(), Command::Ims2Activate),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        io.submit_on(TWO, 1, UNTIL, UNTIL, calls(), Command::Ims2Define),
        Err(Error::Timeout)
    );
    io.interrupt(TWO).unwrap();
    let next = Binding {
        generation: TWO.generation + 1,
        ..TWO
    };
    io.bind(next).unwrap();
    assert_eq!(
        io.submit_on(TWO, 1, NOW, UNTIL, calls(), Command::Ims2Activate),
        Err(Error::Stale)
    );
    assert!(f.bytes("calls").is_empty());
    assert!(f.bytes("other").is_empty());
    assert_eq!(io.uncertain(), None);
}

#[test]
fn uncertain_ims2_delivery_blocks_all_followups_across_rebind() {
    for command in [Command::Ims2Define, Command::Ims2Activate] {
        let f = Files::new();
        let (reader, calls) = full_pipe();
        drop(reader);
        let mut io = owner(&f, calls.try_clone().unwrap());
        assert_eq!(
            io.submit_on(TWO, 3, NOW, UNTIL, calls, command),
            Ok(Delivery::Unknown)
        );
        assert_eq!(io.uncertain(), Some((TWO, 3)));
        io.interrupt(TWO).unwrap();
        let next = Binding {
            generation: 2,
            ..TWO
        };
        io.bind(next).unwrap();
        assert_eq!(
            io.submit(next, 4, NOW, UNTIL, Command::Ims2Activate),
            Err(Error::InProgress)
        );
        assert_eq!(
            io.submit(ONE, 4, NOW, UNTIL, Command::VoiceList),
            Err(Error::InProgress)
        );
        assert_eq!(io.reconcile(next, 3, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(io.uncertain(), Some((TWO, 3)));
    }
}

#[test]
fn uncertain_profile_delivery_blocks_both_sims_and_all_channels() {
    for home in [true, false] {
        let f = Files::new();
        let (calls_reader, calls) = full_pipe();
        drop(calls_reader);
        let (home_reader, request) = full_pipe();
        drop(home_reader);
        let mut io = owner(&f, calls.try_clone().unwrap());
        let p = packet(195);
        let b = initial(b"test.invalid");
        let sent = if home {
            io.submit_on(
                TWO,
                7,
                NOW,
                UNTIL,
                request.try_clone().unwrap(),
                Command::HomeBegin(&p),
            )
        } else {
            io.submit(TWO, 7, NOW, UNTIL, Command::InitialSubmit(&b))
        };
        assert_eq!(sent, Ok(Delivery::Unknown));
        assert_eq!(io.uncertain(), Some((TWO, 7)));
        io.interrupt(TWO).unwrap();
        let next = Binding {
            generation: 2,
            ..TWO
        };
        io.bind(next).unwrap();
        assert_eq!(
            io.submit_on(next, 8, NOW, UNTIL, request, Command::HomeBegin(&p)),
            Err(Error::InProgress)
        );
        assert_eq!(
            io.submit_on(
                ONE,
                8,
                NOW,
                UNTIL,
                calls.try_clone().unwrap(),
                Command::InitialSubmit(&b)
            ),
            Err(Error::InProgress)
        );
        assert_eq!(
            io.ack_inbox(ONE, 8, NOW, UNTIL, f.file("ack"), 1),
            Err(Error::InProgress)
        );
        assert_eq!(io.reconcile(next, 7, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(
            io.reconcile(TWO, 7, Outcome::Unknown),
            Err(Error::InProgress)
        );
        io.reconcile(TWO, 7, Outcome::Rejected).unwrap();
        assert_eq!(
            io.submit_on(next, 7, NOW, UNTIL, calls, Command::InitialSubmit(&b)),
            Err(Error::Stale)
        );
        assert!(f.bytes("ack").is_empty());
    }
}

#[test]
fn home_begin_keeps_request_fd_open_until_release_home() {
    use std::io::Read;
    use std::os::fd::FromRawFd;
    fn nonblock_pipe() -> (File, File) {
        let mut fds = [-1; 2];
        // SAFETY: valid 2-element array for pipe2.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) },
            0
        );
        // SAFETY: fds were just created by pipe2 and are uniquely owned here.
        unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
    }
    let f = Files::new();
    let (_calls_r, calls_w) = nonblock_pipe();
    let mut io = owner(&f, calls_w);
    let (mut home_r, home_w) = nonblock_pipe();
    let p = packet(193);
    assert_eq!(
        io.submit_on(ONE, 1, NOW, UNTIL, home_w, Command::HomeBegin(&p)),
        Ok(Delivery::Written)
    );
    let mut buf = [0_u8; 168];
    home_r.read_exact(&mut buf).unwrap();
    assert_eq!(buf, p);
    // Writer fd must still be open (WouldBlock, not EOF) so kernel d17_lookup_release
    // does not cancel an unclaimed HOME request before d17_lookup_tick commits it.
    let mut probe = [0_u8; 1];
    assert_eq!(
        home_r.read(&mut probe).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    io.release_home();
    assert_eq!(home_r.read(&mut probe).unwrap(), 0);
}

#[test]
fn a_kernel_refusal_is_not_an_uncertain_delivery() {
    let f = Files::new();
    let (_reader, calls) = full_pipe();
    let mut io = owner(&f, calls.try_clone().unwrap());
    assert_eq!(
        io.submit_on(TWO, 3, NOW, UNTIL, calls, Command::Ims2Define),
        Err(Error::InProgress)
    );
    assert_eq!(io.uncertain(), None);
}
