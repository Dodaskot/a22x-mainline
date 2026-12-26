// SPDX-License-Identifier: GPL-2.0-or-later
//! Requests without a subscription: a locked card has none yet.
mod support;
use a22x_n084_io::*;
use support::{Files, ONE};

fn pin(first: &[u8], second: &[u8]) -> [u8; 19] {
    let mut body = [0; 19];
    body[..3].copy_from_slice(&[3, first.len() as u8, second.len() as u8]);
    body[3..3 + first.len()].copy_from_slice(first);
    body[11..11 + second.len()].copy_from_slice(second);
    body
}

#[test]
fn every_request_has_one_exact_spelling_per_sim() {
    let code = pin(b"0000", b"");
    let puk = pin(b"11111111", b"0000");
    let cases: [(Control<'_>, &[u8]); 13] = [
        (
            Control::Pin(&code),
            b"raw 05010303040030303030000000000000000000000000",
        ),
        (
            Control::Pin(&puk),
            b"raw 05010303080431313131313131313030303000000000",
        ),
        (Control::Radio(Slot::One, Power::Off), b"raw 0107010100"),
        (Control::Radio(Slot::Two, Power::Off), b"raw1 0107010100"),
        (Control::Radio(Slot::Two, Power::On), b"raw1 0107010202"),
        (
            Control::Networks(Slot::One, Networks::Only2g),
            b"raw 080a0301",
        ),
        (
            Control::Networks(Slot::One, Networks::Upto3g),
            b"raw 080a0303",
        ),
        (
            Control::Networks(Slot::Two, Networks::Upto5g),
            b"raw1 080a034b",
        ),
        (Control::ReadNetworks(Slot::One), b"raw 080a02"),
        (Control::ReadNetworks(Slot::Two), b"raw1 080a02"),
        (Control::SecondService(Service::Messages), b"raw1 040703"),
        (Control::SecondService(Service::Calls), b"raw1 02180300"),
        (Control::SecondIdentity, b"raw1 0a0202"),
    ];
    for (request, expected) in cases {
        let f = Files::new();
        let mut io = Io::new(f.file("lease"), f.file("calls")).unwrap();
        assert_eq!(io.control(f.file("calls"), request), Ok(Delivery::Written));
        assert_eq!(f.bytes("calls"), expected);
    }
}

#[test]
fn malformed_codes_and_other_nodes_receive_nothing() {
    let f = Files::new();
    let mut io = Io::new(f.file("lease"), f.file("calls")).unwrap();
    let mut padded = pin(b"0000", b"");
    padded[7] = b'1';
    for bad in [
        pin(b"000", b""),
        pin(b"00a0", b""),
        pin(b"0000", b"0000"),
        pin(b"11111111", b"000"),
        padded,
        [0; 19],
    ] {
        assert!(io.control(f.file("calls"), Control::Pin(&bad)).is_err());
    }
    let good = pin(b"0000", b"");
    assert!(io.control(f.file("other"), Control::Pin(&good)).is_err());
    assert!(f.bytes("calls").is_empty() && f.bytes("other").is_empty());
}

#[test]
fn an_unresolved_request_blocks_this_path_too() {
    let f = Files::new();
    let (reader, writer) = std::io::pipe().unwrap();
    let writer = std::fs::File::from(std::os::fd::OwnedFd::from(writer));
    // SAFETY: F_SETFL takes this valid pipe descriptor and a status mask.
    unsafe {
        use std::os::fd::AsRawFd;
        libc::fcntl(writer.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK)
    };
    let mut io = Io::new(f.file("lease"), writer.try_clone().unwrap()).unwrap();
    io.bind(ONE).unwrap();
    drop(reader);
    let radio = Control::Radio(Slot::One, Power::Off);
    assert_eq!(
        io.control(writer.try_clone().unwrap(), radio),
        Ok(Delivery::Unknown)
    );
    assert_eq!(
        io.submit(ONE, 1, 1, 9, Command::VoiceList),
        Ok(Delivery::Unknown)
    );
    assert_eq!(
        io.control(writer, Control::Radio(Slot::One, Power::On)),
        Err(Error::InProgress)
    );
}
