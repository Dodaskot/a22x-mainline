use a22x_telephony::{backend::Direction, Error};
use a22x_voice_core::wire::{destination, emergency, normalize, parse_list, Frame, Signal};

#[test]
fn validate_types_and_duplicates_before_unpacking() {
    assert_eq!(destination(&[]), Err(Error::InvalidArgs));
    assert_eq!(destination(&[("number", None)]), Err(Error::InvalidArgs));
    assert_eq!(
        destination(&[("number", Some("55")), ("number", Some("56"))]),
        Err(Error::InvalidArgs)
    );
    assert_eq!(
        destination(&[("number", Some("55")), ("sim", None)]),
        Err(Error::Unsupported)
    );
    assert_eq!(
        destination(&[("number", Some(" + (55) 0.1-#*"))]).unwrap(),
        "+5501#*"
    );
    assert_eq!(
        normalize(&format!("+{}", "9".repeat(80))).unwrap().len(),
        81
    );
    assert_eq!(normalize(&"9".repeat(81)), Err(Error::InvalidArgs));
    for raw in [
        " + +5", "++", "5\u{0}", "5\t", "5\r", "5,1", "5;1", "５", "5p1",
    ] {
        assert_eq!(normalize(raw), Err(Error::InvalidArgs));
    }
    for number in ["112", "110", "911"] {
        assert!(emergency(number, true) && emergency(number, false));
    }
    // Ordinary numbers of an operator, such as an enquiry service.
    for number in ["118", "119", "999", "000", "08"] {
        assert!(!emergency(number, true) && emergency(number, false));
    }
    for number in ["+112", "1120", "11", "", "11833"] {
        assert!(!emergency(number, true) && !emergency(number, false));
    }
}

#[test]
fn complete_list_borrowed_numbers_and_no_truncation_or_trailing_bytes() {
    let bytes = [
        2, 0, 0, 7, 0, 1, 0, 5, 16, b'5', b'5', b'1', 0, 0, 0, 0, 8, 1, 2, 0, 1, 16, 0xff,
    ];
    for n in 0..bytes.len() {
        assert!(parse_list(&bytes[..n]).is_err());
    }
    let mut extra = bytes.to_vec();
    extra.push(0);
    assert!(parse_list(&extra).is_err());
    let rows = parse_list(&bytes).unwrap();
    let [a, b] = rows.entries() else { panic!() };
    assert_eq!(a.direction, Direction::Incoming);
    assert!(a.number.matches("+551"));
    assert!(!a.number.matches("551"));
    assert_eq!(b.direction, Direction::Outgoing);
    assert!(b.number.is_empty());
    assert_eq!(b.number.into_string(), "");
}

#[test]
fn all_header_values_and_truncated_frames_are_total() {
    assert!(Frame::new(1, &[2, 5]).is_err());
    for x in 0u8..=255 {
        let header = [1, 0, 0, 1, 0, 1, 0, 0, 0];
        for i in [0, 3, 4, 5, 6, 7] {
            let mut d = header;
            d[i] = x;
            let good = match i {
                0 => x == 1,
                3 => x != 255,
                4 => x <= 2,
                5 => (1..=7).contains(&x),
                _ => x == 0,
            };
            assert_eq!(parse_list(&d).is_ok(), good);
        }
    }
    let f = Frame::new(7, &[0x80, 1, 2, 0x0c, 7, 3, 0x34, 0x12]).unwrap();
    assert!(matches!(f.signal(), Ok(Signal::Manage(0x1234))));
    assert!(matches!(
        Frame::new(1, &[2, 0x16, 3]).unwrap().signal(),
        Ok(Signal::Other)
    ));
    assert!(matches!(
        Frame::new(1, &[2, 0x18, 3]).unwrap().signal(),
        Ok(Signal::Refresh)
    ));
}
