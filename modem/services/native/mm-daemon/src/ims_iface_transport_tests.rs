//! Disk protocol exercised on an isolated directory under TMPDIR. No
//! socket, device, radio source or child process exists in this fixture.
use super::*;
use a22x_telephony::subscription::Slot;
use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};

const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 4,
};
const SERIAL: u64 = 42;

impl Transport {
    pub(crate) fn interface_fixture(owner: Binding) -> (Self, PathBuf) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("iface-{}-{seq}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let directory = File::open(&root).unwrap();
        directory.try_lock().unwrap();
        let io = Self {
            directory,
            root: root.clone(),
            endpoint: Endpoint::JournalOnly(owner),
            epoch: 9,
            next: 0,
            stopped: false,
            data_stop: false,
            open: Default::default(),
            reserved: 0,
            untracked: 0,
            interface: None,
            beside: false,
        };
        (io, root)
    }

    /// The line whose card the fixture confirms from now on.
    pub(crate) fn fixture_line(&mut self, owner: Binding) {
        self.endpoint = Endpoint::JournalOnly(owner);
    }
}

fn reserved() -> (Transport, Attempt, PathBuf) {
    let (mut io, _) = Transport::interface_fixture(TWO);
    let attempt = io.reserve_interface(TWO, SERIAL).unwrap();
    let path = io.marker(attempt.tag);
    let body = fs::read(&path).unwrap();
    assert_eq!(body, attempt.prefix);
    assert_eq!(body.len(), MARKER_BYTES);
    assert_eq!(&body[..6], b"MMIO02");
    assert_eq!(body[8], OpKind::Interface as u8);
    io.confirm_interface(attempt, SERIAL).unwrap();
    (io, attempt, path)
}

fn fenced(io: &mut Transport, attempt: Attempt) {
    assert!(io.interface.is_some_and(|c| c.attempt == attempt));
    assert_eq!(io.ready(), Err(Error::InProgress));
    assert_eq!(io.confirm_interface(attempt, SERIAL), Err(Error::Aborted));
    assert_eq!(io.settle_interface(attempt, SERIAL), Err(Error::Aborted));
    assert!(io.reserve_interface(TWO, SERIAL + 1).is_err());
    assert!(io.reserve(ONE, SERIAL + 2, 1).is_err());
}

#[test]
fn configure_requires_only_sim2_and_releases_exclusivity_once() {
    let (mut io, _) = Transport::interface_fixture(TWO);
    assert_eq!(io.confirm_line(ONE), Err(Error::Stale));
    for (owner, serial) in [
        (ONE, SERIAL),
        (
            Binding {
                generation: 0,
                ..TWO
            },
            SERIAL,
        ),
        (
            Binding {
                generation: u64::MAX,
                ..TWO
            },
            SERIAL,
        ),
        (TWO, 0),
        (TWO, i64::MAX as u64 + 1),
    ] {
        assert!(matches!(
            io.reserve_interface(owner, serial),
            Err(Error::Stale)
        ));
    }
    assert_eq!(io.next, 0);
    io.journal_idle().unwrap();
    let a = io.reserve_interface(TWO, SERIAL).unwrap();
    assert_eq!(a.tag, (9 << 32) | 1);
    assert_eq!(io.journal_idle(), Err(Error::InProgress));
    assert!(matches!(
        io.reserve_interface(TWO, SERIAL + 1),
        Err(Error::InProgress)
    ));
    assert!(io.reserve_home(ONE, SERIAL + 1).is_err());
    let file = io.interface.unwrap().file;
    assert_eq!(
        io.journal_home(HomeClaim { attempt: a, file }),
        Err(Error::Stale)
    );
    io.confirm_interface(a, SERIAL).unwrap();
    io.settle_interface(a, SERIAL).unwrap();
    assert!(io.interface.is_none());
    assert!(!io.marker(a.tag).exists());
    io.journal_idle().unwrap();
    assert_eq!(io.settle_interface(a, SERIAL), Err(Error::Aborted));
    assert!(io.ready().is_err());
}

#[test]
fn home_and_generic_markers_do_not_establish_a_configure_claim() {
    let (mut io, _) = Transport::interface_fixture(TWO);
    assert!(io.reserve_home(TWO, SERIAL).is_err());
    let home = io.reserve_home(ONE, SERIAL).unwrap();
    assert!(io.reserve_interface(TWO, SERIAL + 1).is_err());
    io.journal_home(home).unwrap();
    io.settle_home(home).unwrap();
    // Generic part reservations still coexist as required by their own
    // protocol. A byte-valid SIM2 prefix alone cannot establish Configure.
    let a = io.reserve(TWO, SERIAL + 1, 0).unwrap();
    let b = io.reserve(ONE, SERIAL + 2, 1).unwrap();
    io.settle(b).unwrap();
    assert!(io.interface.is_none());
    assert_eq!(io.confirm_interface(a, SERIAL + 1), Err(Error::Aborted));
    assert!(io.marker(a.tag).exists() && io.ready().is_err());
}

