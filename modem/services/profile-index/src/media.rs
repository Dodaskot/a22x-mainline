// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only projection of an already admitted, lane-specific catalogue.
//! No file, other lane, control interface or subscriber input is consulted.
use super::{valid_home, Reader, MAX_DATA_BYTES};

/// Only the nine descriptors and the selected home carrier. The caller
/// keeps the source buffer alive through the typed profile constructor.
pub struct Media<'a> {
    pub call_info: &'a str,
    pub codec: &'a str,
    pub codec_nb: &'a str,
    pub dtmf: &'a str,
    pub rtcp: &'a str,
    pub rtcp_mt: &'a str,
    pub media_reset: &'a str,
    pub media_tail: &'a str,
    pub media_end: &'a str,
    pub carrier: i64,
}

fn carrier(doc: &mut Reader<'_>, home: &str) -> Option<i64> {
    // An absent key in a valid table denotes UNDEFINED. Never fall back
    // to another row or to a shorter prefix of the requested home.
    let mut selected = 0;
    doc.homes(|value, key| {
        if key != home {
            return value.skip_value();
        }
        selected = u16::try_from(value.integer()?).ok()?;
        Some(())
    })?;
    Some(i64::from(selected))
}

fn hex(text: &str) -> bool {
    text.len().is_multiple_of(2) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

// Bound the expanded descriptor, leaving codec and layout semantics to
// ims-call-out::Profile::from_hex. Do not materialize any placeholders.
fn description<'a>(doc: &mut Reader<'a>, key: &str) -> Option<&'a str> {
    let text = doc.borrowed_string()?;
    const MAX_HEX: usize = 2 * u16::MAX as usize;
    if text.is_empty() || text.len() > MAX_HEX {
        return None;
    }
    let valid = match key {
        "call_info" => {
            let (left, right) = text.split_once("<local>")?;
            left.len() + right.len() + 2 * 16 <= MAX_HEX && hex(left) && hex(right)
        }
        "media_reset" | "media_tail" | "media_end" => {
            let prefix = text.strip_suffix("<mno>")?;
            !prefix.is_empty() && hex(prefix) && !prefix.bytes().any(|b| b.is_ascii_uppercase())
        }
        _ => hex(text),
    };
    valid.then_some(text)
}

