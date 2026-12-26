//! Shared, immutable IMS numbering plan. Callers supply the public XML data.
//! No subscriber or destination is kept in the plan.
//!
//! The two lookups intentionally resolve ambiguity independently. Two
//! candidate networks can be in one country, and one network can be listed
//! for multiple countries. Registration needs a unique network. National
//! number conversion needs a unique country.

mod eds;
mod operator;
mod providers;

use std::borrow::Cow;
use std::sync::{Arc, Weak};

pub use eds::{national_formatter_available, normalize_national};

/// Locations used by both IMS workers. The file owner handles reads and refresh.
pub const PROVIDERS: &str = "/usr/share/mobile-broadband-provider-info/serviceproviders.xml";
pub const APNS_CONF: &str = "/usr/share/mobile-broadband-provider-info/apns-conf.xml";

/// Each XML source succeeds or fails independently. No partial data is used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceStatus {
    #[default]
    Missing,
    Invalid,
    Parsed,
}

/// Sorted and deduplicated public metadata only. An absent region still
/// contributes a network, for example when it came from apns-conf.xml.
#[derive(Default)]
pub struct DialPlan {
    rows: Vec<Network>,
    names: operator::Names,
    seal: Option<Weak<()>>,
    pub providers_status: SourceStatus,
    pub apns_status: SourceStatus,
}

// A trailing NUL distinguishes a two-digit MNC, preserving all leading zeros.
// A zero region denotes an absent country or an invalid country code.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Network {
    plmn: [u8; 6],
    region: [u8; 2],
}

fn digits(s: &str, len: std::ops::RangeInclusive<usize>) -> bool {
    len.contains(&s.len()) && s.as_bytes().iter().all(u8::is_ascii_digit)
}

/// Matches the IMS dialer's strict E.164 shape, including its 7-digit minimum.
pub fn is_e164(number: &str) -> bool {
    number
        .strip_prefix('+')
        .is_some_and(|s| digits(s, 7..=15) && !s.starts_with('0'))
}

impl DialPlan {
    /// Build a snapshot from the two public XML files. Pass None for an
    /// unreadable source. Inspect source status separately from match results.
    pub fn from_xml(providers: Option<&[u8]>, apns: Option<&[u8]>) -> Self {
        let mut rows = Vec::new();
        let mut names = operator::Names::default();
        let providers_status = providers::append(&mut rows, providers, Some(&mut names));
        let apns_status = providers::append(&mut rows, apns, None);
        rows.sort_unstable();
        rows.dedup();
        rows.shrink_to_fit();
        Self {
            rows,
            names,
            seal: None,
            providers_status,
            apns_status,
        }
    }

    /// Share a parsed table only while its original, independently
    /// validated file owner still vouches for those exact two XML sources.
    pub fn shared(
        previous: Option<&Arc<Self>>,
        mbpi: &[u8],
        android: &[u8],
        seal: &Arc<()>,
    ) -> Arc<Self> {
        let current = Arc::downgrade(seal);
        if let Some(plan) = previous.filter(|plan| {
            plan.seal
                .as_ref()
                .is_some_and(|old| Weak::ptr_eq(old, &current))
        }) {
            return Arc::clone(plan);
        }
        let mut plan = Self::from_xml(Some(mbpi), Some(android));
        plan.seal = Some(current);
        Arc::new(plan)
    }

    /// Recheck a national conversion after a caller-supplied callback.
    /// Standalone plans have no external owner that can withdraw them.
    pub fn current(&self) -> bool {
        self.seal
            .as_ref()
            .is_none_or(|seal| seal.strong_count() != 0)
    }

    /// Public network key only. Keep the numeric code when no usable name
    /// exists. Never echo an arbitrary string or a longer subscriber value.
    pub fn operator<'a>(&'a self, plmn: &'a str) -> &'a str {
        if !digits(plmn, 5..=6) {
            return "";
        }
        if self.current() {
            self.names.lookup(plmn).unwrap_or(plmn)
        } else {
            plmn
        }
    }

    /// The voicemail number of a home network, if every provider listed for
    /// this exact code that names one names the same. Never a prefix match.
    pub fn voicemail(&self, plmn: &str) -> Option<&str> {
        (digits(plmn, 5..=6) && self.current())
            .then(|| self.names.voicemail(plmn))
            .flatten()
    }

