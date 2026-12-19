//! The private peer never receives a packet. We exercise only synthetic
//! journal reservations in a newly created test-specific directory.
use super::*;
use std::os::unix::fs::DirBuilderExt;
use std::sync::atomic::{AtomicUsize, Ordering};

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
static SEQ: AtomicUsize = AtomicUsize::new(1);

fn fixture() -> (Transport, UnixDatagram, PathBuf) {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("home-{}-{n}", std::process::id()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&path)
        .unwrap();
    let socket = path.join("peer.sock");
    let peer = UnixDatagram::bind(&socket).unwrap();
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).unwrap();
    let uid = path.metadata().unwrap().uid();
    let transport = Transport::attach(Configuration::Datagram(&path), uid, 9).unwrap();
    (transport, peer, path)
}

#[test]
fn own_marker_has_exact_binding_serial_and_epoch_and_retires_once() {
    let (mut io, _peer, _path) = fixture();
    assert!(io
        .reserve_home(
            Binding {
                slot: Slot::Two,
                ..OWNER
            },
            7
        )
        .is_err());
    assert!(io
        .reserve_home(
            Binding {
                generation: 0,
                ..OWNER
            },
            7
        )
        .is_err());
    assert!(io.reserve_home(OWNER, 0).is_err());
    io.journal_idle().unwrap();
    let claim = io.reserve_home(OWNER, 42).unwrap();
    assert_eq!(claim.attempt.tag, (9 << 32) | 1);
    let marker = io.marker(claim.attempt.tag);
    let raw = std::fs::read(&marker).unwrap();
    assert_eq!(raw.len(), MARKER_BYTES);
    assert_eq!(&raw[..6], b"MMIO02");
    assert_eq!(raw[6], 1);
    assert_eq!(raw[7], 0);
    assert_eq!(raw[8], OpKind::HomeBegin as u8);
    assert_eq!(&raw[9..16], &[0; 7]);
    assert_eq!(&raw[16..24], &OWNER.generation.to_le_bytes());
    assert_eq!(&raw[24..32], &claim.attempt.tag.to_le_bytes());
    assert_eq!(&raw[32..40], &42u64.to_le_bytes());
    assert!(io.journal_idle().is_err());
    io.journal_home(claim).unwrap();
    for wrong in [
        Attempt::fixture_op(claim.attempt.tag, OWNER, 43, 0, OpKind::HomeBegin),
        Attempt::fixture_op(claim.attempt.tag, OWNER, 42, 1, OpKind::HomeBegin),
        Attempt::fixture_op(claim.attempt.tag, OWNER, 42, 0, OpKind::Secondary),
        Attempt::fixture_op(claim.attempt.tag, OWNER, 42, 0, OpKind::Generic),
        Attempt::fixture_op(
            claim.attempt.tag,
            Binding {
                generation: 8,
                ..OWNER
            },
            42,
            0,
            OpKind::HomeBegin,
        ),
        Attempt::fixture_op((10 << 32) | 1, OWNER, 42, 0, OpKind::HomeBegin),
        Attempt::fixture_op(
            claim.attempt.tag,
            Binding {
                slot: Slot::Two,
                ..OWNER
            },
            42,
            0,
            OpKind::HomeBegin,
        ),
    ] {
        assert!(io
            .journal_home(HomeClaim {
                attempt: wrong,
                ..claim
            })
            .is_err());
    }
    io.settle_home(claim).unwrap();
    io.journal_idle().unwrap();
    assert!(io.journal_home(claim).is_err());
}

#[test]
fn no_release_after_foreign_pending_noncanonical_length_or_replaced_inode() {
    for case in 0..5 {
        let (mut io, _peer, path) = fixture();
        let claim = io.reserve_home(OWNER, 42).unwrap();
        let marker = io.marker(claim.attempt.tag);
        match case {
            0 => std::fs::create_dir(path.join("pending.other")).unwrap(),
            1 => OpenOptions::new()
                .append(true)
                .open(&marker)
                .unwrap()
                .write_all(b"!")
                .unwrap(),
            2 => std::fs::hard_link(&marker, path.join("also")).unwrap(),
            3 => {
                std::fs::rename(&marker, path.join("original")).unwrap();
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(0o600)
                    .open(&marker)
                    .unwrap()
                    .write_all(&claim.attempt.prefix)
                    .unwrap();
            }
            _ => std::fs::set_permissions(&marker, std::fs::Permissions::from_mode(0o640)).unwrap(),
        }
        assert!(io.journal_home(claim).is_err());
        assert_eq!(io.settle_home(claim), Err(Error::Aborted));
        assert!(io.reserve_home(OWNER, 43).is_err());
        assert!(marker.exists());
    }
}

#[test]
fn unknown_prevents_another_owner_or_restart_from_reusing_journal() {
    let (mut io, _peer, path) = fixture();
    let claim = io.reserve_home(OWNER, 42).unwrap();
    let uid = path.metadata().unwrap().uid();
    io.unknown();
    assert!(io
        .reserve(
            Binding {
                slot: Slot::Two,
                ..OWNER
            },
            43,
            0
        )
        .is_err());
    assert!(io.reserve_home(OWNER, 44).is_err());
    assert!(io.marker(claim.attempt.tag).is_file());
    drop(io);
    assert!(matches!(
        Transport::attach(Configuration::Datagram(&path), uid, 10),
        Err(Error::InProgress)
    ));
}
