use ims_reginfo::{
    uri_key, BindingDetail as D, BindingEvent as B, RegInfo, Verdict as V, MAX_BYTES, MAX_ROWS,
};

const AOR: &str = "sip:owner@example.invalid";
const TARGET: &str = "sip:device@edge.invalid:80";
const NS: &str = "urn:ietf:params:xml:ns:reginfo";

fn dialog() -> RegInfo {
    RegInfo::new(AOR, TARGET).unwrap()
}

fn doc(version: u32, state: &str, content: &str) -> String {
    format!(r#"<reginfo xmlns="{NS}" state="{state}" version="{version}">{content}</reginfo>"#)
}

fn reg(attrs: &str, content: &str) -> String {
    format!(r#"<registration id="row" aor="{AOR}" {attrs}>{content}</registration>"#)
}

fn contact(id: &str, event: &str, uri: &str) -> String {
    let state = match event {
        "registered" | "created" | "refreshed" | "shortened" => "active",
        _ => "terminated",
    };
    format!(r#"<contact id="{id}" state="{state}" event="{event}"><uri>{uri}</uri></contact>"#)
}

fn body(version: u32, scope: &str, content: &str) -> String {
    doc(version, scope, &reg("state='active'", content))
}

#[test]
fn equality_folds_only_scheme_and_host() {
    let expected = uri_key("sip:User@[2001:db8::1]:80;x=Y").unwrap();
    assert_eq!(
        uri_key("SIP:User@[2001:0DB8:0::1]:80;x=Y").unwrap(),
        expected
    );
    for different in [
        "sips:User@[2001:db8::1]:80;x=Y",
        "sip:user@[2001:db8::1]:80;x=Y",
        "sip:User@[2001:db8::1]:080;x=Y",
        "sip:User@[2001:db8::1]:80;x=y",
        "sip:User@[2001:db8::1]:80",
    ] {
        assert_ne!(uri_key(different).unwrap(), expected);
    }
    assert!(dialog().matches_aor("SIP:owner@EXAMPLE.INVALID"));
    assert!(!dialog().matches_aor("sip:owner@example.invalid;transport=udp"));
    assert!(!dialog().matches_aor("unparseable"));
    for invalid in [
        "sip:u",
        "sip:u@[::g]",
        "sip:u@host:0",
        "sip:u@host:65536",
        "sip:u@host:+80",
        "sip:u@host:000080",
        "sip:@host",
        "sip:u u@h",
        "tel:any",
    ] {
        assert!(uri_key(invalid).is_none());
        assert!(RegInfo::new(invalid, TARGET).is_err());
        assert!(RegInfo::new(AOR, invalid).is_err());
    }
}

#[test]
fn two_dialogs_do_not_share_contacts_or_versions() {
    let mut first = dialog();
    let mut second = RegInfo::new(AOR, "sip:other@edge.invalid:80").unwrap();
    let active = contact("a", "created", TARGET);
    let loss = contact("a", "unregistered", TARGET);
    assert_eq!(first.apply(body(5, "full", &active)), V::Active);
    assert_eq!(first.binding_event(), Some(B::Active));
    assert_eq!(second.apply(body(5, "full", &active)), V::Unknown);
    assert_eq!(second.detail(), Some(D::UriOther));
    assert_eq!(second.active_count(), 0);
    assert_eq!(first.apply(body(6, "partial", &loss)), V::Lost);
    assert_eq!(first.binding_event(), Some(B::Unregistered));
    assert_eq!(second.version(), Some(5));
    assert_eq!(second.apply(body(6, "partial", &loss)), V::Unchanged);
    assert_eq!(second.binding_event(), None);
    assert_eq!(second.detail(), None);
    assert_eq!(
        second.profile(),
        Some("scope=partial active=none ended=other")
    );
    second.reset();
    assert_eq!(second.version(), None);
    assert!(!second.synced());
    assert_eq!(second.profile(), None);
    assert!(second.matches_aor(AOR));
    assert_eq!(
        second.apply(body(
            0,
            "full",
            &contact("b", "created", "sip:other@edge.invalid:80")
        )),
        V::Active
    );
    assert_eq!(first.active_count(), 0);
}

#[test]
fn malformed_stale_and_skipped_updates_have_distinct_precedence() {
    let mut state = dialog();
    let active = contact("a", "registered", TARGET);
    let lost = contact("a", "rejected", TARGET);
    assert_eq!(state.apply(body(1, "partial", &active)), V::Resync);
    assert_eq!(state.detail(), Some(D::Partial));
    assert!(!state.synced());
    assert_eq!(state.apply(body(2, "partial", &active)), V::Resync);
    assert_eq!(state.apply(body(2, "full", &active)), V::Unchanged);
    assert_eq!(state.apply(body(3, "full", &active)), V::Active);
    assert_eq!(state.apply(body(3, "full", "<contact/>")), V::Unchanged);
    assert_eq!(state.binding_event(), None);
    assert_eq!(state.detail(), None);
    assert_eq!(state.apply(body(3, "full", &lost) + "<"), V::Unknown);
    assert_eq!(state.detail(), Some(D::Document));
    assert_eq!(
        state.apply(body(8, "partial", &(lost.clone() + "<contact/>"))),
        V::Unknown
    );
    assert_eq!(state.detail(), Some(D::InvalidRow));
    assert!(state.synced());
    assert_eq!(state.version(), Some(3));
    assert_eq!(state.active_count(), 1);
    assert_eq!(
        state.apply(body(4, "partial", &contact("a", "rejected", "sip:other@x"))),
        V::Unknown
    );
    assert_eq!(state.detail(), Some(D::InvalidRow));
    assert_eq!(state.apply(body(5, "partial", &lost)), V::Resync);
    assert_eq!(state.version(), Some(5));
    assert_eq!(state.active_count(), 0);
    assert!(!state.synced());
    assert_eq!(state.binding_event(), None);
    assert_eq!(state.apply(body(u32::MAX, "full", &active)), V::Active);
    assert_eq!(state.apply(body(0, "partial", &lost)), V::Unchanged);
}

#[test]
fn network_events_require_unanimity_and_no_remaining_active_row() {
    let mut state = dialog();
    let active = contact("a", "created", TARGET) + &contact("b", "refreshed", TARGET);
    assert_eq!(state.apply(body(1, "full", &active)), V::Active);
    assert_eq!(state.binding_event(), Some(B::Active));
    assert_eq!(
        state.apply(body(2, "partial", &contact("a", "deactivated", TARGET))),
        V::Active
    );
    assert_eq!(state.binding_event(), None);
    assert_eq!(
        state.apply(body(3, "partial", &contact("b", "deactivated", TARGET))),
        V::Lost
    );
    assert_eq!(state.binding_event(), Some(B::Deactivated));
    let mixed = contact("a", "rejected", TARGET) + &contact("b", "expired", TARGET);
    assert_eq!(state.apply(body(4, "full", &mixed)), V::Lost);
    assert_eq!(state.binding_event(), None);
    let init = reg("state='init'", &contact("a", "rejected", TARGET));
    assert_eq!(state.apply(doc(5, "full", &init)), V::Lost);
    assert_eq!(state.binding_event(), None);
    assert_eq!(state.apply(doc(6, "full", "")), V::Unknown);
    assert_eq!(state.detail(), Some(D::NoRows));
    assert_eq!(state.binding_event(), None);
}

#[test]
fn structural_profile_never_exposes_values() {
    let mut state = dialog();
    let raw = contact(
        "hidden",
        "created",
        &format!("{TARGET};transport=tcp;internal=value?name=private"),
    ) + &contact("a", "registered", &format!("{TARGET};TRANSPORT=UDP"))
        + &contact("b", "expired", "sip:device@edge.invalid:080")
        + &contact("c", "expired", "sip:device@edge.invalid")
        + &contact("d", "expired", "bad");
    assert_eq!(state.apply(body(1, "full", &raw)), V::Unknown);
    assert_eq!(state.detail(), Some(D::UriMixed));
    assert_eq!(
        state.profile(),
        Some("scope=full active=transport-params-query+udp ended=absent+decimal+format")
    );
    let visible = format!("{state:?} {:?} {:?}", state.aor(), state.profile());
    for secret in [
        "hidden", "internal", "value", "private", "owner", "device", "invalid",
    ] {
        assert!(!visible.contains(secret));
    }
    assert_eq!(
        state.apply(body(2, "full", &(raw + &contact("e", "created", TARGET)))),
        V::Active
    );
    assert_eq!(state.profile(), None);
}

#[test]
fn only_direct_scoped_contacts_are_interpreted() {
    let mut state = dialog();
    let input = format!(
        r#"<?xml version="1.0"?>
<r:reginfo xmlns:r="{NS}" state="full" version="3">
    <registration state="invalid"/>
    <r:registration id="other" aor="sip:stranger@x" state="active"><r:contact/></r:registration>
    <r:registration xmlns="{NS}" id="row" aor="sip:ow&#110;er@example.invalid" state="active">
        <box><contact/></box>
        <contact id="a" state="active" event="created">
            <uri xmlns="urn:extension">ignored</uri>
            <r:uri>  sip:dev<?mark?>ice<!-- split -->@<![CDATA[EDGE.invalid:8]]>&#x30;  </r:uri>
        </contact>
    </r:registration>
</r:reginfo>"#
    );
    assert_eq!(state.apply(input), V::Active);
    assert_eq!(state.active_count(), 1);
    for invalid in [
        contact("x", "created", "sip:<x/>device@edge.invalid:80"),
        contact("x", "registered", TARGET).replace("</uri>", "</uri><uri/>"),
        contact("x", "shortened", TARGET),
        contact("x", "probation", TARGET),
        contact("x", "registered", TARGET).repeat(2),
        contact("x", "created", "\n\t"),
    ] {
        assert_eq!(state.apply(body(4, "full", &invalid)), V::Unknown);
        assert_eq!(state.detail(), Some(D::InvalidRow));
        assert_eq!(state.version(), Some(3));
    }
}

#[test]
fn bounded_document_and_inventory_are_checked_before_commit() {
    let mut state = dialog();
    let mut padded = doc(1, "full", "");
    padded.push_str(&" ".repeat(MAX_BYTES - padded.len()));
    assert_eq!(state.apply(&padded), V::Unknown);
    assert_eq!(state.detail(), Some(D::NoRows));
    for bad in [
        vec![0xff],
        vec![0],
        (padded + " ").into_bytes(),
        doc(2, "full", "<!-- <!DOCTYPE -->").into_bytes(),
    ] {
        assert_eq!(state.apply(bad), V::Unknown);
        assert_eq!(state.detail(), Some(D::Document));
        assert_eq!(state.version(), Some(1));
    }
    let many: String = (0..MAX_ROWS)
        .map(|id| contact(&id.to_string(), "created", TARGET))
        .collect();
    assert_eq!(state.apply(body(2, "full", &many)), V::Active);
    let extra = contact("next", "created", TARGET);
    assert_eq!(state.apply(body(3, "partial", &extra)), V::Unknown);
    assert_eq!(state.detail(), Some(D::InvalidRow));
    assert_eq!(state.active_count(), MAX_ROWS);
    // Only the final count matters. Adding first and removing second is valid.
    assert_eq!(
        state.apply(body(
            3,
            "partial",
            &(extra + &contact("0", "expired", TARGET))
        )),
        V::Active
    );
    assert_eq!(state.active_count(), MAX_ROWS);
    assert_eq!(state.binding_event(), None);
}