    /// Iterate over distinct public (PLMN, region) pairs in lexical order.
    /// APN-only networks never contribute a region.
    pub fn regions_by_plmn(&self) -> impl Iterator<Item = (&str, &str)> {
        self.rows
            .iter()
            .take_while(|_| self.current())
            .filter_map(|row| {
                let region = row.region()?;
                let len = if row.plmn[5] == 0 { 5 } else { 6 };
                Some((std::str::from_utf8(&row.plmn[..len]).ok()?, region))
            })
    }

    fn candidates(&self, imsi: &str) -> Option<(&[Network], &[Network])> {
        if !digits(imsi, 6..=15) {
            return None;
        }
        let mut key = [0; 6];
        key.copy_from_slice(&imsi.as_bytes()[..6]);
        let long = self.matching(&key);
        key[5] = 0;
        Some((self.matching(&key), long))
    }

    fn matching(&self, key: &[u8; 6]) -> &[Network] {
        if !self.current() {
            return &[];
        }
        let first = self.rows.partition_point(|row| row.plmn < *key);
        let tail = &self.rows[first..];
        &tail[..tail.partition_point(|row| row.plmn == *key)]
    }

    /// Return the only listed prefix among the two- and three-digit MNCs.
    /// Unknown or conflicting lengths must leave the home network unknown.
    pub fn home_plmn<'a>(&self, imsi: &'a str) -> Option<&'a str> {
        let (short, long) = self.candidates(imsi)?;
        match (short.is_empty(), long.is_empty()) {
            (false, true) => Some(&imsi[..5]),
            (true, false) => Some(&imsi[..6]),
            _ => None,
        }
    }

    /// Return a region only if all matching *listed regions* agree.
    pub fn home_region(&self, imsi: &str) -> Option<&str> {
        let (short, long) = self.candidates(imsi)?;
        unique_region(short.iter().chain(long))
    }

    /// Direct international destinations are borrowed. A national destination
    /// uses Evolution Data Server when available. None means ordinary dialing.
    pub fn full_number<'a>(&self, number: &'a str, imsi: &str) -> Option<Cow<'a, str>> {
        self.full_number_with(number, imsi, normalize_national)
    }

    /// Supply another national formatter, e.g. a validating libphonenumber
    /// adapter. It receives only national ASCII digits and a two-letter region.
    /// The returned number is always rechecked before it is eligible for IMS.
    pub fn full_number_with<'a>(
        &self,
        number: &'a str,
        imsi: &str,
        format: impl FnOnce(&str, &str) -> Option<String>,
    ) -> Option<Cow<'a, str>> {
        full_number_in(self, number, || self.home_region(imsi), format)
    }

    /// An accepted registration already has an exact public HOME. Do not
    /// guess a third MNC digit or use a shorter network's country instead.
    pub fn full_number_for_home_with<'a>(
        &self,
        number: &'a str,
        home: &str,
        format: impl FnOnce(&str, &str) -> Option<String>,
    ) -> Option<Cow<'a, str>> {
        full_number_in(
            self,
            number,
            || {
                if !digits(home, 5..=6) {
                    return None;
                }
                let mut key = [0; 6];
                key[..home.len()].copy_from_slice(home.as_bytes());
                unique_region(self.matching(&key).iter())
            },
            format,
        )
    }
}

fn unique_region<'a>(rows: impl Iterator<Item = &'a Network>) -> Option<&'a str> {
    let mut regions = rows.filter_map(Network::region);
    let first = regions.next()?;
    regions.all(|region| region == first).then_some(first)
}

fn full_number_in<'a, 'r>(
    plan: &DialPlan,
    number: &'a str,
    region: impl FnOnce() -> Option<&'r str>,
    format: impl FnOnce(&str, &str) -> Option<String>,
) -> Option<Cow<'a, str>> {
    if is_e164(number) {
        return Some(Cow::Borrowed(number));
    }
    if !digits(number, 7..=20) {
        return None;
    }
    let formatted = format(number, region()?)?;
    (plan.current() && is_e164(&formatted)).then_some(Cow::Owned(formatted))
}