#[test]
fn tag_serial_owner_part_and_transport_epoch_cannot_be_substituted() {
    for case in 0..8 {
        let (mut io, a, path) = reserved();
        let mut serial = SERIAL;
        let mut offered = a;
        match case {
            0 => offered = Attempt::with_op(a.tag, ONE, SERIAL, 0, OpKind::Interface),
            1 => {
                offered = Attempt::with_op(
                    a.tag,
                    Binding {
                        generation: 8,
                        ..TWO
                    },
                    SERIAL,
                    0,
                    OpKind::Interface,
                )
            }
            2 => offered = Attempt::with_op(a.tag, TWO, SERIAL, 1, OpKind::Interface),
            3 => offered = Attempt::with_op(a.tag + 1, TWO, SERIAL, 0, OpKind::Interface),
            4 => offered = Attempt::with_op(a.tag, TWO, SERIAL + 1, 0, OpKind::Interface),
            5 => serial += 1,
            6 => io.epoch += 1,
            _ => offered = Attempt::with_op(a.tag, TWO, SERIAL, 0, OpKind::HomeBegin),
        }
        assert_eq!(io.confirm_interface(offered, serial), Err(Error::Aborted));
        fenced(&mut io, a);
        assert_eq!(fs::read(path).unwrap(), a.prefix);
    }
}

#[test]
fn a_later_request_does_not_take_the_entry_away() {
    // A data connection begins while the address is being set up.
    for settled in [false, true] {
        let (mut io, a, path) = reserved();
        let b = io.reserve(ONE, SERIAL + 1, 1).unwrap();
        if settled {
            io.settle(b).unwrap();
        }
        io.confirm_interface(a, SERIAL).unwrap();
        io.settle_interface(a, SERIAL).unwrap();
        assert!(!path.exists() && io.ready().is_ok());
        assert_eq!(io.marker(b.tag).exists(), !settled);
    }
}

#[test]
fn saved_device_inode_and_both_change_time_fields_must_match() {
    for field in 0..4 {
        let (mut io, a, path) = reserved();
        let stamp = &mut io.interface.as_mut().unwrap().file;
        match field {
            0 => stamp.0 ^= 1,
            1 => stamp.1 ^= 1,
            2 => stamp.2 ^= 1,
            _ => stamp.3 ^= 1,
        }
        assert_eq!(io.confirm_interface(a, SERIAL), Err(Error::Aborted));
        fenced(&mut io, a);
        assert_eq!(fs::read(path).unwrap(), a.prefix);
    }
}

#[test]
fn losing_the_only_entry_does_not_authorize_another_configure() {
    let (mut io, a, path) = reserved();
    let retained = io.root.join("retained");
    fs::rename(&path, &retained).unwrap();
    assert!(matches!(
        io.reserve_interface(TWO, SERIAL + 1),
        Err(Error::Aborted)
    ));
    assert_eq!(io.next, 1);
    fenced(&mut io, a);
    assert_eq!(fs::read(retained).unwrap(), a.prefix);
}

#[test]
fn even_identical_bytes_in_the_same_inode_cannot_replace_the_original_stamp() {
    let (mut io, a, path) = reserved();
    let original = identity(&path.metadata().unwrap());
    // Let the filesystem change its timestamp before the synthetic rewrite.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&path, a.prefix).unwrap();
    let current = identity(&path.metadata().unwrap());
    assert_eq!((original.0, original.1), (current.0, current.1));
    assert_ne!((original.2, original.3), (current.2, current.3));
    assert_eq!(io.confirm_interface(a, SERIAL), Err(Error::Aborted));
    fenced(&mut io, a);
    assert_eq!(fs::read(path).unwrap(), a.prefix);
}

#[test]
fn settle_rechecks_the_original_entry_after_a_good_confirmation() {
    for case in [0, 1, 2, 3, 4, 5, 7, 8] {
        let (mut io, a, path) = reserved();
        let saved = io.root.join("retained");
        match case {
            0 => {
                fs::rename(&path, &saved).unwrap();
                fs::copy(&saved, &path).unwrap();
                assert_eq!(fs::read(&path).unwrap(), a.prefix);
                assert_ne!(
                    saved.metadata().unwrap().ino(),
                    path.metadata().unwrap().ino()
                );
            }
            1 => fs::rename(&path, &saved).unwrap(),
            2 => fs::hard_link(&path, &saved).unwrap(),
            3 => {
                fs::rename(&path, &saved).unwrap();
                symlink(&saved, &path).unwrap();
            }
            4 => fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap(),
            5 => fs::write(
                &path,
                Attempt::with_op(a.tag, TWO, SERIAL + 1, 0, OpKind::Interface).prefix,
            )
            .unwrap(),
            7 => fs::write(&path, &a.prefix[..MARKER_BYTES - 1]).unwrap(),
            _ => {
                let retained = io.root.with_extension("retained");
                fs::rename(&io.root, &retained).unwrap();
                fs::DirBuilder::new().mode(0o700).create(&io.root).unwrap();
                fs::copy(retained.join(path.file_name().unwrap()), &path).unwrap();
            }
        }
        assert_eq!(io.settle_interface(a, SERIAL), Err(Error::Aborted));
        fenced(&mut io, a);
        assert!(path.exists() || saved.exists());
    }
}

