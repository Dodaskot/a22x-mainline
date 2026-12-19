use a22x_sms_codec_check as codec;
use codec::{Error, SmsOptions};

#[test]
fn raw_septets_zero_extend_but_inbound_unpack_requires_all_bits() {
    assert!(codec::septets(&[0x41], 2, 0).eq([0x41, 0]));
    assert!(codec::septets(&[1], 2, usize::MAX).eq([0, 0]));
    assert!(a22x_gsm_codec::unpack(&[0x41], 2, 0).is_none());
    assert!(matches!(codec::decode(&[]), Err(Error::Protocol)));
}

#[test]
fn all_septets_survive_all_byte_alignment_offsets() {
    let source: Vec<_> = (0..=127).collect();
    for fill in 0..=255 {
        let packed = codec::pack7(&source, fill).unwrap();
        assert_eq!(
            packed.len(),
            (source.len() * 7 + usize::from(fill)).div_ceil(8)
        );
        assert!(codec::septets(&packed, source.len(), usize::from(fill)).eq(source.iter().copied()));
    }
    assert!(matches!(codec::pack7(&[128], 0), Err(Error::InvalidArgs)));
}

#[test]
fn default_extension_escape_and_ucs_fallback_share_native_alphabets() {
    let codes = codec::to7("A€^").unwrap();
    assert!(codec::gsm(codes).as_deref() == Some("A€^"));
    assert!(codec::gsm([27, 0, 27]).as_deref() == Some("?\x1b"));
    assert!(codec::to7("Ї").is_none());
    assert!(codec::to7("\x1b").is_none());
    assert!(codec::to7("").unwrap().is_empty());
}

#[test]
fn raw_bcd_conversion_cannot_relax_submit_validation() {
    let address = codec::bcd("+001").unwrap();
    assert!(codec::number(3, 0x91, &address).unwrap() == "+001");
    assert!(codec::bcd("0-").unwrap() == [0]);
    for invalid in ["0-", "8 ", "++00", "fF", "１"] {
        assert!(matches!(
            codec::encode(invalid, "a", 0, SmsOptions::default()),
            Err(Error::InvalidArgs)
        ));
    }
}

#[test]
fn alphanumeric_sender_uses_septet_length_in_semi_octets() {
    let codes = codec::to7("Lab€").unwrap();
    let packed = codec::pack7(&codes, 0).unwrap();
    let digits = u8::try_from((codes.len() * 7).div_ceil(4)).unwrap();
    assert!(codec::number(digits, 0xd0, &packed).unwrap() == "Lab€");
}
