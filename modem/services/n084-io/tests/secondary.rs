// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic SIM2 diagnostic reads only. All files live in a private fixture.
mod support;
use a22x_n084_io::*;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{Seek, SeekFrom};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use support::{Files, ONE, TWO};

const NOW: u64 = 9_000_000_000;
const LIMIT: u64 = 500_000_000;
const FLAGS: i32 = libc::O_NONBLOCK | libc::O_NOFOLLOW;
fn request(op: u64, issued: u64) -> [u8; 56] {
    let words = [1, 1_000_000, 11, 12, issued, op, 0];
    let mut bytes = [0; 56];
    for (out, word) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(words) {
        out.copy_from_slice(&word.to_le_bytes());
    }
    bytes
}
fn owner(f: &Files) -> Io {
    let mut io = Io::new(f.file("lock"), f.file("calls")).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    io
}
fn open(f: &Files, name: &str, flags: i32, mode: u32) -> File {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(mode)
        .custom_flags(flags)
        .open(f.0.join(name))
        .unwrap()
}
fn query(f: &Files) -> File {
    open(f, "query", FLAGS, 0o200)
}
fn send(
    io: &mut Io,
    serial: u64,
    now: u64,
    file: File,
    packet: &[u8; 56],
) -> Result<Delivery, Error> {
    io.submit_on(
        TWO,
        serial,
        now,
        u64::MAX,
        file,
        Command::SecondaryQuery(packet),
    )
}
#[test]
fn three_reads_are_exact_binary_on_the_dedicated_node() {
    let f = Files::new();
    let mut io = owner(&f);
    let watch = f.file("query");
    watch
        .set_permissions(Permissions::from_mode(0o200))
        .unwrap();
    for (seq, op) in [(1, 3), (2, 2), (3, 1)] {
        let now = NOW + (seq - 1) * 60_000_000;
        let packet = request(op, now);
        assert_eq!(
            io.submit(TWO, seq, now, now + 1, Command::SecondaryQuery(&packet)),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            io.submit_on(
                ONE,
                seq,
                now,
                now + 1,
                query(&f),
                Command::SecondaryQuery(&packet)
            ),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            send(&mut io, seq, now, query(&f), &packet),
            Ok(Delivery::Written)
        );
        assert_eq!(watch.metadata().unwrap().len(), 56);
        let mut bytes = [0; 56];
        watch.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(bytes, packet);
        assert_eq!(io.uncertain(), None);
        assert!(f.bytes("calls").is_empty());
    }
    // A diagnostic never consumes the initial calls handle.
    assert_eq!(
        io.submit(ONE, 4, NOW + LIMIT, NOW + LIMIT + 1, Command::ModeGet),
        Ok(Delivery::Written)
    );
    assert_eq!(f.bytes("calls"), b"raw 080a02");
}
#[test]
fn invalid_full_width_words_never_write_pin_or_spend_the_serial() {
    let f = Files::new();
    let mut io = owner(&f);
    let good = request(3, NOW);
    for (word, bad) in [
        (0, 0),
        (0, 2),
        (0, u64::MAX),
        (1, 0),
        (1, u64::MAX),
        (2, 0),
        (2, u64::MAX),
        (3, 0),
        (3, u64::MAX),
        (4, 0),
        (4, u64::MAX),
        (5, 0),
        (5, 4),
        (5, 5),
        (5, 6),
        (5, (1 << 32) + 1),
        (5, u64::MAX),
        (6, 1),
        (6, u64::MAX),
    ] {
        let mut packet = good;
        packet[word * 8..word * 8 + 8].copy_from_slice(&bad.to_le_bytes());
        assert_eq!(
            send(&mut io, 1, NOW, open(&f, "unused", FLAGS, 0o200), &packet),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(f.0.join("unused").metadata().unwrap().len(), 0);
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &good),
        Ok(Delivery::Written)
    )
}
#[test]
fn issue_limit_is_exclusive_independent_of_reply_and_admission_deadlines() {
    let f = Files::new();
    let mut io = owner(&f);
    for (issued, error) in [
        (NOW + 1, Error::Stale),
        (NOW - LIMIT, Error::Timeout),
        (NOW - 4_000_000_000, Error::Timeout),
    ] {
        assert_eq!(
            send(&mut io, 1, NOW, query(&f), &request(1, issued)),
            Err(error)
        )
    }
    let packet = request(2, NOW - LIMIT + 1);
    assert_eq!(
        io.submit_on(
            TWO,
            1,
            NOW,
            NOW,
            query(&f),
            Command::SecondaryQuery(&packet)
        ),
        Err(Error::Timeout)
    );
    assert_eq!(send(&mut io, 0, NOW, query(&f), &packet), Err(Error::Stale));
    assert_eq!(query(&f).metadata().unwrap().len(), 0);
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &packet),
        Ok(Delivery::Written)
    );
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &request(2, NOW)),
        Err(Error::Stale)
    );
    let end = u64::MAX - 1;
    assert_eq!(
        send(&mut io, 2, end, query(&f), &request(1, end)),
        Ok(Delivery::Written)
    );
}
#[test]
fn stale_binding_interruption_and_replayed_issue_are_rejected() {
    let f = Files::new();
    let mut io = owner(&f);
    let future = Binding {
        slot: Slot::Two,
        generation: 2,
    };
    let packet = request(3, NOW);
    assert_eq!(
        io.submit_on(
            future,
            1,
            NOW,
            NOW + 1,
            query(&f),
            Command::SecondaryQuery(&packet)
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &packet),
        Ok(Delivery::Written)
    );
    io.interrupt(TWO).unwrap();
    assert_eq!(
        send(&mut io, 2, NOW + 1, query(&f), &request(2, NOW + 1)),
        Err(Error::Stale)
    );
    assert_eq!(io.bind(TWO), Err(Error::Stale));
    io.bind(future).unwrap();
    assert_eq!(
        send(&mut io, 2, NOW + 1, query(&f), &request(2, NOW + 1)),
        Err(Error::Stale)
    );
    for issued in [NOW - 1, NOW] {
        assert_eq!(
            io.submit_on(
                future,
                2,
                NOW + 1,
                NOW + 2,
                query(&f),
                Command::SecondaryQuery(&request(2, issued))
            ),
            Err(Error::Stale)
        );
    }
    assert_eq!(
        io.submit_on(
            future,
            2,
            NOW + 1,
            NOW + 2,
            query(&f),
            Command::SecondaryQuery(&request(2, NOW + 1))
        ),
        Ok(Delivery::Written)
    )
}
#[test]
fn distinct_lease_excludes_replacement_other_targets_and_second_writer() {
    let f = Files::new();
    let mut io = owner(&f);
    let packet = request(3, NOW);
    for name in ["lock", "calls"] {
        f.file(name)
            .set_permissions(Permissions::from_mode(0o200))
            .unwrap();
        assert_eq!(
            send(&mut io, 1, NOW, open(&f, name, FLAGS, 0o200), &packet),
            Err(Error::Stale)
        );
    }
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &packet),
        Ok(Delivery::Written)
    );
    let next = request(2, NOW + 1);
    assert_eq!(
        send(
            &mut io,
            2,
            NOW + 1,
            open(&f, "replacement", FLAGS, 0o200),
            &next
        ),
        Err(Error::Stale)
    );
    assert_eq!(
        io.ack_inbox(TWO, 2, NOW + 1, NOW + 2, query(&f), 19),
        Err(Error::Stale)
    );
    let mut peer = Io::new(f.file("peer-lock"), f.file("peer-calls")).unwrap();
    peer.bind(TWO).unwrap();
    assert_eq!(
        send(&mut peer, 1, NOW, query(&f), &packet),
        Err(Error::InProgress)
    );
    assert_eq!(
        send(&mut io, 2, NOW + 1, query(&f), &next),
        Ok(Delivery::Written)
    );
}
#[test]
fn wrong_kind_flags_permissions_link_and_offset_are_terminal_before_write() {
    let f = Files::new();
    let mut io = owner(&f);
    let packet = request(3, NOW);
    let inheritable = open(&f, "inheritable", FLAGS, 0o200);
    // SAFETY: change descriptor flags on this private test file only.
    assert_eq!(
        unsafe { libc::fcntl(inheritable.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    let mut pipes = [-1; 2];
    // SAFETY: two available descriptors, both transferred exactly once.
    let (_reader, writer) = unsafe {
        assert_eq!(
            libc::pipe2(pipes.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC),
            0
        );
        use std::os::fd::FromRawFd;
        (OwnedFd::from_raw_fd(pipes[0]), File::from_raw_fd(pipes[1]))
    };
    let mut offset = open(&f, "offset", FLAGS, 0o200);
    offset.seek(SeekFrom::Start(1)).unwrap();
    let linked = open(&f, "linked", FLAGS, 0o200);
    std::fs::hard_link(f.0.join("linked"), f.0.join("alias")).unwrap();
    for fd in [
        writer,
        inheritable,
        offset,
        linked,
        open(&f, "blocking", libc::O_NOFOLLOW, 0o200),
        open(&f, "follow", libc::O_NONBLOCK, 0o200),
        open(&f, "append", FLAGS | libc::O_APPEND, 0o200),
        open(&f, "wrong-mode", FLAGS, 0o600),
        f.file("read-write"),
    ] {
        assert!(matches!(
            send(&mut io, 1, NOW, fd, &packet),
            Err(Error::InvalidArgs | Error::Stale)
        ));
    }
    for entry in f.0.read_dir().unwrap() {
        assert_eq!(entry.unwrap().metadata().unwrap().len(), 0)
    }
    assert_eq!(
        send(&mut io, 1, NOW, query(&f), &packet),
        Ok(Delivery::Written)
    );
}
