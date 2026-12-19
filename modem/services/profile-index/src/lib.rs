// SPDX-License-Identifier: GPL-2.0-or-later
//! Stateless, whole-document APN policy validation for one home network.
//! File ownership and absence, overrides and catalogue checks belong to
//! the caller. Never treat an invalid document or explicit null as absent.

#![forbid(unsafe_code)]

mod json;
mod media;
mod voice_table;
pub use media::{media, Media};
pub use voice_table::{voice_table, VoiceTable};

use json::{Reader, Text};
use std::borrow::Cow;

pub const MAX_DATA_BYTES: usize = 4 << 20;
pub const MAX_INITIAL_BYTES: usize = 65_536;

/// Result for the generated data index. Only Absent permits XML fallback.
#[derive(PartialEq, Eq)]
pub enum Indexed<'a> {
    Invalid,
    Absent,
    Blocked,
    Profile { kind: u8, name: Cow<'a, str> },
}

/// A pair still needs to match the selected data APN and pass catalogue policy.
#[derive(PartialEq, Eq)]
pub enum Initial<'a> {
    Invalid,
    Absent,
    Pair {
        source: Cow<'a, str>,
        target: Cow<'a, str>,
    },
}

fn valid_home(home: &str) -> bool {
    (5..=6).contains(&home.len()) && home.bytes().all(|b| b.is_ascii_digit())
}

fn valid_apn(name: &str) -> bool {
    (1..=99).contains(&name.len())
        && name.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn lower(mut text: Cow<'_, str>) -> Cow<'_, str> {
    if text.bytes().any(|b| b.is_ascii_uppercase()) {
        text.to_mut().make_ascii_lowercase();
    }
    text
}

fn data_document<'a>(text: &'a str, home: &str) -> Option<(Indexed<'a>, Option<&'a str>)> {
    let mut result = Indexed::Absent;
    let mut rows = None;
    let mut doc = Reader::new(text);
    doc.object(|doc, key| {
        if key != "data_profiles_v1" {
            return doc.skip_value();
        }
        rows = Some(doc.homes(|doc, key| {
            if doc.null() {
                if key == home {
                    result = Indexed::Blocked;
                }
                return Some(());
            }
            let (protocol, name) = doc.pair()?;
            let kind = match protocol.as_ref() {
                "ip" => 2,
                "ipv6" => 5,
                "ipv4v6" => 6,
                _ => return None,
            };
            if !valid_apn(&name) {
                return None;
            }
            if key == home {
                result = Indexed::Profile {
                    kind,
                    name: lower(name),
                };
            }
            Some(())
        })?);
        Some(())
    })?;
    doc.finish()?;
    Some((result, rows))
}

/// Validate the complete shared document and retain only the data object.
/// An absent data section projects to {}. Malformed input returns None.
/// The caller owns and clears the original bytes.
pub fn project_data(buf: &[u8]) -> Option<Vec<u8>> {
    if buf.is_empty() || buf.len() > MAX_DATA_BYTES {
        return None;
    }
    let decoded = json::decode(buf)?;
    let text = match &decoded {
        Text::Borrowed(s) => *s,
        Text::Owned(s) => &s.0,
    };
    // Empty home cannot match a valid row, so no selected APN is retained.
    let (_, rows) = data_document(text, "")?;
    let Some(rows) = rows else {
        return Some(b"{}".to_vec());
    };
    const PREFIX: &[u8] = br#"{"data_profiles_v1":"#;
    let mut out = Vec::with_capacity(PREFIX.len() + rows.len() + 1);
    out.extend_from_slice(PREFIX);
    out.extend_from_slice(rows.as_bytes());
    out.push(b'}');
    Some(out)
}

fn data_text<'a>(text: &'a str, home: &str) -> Option<Indexed<'a>> {
    data_document(text, home).map(|(value, _)| value)
}