impl Network {
    fn region(&self) -> Option<&str> {
        if self.region == [0; 2] {
            return None;
        }
        std::str::from_utf8(&self.region).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A call for help never goes over IMS here: its number has no full form,
    /// so its line is not asked, and it takes the circuit. Model only.
    #[test]
    fn a_number_for_help_has_no_way_over_ims() {
        let xml = br#"<serviceproviders><country code="de"><provider><name>Test</name>
            <network-id mcc="001" mnc="01"/></provider></country></serviceproviders>"#;
        let owner = Arc::new(());
        let plan = DialPlan::shared(None, xml, b"<apns/>", &owner);
        for number in ["112", "110", "911", "999", "000", "08", "118", "119"] {
            let full = plan.full_number_for_home_with(number, "00101", |_, _| panic!());
            assert!(full.is_none(), "{number}");
            assert!(normalize_national(number, "DE").is_none());
        }
        let full = plan.full_number_for_home_with("0000000", "00101", |_, region| {
            assert_eq!(region, "DE");
            Some("+9990000001".into())
        });
        assert!(full.is_some(), "every other number still has one");
    }

    #[test]
    fn shared_plan_is_owned_by_the_file_seal_even_when_xml_matches() {
        let xml = br#"<serviceproviders><country code="us"><provider><name>Test</name>
            <network-id mcc="001" mnc="01"/></provider></country></serviceproviders>"#;
        let owner = Arc::new(());
        let other = Arc::new(());
        let plan = DialPlan::shared(None, xml, b"<apns/>", &owner);
        let same = DialPlan::shared(Some(&plan), xml, b"<apns/>", &owner);
        let distinct = DialPlan::shared(Some(&plan), xml, b"<apns/>", &other);
        assert!(Arc::ptr_eq(&plan, &same));
        assert!(!Arc::ptr_eq(&plan, &distinct));
        assert_eq!(plan.operator("00101"), "Test");
        assert_eq!(plan.home_region("001010"), Some("US"));
        let normalized = plan.full_number_for_home_with("0000000", "00101", |_, _| {
            drop(owner);
            Some("+9990000001".into())
        });
        assert!(normalized.is_none());
        assert_eq!(same.operator("00101"), "00101");
        assert!(same.regions_by_plmn().next().is_none());
        assert_eq!(same.home_plmn("001010"), None);
        assert!(same
            .full_number_with("0000000", "001010", |_, _| panic!())
            .is_none());
        assert_eq!(distinct.operator("00101"), "Test");
        assert_eq!(distinct.home_region("001010"), Some("US"));
        let restored = Arc::new(());
        let fresh = DialPlan::shared(Some(&plan), xml, b"<apns/>", &restored);
        assert!(!Arc::ptr_eq(&fresh, &plan));
        assert_eq!(fresh.operator("00101"), "Test");
        assert_eq!(plan.operator("00101"), "00101");
    }

    #[test]
    fn withdrawn_home_or_visited_only_catalogue_never_supplies_a_country() {
        let xml = br#"<r><country code="ca"><network-id mcc="001" mnc="010"/></country></r>"#;
        let owner = Arc::new(());
        let plan = DialPlan::shared(None, xml, b"<apns/>", &owner);
        assert!(plan.current());
        assert!(plan
            .full_number_for_home_with("0000000", "00101", |_, _| panic!())
            .is_none());
        drop(owner);
        assert!(!plan.current());
        for unavailable in [&*plan, &DialPlan::default()] {
            assert!(unavailable
                .full_number_for_home_with("0000000", "001010", |_, _| panic!())
                .is_none());
            assert_eq!(
                unavailable.full_number_for_home_with("+9990000001", "001010", |_, _| panic!()),
                Some(Cow::Borrowed("+9990000001"))
            );
        }
    }

    #[test]
    fn exact_home_does_not_guess_mnc_length_or_country() {
        let xml = br#"<serviceproviders>
            <country code="us"><network-id mcc="001" mnc="01"/></country>
            <country code="ca"><network-id mcc="001" mnc="010"/></country>
            <country code="us"><network-id mcc="001" mnc="02"/></country>
            <country code="ca"><network-id mcc="001" mnc="02"/></country>
        </serviceproviders>"#;
        let plan = DialPlan::from_xml(Some(xml), None);
        assert_eq!(plan.home_region("001010"), None);
        for (home, expected) in [("00101", "US"), ("001010", "CA")] {
            let result = plan.full_number_for_home_with("0000000", home, |_, region| {
                assert_eq!(region, expected);
                Some("+9990000001".into())
            });
            assert_eq!(result.as_deref(), Some("+9990000001"));
            assert!(plan
                .full_number_for_home_with("0000000", home, |_, _| Some("+01".into()))
                .is_none());
        }
        for home in ["", "0010", "00102", "001011", "0010100", "00101#", "0010０"] {
            assert!(plan
                .full_number_for_home_with("0000000", home, |_, _| panic!())
                .is_none());
            assert_eq!(
                plan.full_number_for_home_with("+9990000001", home, |_, _| panic!()),
                Some(Cow::Borrowed("+9990000001"))
            );
        }
    }
}