#[test]
fn home_secondary_and_op_markers_encode_distinct_operation_codes() {
    let (mut io, _) = Transport::interface_fixture(ONE);
    let home = io.reserve_home(ONE, 17).unwrap();
    let home_bytes = fs::read(io.marker(home.attempt.tag)).unwrap();
    assert_eq!(home_bytes.len(), MARKER_BYTES);
    assert_eq!(&home_bytes[..6], b"MMIO02");
    assert_eq!(home_bytes[8], OpKind::HomeBegin as u8);
    assert_eq!(
        io.confirm_exclusive(home, a22x_n084_io::Slot::One, OpKind::Secondary),
        Err(Error::Stale)
    );
    let wrong_op = HomeClaim {
        attempt: Attempt::with_op(home.attempt.tag, ONE, 17, 0, OpKind::Secondary),
        ..home
    };
    assert_eq!(io.journal_home(wrong_op), Err(Error::Stale));
    io.journal_home(home).unwrap();
    io.settle_home(home).unwrap();

    let secondary = io.reserve_secondary(TWO, 18).unwrap();
    let sec_bytes = fs::read(io.marker(secondary.attempt.tag)).unwrap();
    assert_eq!(sec_bytes[8], OpKind::Secondary as u8);
    assert_eq!(io.journal_home(secondary), Err(Error::Stale));
    assert!(!io.finish_secondary(secondary, None).unwrap());

    let sms = io.reserve_op(TWO, 19, 3, OpKind::SmsSubmit).unwrap();
    let sms_bytes = fs::read(io.marker(sms.tag)).unwrap();
    assert_eq!(sms_bytes[6], 2);
    assert_eq!(sms_bytes[7], 3);
    assert_eq!(sms_bytes[8], OpKind::SmsSubmit as u8);
    io.settle(sms).unwrap();
}

#[test]
fn registration_queries_overlap_shared_operations_but_no_exclusive_claim() {
    use a22x_ims_access::Query;
    let query = |io: &mut Transport, n| io.access_query(ONE, n, &Query::Identity, true, u64::MAX);
    let (mut io, _) = Transport::interface_fixture(ONE);
    // This fixture has no device, so the marker is retired and none stays.
    assert_eq!(query(&mut io, 1), Err(Error::Unsupported));
    io.journal_idle().unwrap();
    assert_eq!(io.next, 1);
    // A call in progress keeps its own marker.
    let call = io.reserve_op(ONE, 2, 0, OpKind::CsDial).unwrap();
    assert_eq!(query(&mut io, 3), Err(Error::Unsupported));
    assert!(io.marker(call.tag).exists());
    io.settle(call).unwrap();
    // HOME and the SIM2 bearer must stay the last reservation.
    let home = io.reserve_home(ONE, 4).unwrap();
    let before = io.next;
    assert_eq!(query(&mut io, 5), Ok(false));
    assert_eq!(io.next, before);
    io.journal_home(home).unwrap();
    io.settle_home(home).unwrap();
    let bearer = io.reserve_interface(TWO, 6).unwrap();
    assert_eq!(query(&mut io, 7), Ok(false));
    io.confirm_interface(bearer, 6).unwrap();
    io.settle_interface(bearer, 6).unwrap();
    io.unknown();
    assert!(query(&mut io, 8).is_err());
}

/// The power hold sees a journaled write as pending from its marker until
/// its settlement, and counts every reservation.
#[test]
fn a_marker_is_a_pending_write_until_it_is_settled() {
    let (mut io, _) = Transport::interface_fixture(TWO);
    assert_eq!(io.writes(), (false, 0, 0));
    let a = io.reserve_interface(TWO, SERIAL).unwrap();
    assert_eq!(io.writes(), (true, 1, 0));
    io.confirm_interface(a, SERIAL).unwrap();
    assert_eq!(io.writes(), (true, 1, 0));
    io.settle_interface(a, SERIAL).unwrap();
    assert_eq!(io.writes(), (false, 1, 0));
    // A failed settlement leaves it pending, as the marker itself.
    assert_eq!(io.settle_interface(a, SERIAL), Err(Error::Aborted));
    assert_eq!(io.writes(), (false, 1, 0));
}