fn initial_text<'a>(text: &'a str, home: &str) -> Option<Initial<'a>> {
    let mut result = Initial::Absent;
    let mut doc = Reader::new(text);
    let mut present = false;
    doc.object(|doc, key| {
        if key != "initial_profiles_v1" {
            return None;
        }
        present = true;
        doc.homes(|doc, key| {
            let (source, target) = doc.pair()?;
            if !valid_apn(&source) || !valid_apn(&target) || source.eq_ignore_ascii_case(&target) {
                return None;
            }
            if key == home {
                result = Initial::Pair {
                    source: lower(source),
                    target: lower(target),
                };
            }
            Some(())
        })?;
        Some(())
    })?;
    doc.finish()?;
    present.then_some(result)
}

/// Resolve one data_profiles_v1 row. Protocol kinds are 2, 5 and 6 for
/// ip, ipv6 and ipv4v6. Every entry is validated, even after a match.
pub fn data<'a>(buf: &'a [u8], home: &str) -> Indexed<'a> {
    if !valid_home(home) || buf.is_empty() || buf.len() > MAX_DATA_BYTES {
        return Indexed::Invalid;
    }
    match json::decode(buf) {
        Some(Text::Borrowed(s)) => data_text(s, home).unwrap_or(Indexed::Invalid),
        Some(Text::Owned(s)) => match data_text(&s.0, home) {
            Some(Indexed::Profile { kind, name }) => Indexed::Profile {
                kind,
                name: Cow::Owned(name.into_owned()),
            },
            Some(Indexed::Blocked) => Indexed::Blocked,
            Some(Indexed::Absent) => Indexed::Absent,
            _ => Indexed::Invalid,
        },
        None => Indexed::Invalid,
    }
}

/// Resolve one initial_profiles_v1 row. An empty buffer denotes an
/// invalid document. The owner maps a missing optional file to Absent.
pub fn initial<'a>(buf: &'a [u8], home: &str) -> Initial<'a> {
    if !valid_home(home) || buf.is_empty() || buf.len() > MAX_INITIAL_BYTES {
        return Initial::Invalid;
    }
    match json::decode(buf) {
        Some(Text::Borrowed(s)) => initial_text(s, home).unwrap_or(Initial::Invalid),
        Some(Text::Owned(s)) => match initial_text(&s.0, home) {
            Some(Initial::Pair { source, target }) => Initial::Pair {
                source: Cow::Owned(source.into_owned()),
                target: Cow::Owned(target.into_owned()),
            },
            Some(Initial::Absent) => Initial::Absent,
            _ => Initial::Invalid,
        },
        None => Initial::Invalid,
    }
}

/// A complete integer-valued row, or an explicit distinction between
/// absence and malformed input. No document text escapes this projection.
/// The IMS owner applies its existing port and timer policy to Profile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    Invalid,
    Absent,
    Profile {
        secure_client_port: i64,
        secure_server_port: i64,
        ringing_timer: i64,
        ringback_timer: i64,
        subscriber_timer: i64,
    },
}

fn voice_row(doc: &mut Reader<'_>) -> Option<Voice> {
    let (mut client, mut server, mut ring, mut back, mut subscription) =
        (None, None, None, None, None);
    doc.object(|row, key| {
        let dest = match key {
            "secure_client_port" => &mut client,
            "secure_server_port" => &mut server,
            "ringing_timer" => &mut ring,
            "ringback_timer" => &mut back,
            "subscriber_timer" => &mut subscription,
            _ => return row.skip_value(),
        };
        *dest = Some(row.integer()?);
        Some(())
    })?;
    Some(Voice::Profile {
        secure_client_port: client?,
        secure_server_port: server?,
        ringing_timer: ring?,
        ringback_timer: back?,
        subscriber_timer: subscription?,
    })
}

/// Resolve the exact public home key within voice_by_plmn. Validate the
/// whole document, including duplicate keys in ignored tables. Interpret
/// only the requested voice row. The caller retains and clears input bytes.
pub fn voice(buf: &[u8], home: &str) -> Voice {
    if !valid_home(home) {
        return Voice::Invalid;
    }
    let mut result = Voice::Absent;
    let valid = voice_table::visit(buf, "voice_by_plmn", |row, key| {
        if key != home {
            return row.skip_value();
        }
        result = voice_row(row)?;
        Some(())
    });
    valid.map_or(Voice::Invalid, |()| result)
}

