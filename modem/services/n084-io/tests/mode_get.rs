// SPDX-License-Identifier: GPL-2.0-or-later
mod support;

use a22x_n084_io::{Command, Delivery, Error, Io, Outcome};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use support::{Files, ONE, TWO};

fn fifo(f: &Files) -> File {
    let path = f.0.join("calls");
    let name = CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: name is a live NUL-terminated path in the private fixture directory.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    open_reader(f)
}

fn open_reader(f: &Files) -> File {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(f.0.join("calls"))
        .unwrap()
}

fn writer(f: &Files) -> File {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(f.0.join("calls"))
        .unwrap()
}

fn received(reader: &mut File) -> Vec<u8> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    bytes
}

#[test]
fn nr_config_is_a_bodyless_get_scoped_to_the_live_line() {
    let f = Files::new();
    let mut reader = fifo(&f);
    let mut io = Io::new(f.file("lease"), writer(&f)).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    for (serial, slot, expected) in [(1, ONE, b"raw 083a02".as_slice()), (2, TWO, b"raw1 083a02")] {
        assert_eq!(
            io.submit_on(slot, serial, 7, 8, writer(&f), Command::NrConfigGet),
            Ok(Delivery::Written)
        );
        assert_eq!(received(&mut reader), expected);
        assert_eq!(io.uncertain(), None);
        assert_eq!(
            io.submit_on(slot, serial, 7, 8, writer(&f), Command::NrConfigGet),
            Err(Error::Stale)
        );
    }
    io.interrupt(ONE).unwrap();
    assert_eq!(
        io.submit_on(ONE, 3, 7, 8, writer(&f), Command::NrConfigGet),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit_on(TWO, 3, 8, 8, writer(&f), Command::NrConfigGet),
        Err(Error::Timeout)
    );
    assert!(received(&mut reader).is_empty());
    assert!(f.bytes("lease").is_empty());
}

#[test]
fn mode_get_uses_only_the_bound_slot_on_the_same_calls_fifo() {
    let f = Files::new();
    let mut reader = fifo(&f);
    let mut io = Io::new(f.file("lease"), writer(&f)).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    for (serial, slot, expected) in [
        (1, ONE, b"raw 080a02".as_slice()),
        (2, TWO, b"raw1 080a02"),
        (3, ONE, b"raw 080a02"),
    ] {
        assert_eq!(
            io.submit_on(slot, serial, 7, 8, writer(&f), Command::ModeGet),
            Ok(Delivery::Written)
        );
        assert_eq!(received(&mut reader), expected);
        assert_eq!(io.uncertain(), None);
    }
    assert!(f.bytes("lease").is_empty());
}

#[test]
fn stale_binding_expiry_foreign_fifo_and_duplicate_emit_nothing() {
    let f = Files::new();
    let other = Files::new();
    let mut reader = fifo(&f);
    let mut foreign = fifo(&other);
    let mut io = Io::new(f.file("lease"), writer(&f)).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    io.interrupt(ONE).unwrap();
    assert_eq!(
        io.submit_on(ONE, 1, 7, 8, writer(&f), Command::ModeGet),
        Err(Error::Stale)
    );
    assert_eq!(
        io.submit_on(TWO, 1, 8, 8, writer(&f), Command::ModeGet),
        Err(Error::Timeout)
    );
    assert_eq!(
        io.submit_on(TWO, 1, 7, 8, writer(&other), Command::ModeGet),
        Err(Error::Stale)
    );
    assert!(received(&mut foreign).is_empty());
    assert_eq!(
        io.submit(TWO, 1, 7, 8, Command::ModeGet),
        Ok(Delivery::Written)
    );
    assert_eq!(
        io.submit_on(TWO, 1, 7, 8, writer(&f), Command::ModeGet),
        Err(Error::Stale)
    );
    assert_eq!(received(&mut reader), b"raw1 080a02");
}

#[test]
fn lost_fifo_reader_leaves_mode_get_unresolved_across_both_slots() {
    let f = Files::new();
    let reader = fifo(&f);
    let mut io = Io::new(f.file("lease"), writer(&f)).unwrap();
    io.bind(ONE).unwrap();
    io.bind(TWO).unwrap();
    let pending = writer(&f);
    drop(reader);
    assert_eq!(
        io.submit_on(TWO, 1, 7, 8, pending, Command::ModeGet),
        Ok(Delivery::Unknown)
    );
    assert_eq!(io.uncertain(), Some((TWO, 1)));
    assert_eq!(io.reconcile(ONE, 1, Outcome::Confirmed), Err(Error::Stale));
    assert_eq!(
        io.reconcile(TWO, 1, Outcome::Unknown),
        Err(Error::InProgress)
    );
    let mut reader = open_reader(&f);
    for slot in [ONE, TWO] {
        assert_eq!(
            io.submit_on(slot, 2, 7, 8, writer(&f), Command::ModeGet),
            Err(Error::InProgress)
        );
    }
    assert_eq!(io.uncertain(), Some((TWO, 1)));
    assert!(received(&mut reader).is_empty());
}