/// Resolve the exact confirmed home within a bounded UTF-8 media catalogue.
/// Every returned string is a contiguous slice of the original bytes. JSON
/// escapes in keys are resolved for duplicate detection. Escaped descriptor
/// values, missing fields, ambiguous keys and malformed documents fail closed.
pub fn media<'a>(buf: &'a [u8], home: &str) -> Option<Media<'a>> {
    if !valid_home(home) || buf.is_empty() || buf.len() > MAX_DATA_BYTES {
        return None;
    }
    let mut doc = Reader::new(std::str::from_utf8(buf).ok()?);
    let (mut call_info, mut codec, mut codec_nb, mut dtmf, mut rtcp, mut rtcp_mt) =
        (None, None, None, None, None, None);
    let (mut media_reset, mut media_tail, mut media_end, mut selected) = (None, None, None, None);
    doc.object(|doc, key| {
        let field = match key {
            "call_info" => &mut call_info,
            "codec" => &mut codec,
            "codec_nb" => &mut codec_nb,
            "dtmf" => &mut dtmf,
            "rtcp" => &mut rtcp,
            "rtcp_mt" => &mut rtcp_mt,
            "media_reset" => &mut media_reset,
            "media_tail" => &mut media_tail,
            "media_end" => &mut media_end,
            "mno_by_plmn" => {
                selected = Some(carrier(doc, home)?);
                return Some(());
            }
            _ => return doc.skip_value(),
        };
        *field = Some(description(doc, key)?);
        Some(())
    })?;
    doc.finish()?;
    Some(Media {
        call_info: call_info?,
        codec: codec?,
        codec_nb: codec_nb?,
        dtmf: dtmf?,
        rtcp: rtcp?,
        rtcp_mt: rtcp_mt?,
        media_reset: media_reset?,
        media_tail: media_tail?,
        media_end: media_end?,
        carrier: selected?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Minimal synthetic descriptors. Their binary layout is validated by
    // the profile constructor, independently of this JSON reader.
    const CATALOGUE: &str = r#"{
        "call_info": "aa<local>bb", "rtcp": "A1B2", "dtmf": "12",
        "media_reset": "11<mno>", "codec_nb": "FF02", "codec": "ab01",
        "media_end": "33<mno>", "rtcp_mt": "C3D4", "media_tail": "22<mno>",
        "mno_by_plmn":{"00101": 65535, "001001": 7, "00102": null},
        "other":{"codec":true, "ignored":["\u00e9", 1.25, null]}
    }"#;

    #[test]
    fn nine_distinct_borrows_and_only_the_requested_carrier() {
        let input = CATALOGUE.to_owned();
        let data = media(input.as_bytes(), &String::from("001001")).unwrap();
        assert_eq!(data.carrier, 7);
        let source = input.as_bytes().as_ptr_range();
        for (text, expected) in [
            (data.call_info, "aa<local>bb"),
            (data.codec, "ab01"),
            (data.codec_nb, "FF02"),
            (data.dtmf, "12"),
            (data.rtcp, "A1B2"),
            (data.rtcp_mt, "C3D4"),
            (data.media_reset, "11<mno>"),
            (data.media_tail, "22<mno>"),
            (data.media_end, "33<mno>"),
        ] {
            assert_eq!(text, expected);
            let field = text.as_bytes().as_ptr_range();
            assert!(source.start <= field.start && field.end <= source.end);
        }
        let buf = input.as_bytes();
        assert_eq!(media(buf, "00101").unwrap().carrier, 65535);
        assert_eq!(media(buf, "001010").unwrap().carrier, 0);
        assert!(media(buf, "00102").is_none());
        for home in ["", "0010", "00101x", "0010100", " 00101", "00101\n"] {
            assert!(media(buf, home).is_none());
        }
    }

    #[test]
    fn only_a_missing_home_in_a_valid_table_defaults_to_zero() {
        for value in [
            "-1",
            "65536",
            "9223372036854775808",
            "7.0",
            "7e0",
            r#""7""#,
            "false",
            "null",
            "[]",
            "{}",
        ] {
            let input = CATALOGUE.replace("65535", value);
            assert!(media(input.as_bytes(), "00101").is_none());
            assert_eq!(media(input.as_bytes(), "001001").unwrap().carrier, 7);
        }
        let empty = CATALOGUE.replace(r#"{"00101": 65535, "001001": 7, "00102": null}"#, "{}");
        assert_eq!(media(empty.as_bytes(), "00101").unwrap().carrier, 0);
        for bad in [
            empty.replace("mno_by_plmn", "unknown"),
            empty.replace("{}", "null"),
            empty.replace("{}", "[]"),
            CATALOGUE.replace("00102", "invalid"),
            CATALOGUE.replace("65535", "01"),
        ] {
            assert!(media(bad.as_bytes(), "00101").is_none());
        }
    }

    #[test]
    fn reject_ambiguity_even_after_a_complete_selection() {
        for extra in [
            r#""codec":"ff""#,
            r#""cod\u0065c":"ab01""#,
            r#""mno_by_plmn":{}"#,
            r#""unused":[{"a":1,"\u0061":2}]"#,
        ] {
            let input = format!("{}, {extra} }}", CATALOGUE.trim_end_matches('}'));
            assert!(media(input.as_bytes(), "00101").is_none());
        }
        for bad in [
            CATALOGUE.replace("00102", r"0010\u0031"),
            CATALOGUE.replace("00102", r"0010\u0030\u0031"),
            CATALOGUE.to_owned() + "{}",
            CATALOGUE.trim_end_matches('}').to_owned(),
        ] {
            assert!(media(bad.as_bytes(), "00101").is_none());
        }
        let escaped = CATALOGUE
            .replace("00101", r"0010\u0031")
            .replace("rtcp_mt", r"rtcp\u005fmt");
        assert_eq!(media(escaped.as_bytes(), "00101").unwrap().carrier, 65535);
    }

    #[test]
    fn require_literal_descriptions_and_unique_placeholders() {
        for field in [
            "call_info",
            "codec",
            "codec_nb",
            "dtmf",
            "rtcp",
            "rtcp_mt",
            "media_reset",
            "media_tail",
            "media_end",
        ] {
            let input = CATALOGUE.replace(&format!(r#""{field}":"#), r#""absent":"#);
            assert!(media(input.as_bytes(), "00101").is_none());
        }
        for value in [
            r#""ab0""#,
            r#""zz""#,
            r#""""#,
            "true",
            "42",
            "null",
            "[]",
            "{}",
            r#""\u0061b01""#,
        ] {
            let input = CATALOGUE.replace(r#""ab01""#, value);
            assert!(media(input.as_bytes(), "00101").is_none());
        }
        for value in [
            "ab",
            "aa<local><local>",
            "a<local>b",
            "<local>ccz",
            "aa<mno>bb",
        ] {
            assert!(media(CATALOGUE.replace("aa<local>bb", value).as_bytes(), "00101").is_none());
        }
        for value in [
            "ab",
            "AA<mno>",
            "a<mno>",
            "<mno>",
            "aa<mno><mno>",
            "aa<local>",
        ] {
            assert!(media(CATALOGUE.replace("11<mno>", value).as_bytes(), "00101").is_none());
        }
    }

    #[test]
    fn bound_the_document_and_expanded_fields() {
        assert!(media(b"", "00101").is_none());
        assert!(media(b"{\xff}", "00101").is_none());
        let mut buf = CATALOGUE.as_bytes().to_vec();
        buf.resize(MAX_DATA_BYTES, b' ');
        assert!(media(&buf, "00101").is_some());
        buf.push(b' ');
        assert!(media(&buf, "00101").is_none());
        for n in [u16::MAX as usize, u16::MAX as usize + 1] {
            let codec = CATALOGUE.replace("ab01", &"00".repeat(n));
            let info = CATALOGUE.replace("aa<local>bb", &format!("{}<local>", "00".repeat(n - 16)));
            for document in [codec, info] {
                assert_eq!(
                    media(document.as_bytes(), "00101").is_some(),
                    n == u16::MAX as usize
                );
            }
        }
    }
}