/// D18 UssiDialogs.registered accepts exactly these two modes for the
/// confirmed home. Missing, ambiguous or invalid policy cannot grant USSI.
/// The returned literal is independent of the selected document's lifetime.
pub fn ussi(buf: &[u8], home: &str) -> Option<&'static str> {
    if !valid_home(home) {
        return None;
    }
    let mut mode = None;
    voice_table::visit(buf, "ussi_by_plmn", |row, key| {
        if key != home {
            return row.skip_value();
        }
        mode = Some(row.ascii_choice(&["online", "exempt"])?);
        Some(())
    })?;
    mode
}

#[cfg(test)]
mod voice_tests {
    use super::{voice, Voice, MAX_DATA_BYTES};

    const ROW: &str = r#"{"ringback_timer": 61,"subscriber_timer":62,"secure_server_port":6101,"ringing_timer":60,"secure_client_port":6100,"extra":[false,null]}"#;
    fn table(row: &str) -> String {
        format!(
            r#"{{"voice_by_plmn":{{"00101":{row},"001001":null}},"other":{{"ringing_timer":true}}}}"#
        )
    }
    fn expected() -> Voice {
        Voice::Profile {
            secure_client_port: 6100,
            secure_server_port: 6101,
            ringing_timer: 60,
            ringback_timer: 61,
            subscriber_timer: 62,
        }
    }

    #[test]
    fn exact_key_complete_row_and_wide_input() {
        let text = table(ROW);
        assert!(voice(text.as_bytes(), "00101") == expected());
        assert!(voice(text.as_bytes(), "001001") == Voice::Invalid);
        assert!(voice(text.as_bytes(), "00102") == Voice::Absent);
        let escaped = text
            .replace("00101", r"0010\u0031")
            .replace("ringback_timer", r"ringback\u005ftimer");
        assert!(voice(escaped.as_bytes(), "00101") == expected());
        let wide: Vec<_> = escaped.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(voice(&wide, "00101") == expected());
        assert!(
            voice(
                br#"{"data_profiles_v1":{},"meta":{"voice_by_plmn":true}}"#,
                "00101"
            ) == Voice::Absent
        );
    }

    #[test]
    fn reject_missing_fields_noninteger_overflow_and_wrong_table() {
        for value in [
            "true",
            "null",
            "[]",
            "{}",
            "\"6100\"",
            "6100.0",
            "61e2",
            "9223372036854775808",
            "01",
            "+6100",
        ] {
            let text = table(&ROW.replace("6100", value));
            assert!(voice(text.as_bytes(), "00101") == Voice::Invalid);
        }
        let missing = table(&ROW.replace("secure_client_port", "ignored"));
        assert!(voice(missing.as_bytes(), "00101") == Voice::Invalid);
        for bad in [
            "",
            "[]",
            r#"{"voice_by_plmn":false}"#,
            r#"{"voice_by_plmn":{"bad":{}}}"#,
        ] {
            assert!(voice(bad.as_bytes(), "00101") == Voice::Invalid);
        }
        assert!(voice(b"{}", "0010100") == Voice::Invalid);
        assert!(voice(&vec![0; MAX_DATA_BYTES + 1], "00101") == Voice::Invalid);
    }

    #[test]
    fn reject_ambiguous_documents_even_after_the_match() {
        for bad in [
            table(ROW) + "{}",
            table(ROW).replace("\"extra\"", r#""ringing\u005ftimer""#),
            table(ROW).replace("001001", r"0010\u0031"),
            table(ROW).replace("\"other\"", r#""voice_by_plmn""#),
            table(ROW).replace("true", r#"1,"ringing_timer":2"#),
        ] {
            assert!(voice(bad.as_bytes(), "00101") == Voice::Invalid);
        }
    }
}
