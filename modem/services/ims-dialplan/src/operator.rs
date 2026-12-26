//! Operator labels from the same immutable public XML as home resolution.
use super::Network;
use ims_reginfo::xml::Event;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct Names(
    BTreeMap<[u8; 6], (usize, Option<Arc<str>>)>,
    // None: the providers of this network name different numbers.
    BTreeMap<[u8; 6], Option<Arc<str>>>,
);

impl Names {
    fn key(code: &str) -> [u8; 6] {
        let mut key = [0; 6];
        key[..code.len()].copy_from_slice(code.as_bytes());
        key
    }

    pub(super) fn lookup(&self, code: &str) -> Option<&str> {
        self.0.get(&Self::key(code))?.1.as_deref()
    }

    pub(super) fn voicemail(&self, code: &str) -> Option<&str> {
        self.1.get(&Self::key(code))?.as_deref()
    }
}

struct Provider {
    depth: usize,
    first: usize,
    count: usize,
    malformed_at: Option<usize>,
    name: Option<String>,
    capturing: bool,
    mailboxes: Vec<String>,
    mailbox_open: bool,
}

#[derive(Default)]
pub(super) struct Builder {
    provider: Option<Provider>,
    names: Names,
    eligible: Option<BTreeSet<[u8; 6]>>,
}

impl Builder {
    pub(super) fn visit(&mut self, event: &Event<'_>, rows: &[Network]) {
        if let Event::Start(node) = event {
            if self.provider.is_none() && node.namespace.is_none() && node.name == "provider" {
                self.provider = Some(Provider {
                    depth: node.depth,
                    first: rows.len(),
                    count: 0,
                    malformed_at: None,
                    name: None,
                    capturing: false,
                    mailboxes: Vec::new(),
                    mailbox_open: false,
                });
                return;
            }
        }
        let Some(p) = self.provider.as_mut() else {
            return;
        };
        match event {
            Event::Start(node) => {
                // ElementTree findtext takes only the first direct name's
                // initial text, including any consecutive CDATA fragments.
                p.capturing = false;
                p.mailbox_open = false;
                if node.namespace.is_some() {
                    return;
                }
                if node.name == "name" && node.depth == p.depth + 1 && p.name.is_none() {
                    p.name = Some(String::new());
                    p.capturing = true;
                }
                if node.name == "voicemail" {
                    p.mailboxes.push(String::new());
                    p.mailbox_open = true;
                }
                // Count occurrences, not distinct codes. A nested provider
                // is always outranked by its earlier, inclusive parent.
                if node.name == "network-id" {
                    p.count += 1;
                    if node.attr("mcc").is_none() || node.attr("mnc").is_none() {
                        p.malformed_at.get_or_insert(rows.len());
                    }
                }
            }
            Event::Text(text) if p.capturing => {
                if let Some(name) = &mut p.name {
                    // The oFono consumer accepts at most 256 UTF-8 bytes.
                    if name.len() <= 256 {
                        name.push_str(text);
                    }
                }
            }
            Event::Text(text) if p.mailbox_open => {
                if let Some(number) = p.mailboxes.last_mut().filter(|n| n.len() <= 32) {
                    number.push_str(text);
                }
            }
            Event::End { depth } if *depth == p.depth => {
                let provider = self.provider.take().unwrap();
                self.insert(provider, rows);
            }
            Event::End { .. } => {
                p.capturing = false;
                p.mailbox_open = false;
            }
            _ => {}
        }
    }

    fn insert(&mut self, p: Provider, rows: &[Network]) {
        if let Some(stop) = p.malformed_at {
            // The original any() reaches a malformed attribute only for
            // codes that have not already matched inside this provider.
            let valid = rows[p.first..stop]
                .iter()
                .map(|r| r.plmn)
                .collect::<BTreeSet<_>>();
            if let Some(keys) = &mut self.eligible {
                keys.retain(|key| valid.contains(key));
            } else {
                self.eligible = Some(valid);
            }
        }
        for number in p.mailboxes.iter().map(|n| n.trim()) {
            if number.is_empty() || number.len() > 32 {
                continue;
            }
            for row in &rows[p.first..] {
                let known = self
                    .names
                    .1
                    .entry(row.plmn)
                    .or_insert_with(|| Some(number.into()));
                known.take_if(|n| **n != *number);
            }
        }
        let name = p
            .name
            .filter(|name| {
                !name.is_empty() && name.len() <= 256 && !name.chars().any(char::is_control)
            })
            .map(Arc::<str>::from);
        for row in &rows[p.first..] {
            let best = self.names.0.entry(row.plmn).or_default();
            if p.count > best.0 {
                *best = (p.count, name.clone());
            }
        }
    }

