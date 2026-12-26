use a22x_ims_core::*;

const OWN: &str = "<sip:local@[2001:db8::1]:5062>";
fn meta(contact: &str) -> RegisterMetadata<'_> {
    RegisterMetadata {
        domain: "ims.invalid",
        local: "2001:db8::1".parse().unwrap(),
        via_port: 5062,
        contact,
        call_id: "synthetic",
        sequence: 21,
        branch: 0xabcdef,
        expires: 7200,
    }
}
fn ok(extra: &str) -> String {
    format!("SIP/2.0 200 OK\r\nv: SIP/2.0/UDP host;branch=z9hG4bKabcdef;rport=9\r\ni: synthetic\r\nCSeq: 21 REGISTER\r\nContact: {OWN};expires=60\r\n{extra}l: 0\r\n\r\n")
}

#[test]
fn matching_copy_has_exactly_the_public_transaction_fields() {
    let offered = format!("{OWN};audio;+sip.instance=\"<opaque>\";feature=\"a,b\"");
    let rendered = meta(&offered).render().unwrap();
    assert_eq!(rendered,format!("REGISTER sip:ims.invalid SIP/2.0\r\nVia: SIP/2.0/UDP [2001:db8::1]:5062;branch=z9hG4bKabcdef;rport\r\nCall-ID: synthetic\r\nCSeq: 21 REGISTER\r\nContact: {OWN}\r\nExpires: 7200\r\nContent-Length: 0\r\n\r\n"));
    let fields = registered_fields(&rendered, &ok("")).unwrap();
    assert_eq!(fields.identity, "sip:local@ims.invalid");
    assert_eq!(fields.lifetime, 60);
    assert!(fields.routes.is_empty());
}

#[test]
fn invalid_local_context_cannot_produce_a_matching_copy() {
    for values in [
        RegisterMetadata {
            via_port: 0,
            ..meta(OWN)
        },
        RegisterMetadata {
            domain: "ims.invalid\r\nInjected: y",
            ..meta(OWN)
        },
        RegisterMetadata {
            call_id: "x\r\nInjected: y",
            ..meta(OWN)
        },
        RegisterMetadata {
            sequence: 0,
            ..meta(OWN)
        },
        RegisterMetadata {
            branch: 1 << 48,
            ..meta(OWN)
        },
        RegisterMetadata {
            local: "2001:db8::2".parse().unwrap(),
            ..meta(OWN)
        },
        RegisterMetadata {
            contact: "<sip:local@[2001:db8::1]:5062>, <sip:other@[2001:db8::1]:5062>",
            ..meta(OWN)
        },
    ] {
        assert!(values.render().is_err());
    }
}

#[test]
fn folded_fields_and_quoted_commas_preserve_route_order() {
    let msg=ok("P-Associated-URI: \"X, Y\" <sip:registered@ims.invalid>,\r\n <tel:test>\r\nService-Route: \"One, Two\" <sip:one.invalid;lr>,\r\n\t<sip:two.invalid;lr>\r\nService-Route: <sip:three.invalid;lr>\r\n");
    let fields = registered_fields(&meta(OWN).render().unwrap(), &msg).unwrap();
    assert_eq!(fields.identity, "sip:registered@ims.invalid");
    assert_eq!(
        fields.routes,
        [
            "\"One, Two\" <sip:one.invalid;lr>",
            "<sip:two.invalid;lr>",
            "<sip:three.invalid;lr>"
        ]
    );
}

#[test]
fn never_publish_unmatched_partial_or_ambiguous_register() {
    let metadata = meta(OWN).render().unwrap();
    for invalid in [
        ok("").replace("200 OK", "401 Other"),
        ok("").replace("21 REGISTER", "22 REGISTER"),
        ok("").replace("abcdef", "ABCDEF"),
        ok("").replace("expires=60", "expires=0"),
        ok("").replace("local@", "peer@"),
        ok("").trim_end().to_owned(),
        ok("") + "extra",
        ok("Content-Length: 0\r\n"),
        ok("i: other\r\n"),
        ok("bad line\r\n"),
        ok("Service-Route: <sip:first.invalid> <sip:second.invalid>\r\n"),
        ok("Service-Route: <tel:test>\r\n"),
        ok("Service-Route: <sip:x>,\r\n"),
        ok("P-Associated-URI: <sip:x> <tel:y>\r\n"),
        ok("P-Associated-URI: <sip:bad uri>\r\n"),
        ok("P-Associated-URI: <http://example.invalid>\r\n"),
        ok("P-Associated-URI: <sip:x>\r\nService-Route: <sip:y>\nInjected: z\r\n"),
    ] {
        assert!(registered_fields(&metadata, &invalid).is_err());
    }
    let invalid = metadata.replace("Expires: 7200", "Expires: 0");
    assert!(registered_fields(&invalid, &ok("")).is_err());
    let unexpected = metadata.replace("21 REGISTER", "21 INVITE");
    assert!(registered_fields(&unexpected, &ok("").replace("21 REGISTER", "21 INVITE")).is_err());
    let many = "Service-Route: <sip:one.invalid;lr>\r\n".repeat(65);
    assert!(matches!(
        registered_fields(&metadata, &ok(&many)),
        Err(Error::TooMany)
    ));
}
