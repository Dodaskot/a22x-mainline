// SPDX-License-Identifier: GPL-2.0-or-later
//! Public voice policy rows shared by the two lanes. The owner supplies a
//! bounded media catalogue and replaces the whole snapshot on a change.
use super::{json, valid_home, voice_row, Reader, Text, Voice, MAX_DATA_BYTES};
use std::collections::BTreeMap;

pub(super) fn visit(
    buf: &[u8],
    table: &str,
    mut field: impl FnMut(&mut Reader<'_>, &str) -> Option<()>,
) -> Option<()> {
    if buf.is_empty() || buf.len() > MAX_DATA_BYTES {
        return None;
    }
    let decoded = json::decode(buf)?;
    let mut doc = Reader::new(match &decoded {
        Text::Borrowed(t) => t,
        Text::Owned(t) => &t.0,
    });
    doc.object(|doc, key| {
        if key == table {
            doc.homes(&mut field)?;
            Some(())
        } else {
            doc.skip_value()
        }
    })?;
    doc.finish()
}

pub struct VoiceTable(BTreeMap<Box<str>, Voice>);

impl VoiceTable {
    /// Preserve leading zeroes and distinguish five and six digit keys.
    pub fn lookup(&self, home: &str) -> Voice {
        if !valid_home(home) {
            return Voice::Invalid;
        }
        self.0.get(home).copied().unwrap_or(Voice::Absent)
    }

    pub fn rows(&self) -> impl ExactSizeIterator<Item = (&str, Voice)> {
        self.0.iter().map(|(key, row)| (key.as_ref(), *row))
    }
}

/// Missing voice_by_plmn yields an empty table. Invalid JSON, duplicate
/// keys and malformed public keys invalidate the document. A malformed
/// policy row is local to its own prefix, as in the one-row lookup.
pub fn voice_table(buf: &[u8]) -> Option<VoiceTable> {
    let mut rows = BTreeMap::new();
    visit(buf, "voice_by_plmn", |doc, home| {
        let row = voice_row(&mut doc.value()?).unwrap_or(Voice::Invalid);
        rows.insert(home.into(), row);
        Some(())
    })?;
    Some(VoiceTable(rows))
}

#[cfg(test)]
mod tests {
    use super::super::voice;
    use super::*;

    const DOC: &str = r#"{"voice_by_plmn":{"00101":{"secure_client_port":6100,
        "secure_server_port":6101,"ringing_timer":60,"ringback_timer":61,
        "subscriber_timer":62,"other":[]},"001001":null,"00102":{"ringing_timer":true}},
        "meta":{"voice_by_plmn":false}}"#;

    #[test]
    fn public_snapshot_matches_single_lookups_and_replacement() {
        let next = DOC.replace("6100", "6102").replace("00101", "00103");
        let escaped = DOC.replace("00101", r"0010\u0031");
        let wide: Vec<_> = escaped.encode_utf16().flat_map(u16::to_le_bytes).collect();
        for buf in [DOC.as_bytes(), wide.as_slice(), next.as_bytes()] {
            let table = voice_table(buf).unwrap();
            assert_eq!(table.rows().len(), 3);
            for home in ["00101", "001001", "00102", "00103", "123", "00101x"] {
                assert!(table.lookup(home) == voice(buf, home));
            }
            assert!(table.lookup("001001") == Voice::Invalid);
            assert!(table.lookup("00102") == Voice::Invalid);
        }
        let first = voice_table(DOC.as_bytes()).unwrap();
        let second = voice_table(next.as_bytes()).unwrap();
        assert!(matches!(
            first.lookup("00101"),
            Voice::Profile {
                secure_client_port: 6100,
                ..
            }
        ));
        assert!(second.lookup("00101") == Voice::Absent);
        assert!(matches!(
            second.lookup("00103"),
            Voice::Profile {
                secure_client_port: 6102,
                ..
            }
        ));
    }

    #[test]
    fn absent_table_is_empty_but_invalid_document_is_not_a_snapshot() {
        for text in [
            r#"{}"#,
            r#"{"voice_by_plmn":{}}"#,
            r#"{"x":{"voice_by_plmn":false}}"#,
        ] {
            let table = voice_table(text.as_bytes()).unwrap();
            assert_eq!(table.rows().len(), 0);
            assert!(table.lookup("00101") == Voice::Absent);
        }
        for bad in [
            String::new(),
            "[]".into(),
            DOC.to_owned() + "{}",
            DOC.replace("001001", r"0010\u0031"),
            DOC.replace("001001", "bogus"),
            DOC.replace("meta", "voice_by_plmn"),
            DOC.replace("other", "ringback_timer"),
            DOC.replace("null", "01"),
        ] {
            assert!(voice_table(bad.as_bytes()).is_none());
        }
    }
}