    pub(super) fn finish(mut self) -> Names {
        if let Some(keys) = self.eligible {
            self.names.0.retain(|key, _| keys.contains(key));
            self.names.1.retain(|key, _| keys.contains(key));
        }
        self.names
    }
}

#[cfg(test)]
mod tests {
    use crate::DialPlan;

    #[test]
    fn operator_uses_first_largest_provider_and_preserves_leading_zeroes() {
        let xml = br#"<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">
            <serviceproviders><country code="ZZ">
            <provider><name>Brand</name><network-id mcc="001" mnc="01"/></provider>
            <provider><gsm><name>Inside GSM</name><network-id mcc="001" mnc="01"/>
            <network-id mcc="001" mnc="02"/></gsm><name>A &amp; B<![CDATA[ Mobile]]></name>
            <name>Alternate</name></provider>
            <provider><name>Later</name><network-id mcc="001" mnc="01"/>
            <network-id mcc="001" mnc="01"/></provider>
            <provider><name>Six</name><network-id mcc="001" mnc="001"/></provider>
            </country></serviceproviders>"#;
        let plan = DialPlan::from_xml(Some(xml), None);
        assert_eq!(plan.operator("00101"), "A & B Mobile");
        assert_eq!(plan.operator("00102"), "A & B Mobile");
        assert_eq!(plan.operator("001001"), "Six");
        assert_eq!(plan.operator("00103"), "00103");
        for bad in ["", "0010", "00101a", "0010100"] {
            assert_eq!(plan.operator(bad), "");
        }
        // Only a public six-digit test prefix is supplied.
        assert_eq!(plan.home_plmn("001001"), Some("001001"));
        assert_eq!(plan.home_plmn("001010"), Some("00101"));
        let ambiguous = DialPlan::from_xml(
            Some(xml),
            Some(br#"<apns><apn mcc="001" mnc="010"/></apns>"#),
        );
        assert_eq!(ambiguous.home_plmn("001010"), None);
        assert_eq!(ambiguous.operator("001010"), "001010");
    }

    #[test]
    fn a_voicemail_number_needs_one_answer_for_the_exact_network() {
        let xml = br#"<serviceproviders><country code="de">
            <provider><name>A</name><gsm><network-id mcc="001" mnc="01"/>
            <network-id mcc="001" mnc="02"/><voicemail> 4321 </voicemail></gsm></provider>
            <provider><name>B</name><gsm><network-id mcc="001" mnc="01"/></gsm></provider>
            <provider><name>C</name><gsm><network-id mcc="001" mnc="02"/>
            <voicemail>8765</voicemail></gsm></provider>
            <provider><name>D</name><gsm><network-id mcc="001" mnc="02"/>
            <voicemail>4321</voicemail></gsm></provider>
            <provider><name>E</name><gsm><network-id mcc="001" mnc="03"/>
            <voicemail/><visual-voicemail><destination-number>99</destination-number>
            </visual-voicemail></gsm></provider></country></serviceproviders>"#;
        let plan = DialPlan::from_xml(Some(xml), None);
        // A provider without a number does not contradict the other one.
        assert_eq!(plan.voicemail("00101"), Some("4321"));
        assert_eq!(plan.voicemail("00102"), None);
        for none in ["00103", "00104", "0010", "001010", "", "00101x"] {
            assert_eq!(plan.voicemail(none), None, "{none}");
        }
        assert_eq!(plan.operator("00101"), "A");
        assert_eq!(DialPlan::from_xml(None, None).voicemail("00101"), None);
    }

    #[test]
    fn invalid_or_missing_provider_never_leaves_a_partial_label() {
        let bare = br#"<provider><name>X</name><network-id mcc="001" mnc="01"/></provider>"#;
        let broken = [bare.as_slice(), b"<"].concat();
        for xml in [None, Some(broken.as_slice())] {
            let plan = DialPlan::from_xml(xml, None);
            assert_eq!(plan.operator("00101"), "00101");
        }
        let malformed = br#"<root><provider><name>X</name><network-id mcc="001" mnc="01"/>
            <network-id mcc="001"/></provider>
            <provider><name>Y</name><network-id mcc="001" mnc="02"/></provider></root>"#;
        let plan = DialPlan::from_xml(Some(malformed), None);
        assert_eq!(plan.operator("00101"), "X");
        assert_eq!(plan.operator("00102"), "00102");
        for label in ["".to_owned(), "x\n".into(), "a".repeat(257)] {
            let doc = format!(
                r#"<provider><name>{label}</name><network-id mcc="001" mnc="01"/></provider>"#
            );
            assert_eq!(
                DialPlan::from_xml(Some(doc.as_bytes()), None).operator("00101"),
                "00101"
            );
        }
    }
}
