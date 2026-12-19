use ims_reginfo::xml::{parse, Event, XmlError};

#[test]
fn namespace_scopes_and_normalization() {
    let source = "\u{feff}<?xml version='1.0' encoding='UTF-8' standalone='yes'?>\r\n\
                  <outer xmlns='urn:demo' xmlns:e='urn:other'>\
                    <e:item x='a\tb\r\nc&#xa;&#x9;' e:x='ignore'/>\
                    <inner xmlns='' xmlns:e='urn:temp'>\
                       <e:leaf/>a\r\nb&amp;<![CDATA[\r<text>]]><?pi?><!-- note -->&#x1f642;\
                    </inner>\
                    <e:leaf/><leaf/>\
                  </outer>";
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut text = String::new();
    parse(source, |event| match event {
        Event::Start(e) => {
            starts.push((
                e.depth,
                e.namespace.unwrap_or_default().to_owned(),
                e.name.to_owned(),
            ));
            if e.name == "item" {
                assert_eq!(e.attr("x"), Some("a b c\n\t"));
                assert_eq!(e.attr("e:x"), None);
            }
            assert_eq!(e.attr("xmlns"), None);
        }
        Event::End { depth } => ends.push(depth),
        Event::Text(s) => text.push_str(s),
    })
    .unwrap();
    assert_eq!(
        starts,
        [
            (0, "urn:demo".into(), "outer".into()),
            (1, "urn:other".into(), "item".into()),
            (1, "".into(), "inner".into()),
            (2, "urn:temp".into(), "leaf".into()),
            (1, "urn:other".into(), "leaf".into()),
            (1, "urn:demo".into(), "leaf".into()),
        ]
    );
    assert_eq!(ends, [1, 2, 1, 1, 1, 0]);
    assert_eq!(text, "a\nb&\n<text>🙂");
}

#[test]
fn invalid_xml_is_rejected_even_after_a_valid_root() {
    for input in [
        "",
        " ",
        "body",
        "<x",
        "<x></y>",
        "<x/><y/>",
        "<x/>tail",
        "<x/><!--",
        "<!DOCTYPE x><x/>",
        "<!ENTITY x 'test'><x/>",
        "<x>&none;</x>",
        "<x>&#x0;</x>",
        "<x>&#+1;</x>",
        "<x>&#xD800;</x>",
        "<x>&#1114112;</x>",
        "<x>\u{7}</x>",
        "<x>&#x;</x>",
        "<x>]]></x>",
        "<x><!-- a--b --></x>",
        "<x><!--a---></x>",
        "<x><![CDATA[a</x>",
        "<![CDATA[text]]><x/>",
        "<x a='<'>x</x>",
        "<x a='x'b='y'/>",
        "<x xmlns:x='a' xmlns:y='a' x:b='' y:b=''/>",
        "<x xmlns='a' xmlns='a'/>",
        "<x x='1' x='2'/>",
        "<d:x/>",
        "<x d:a='v'/>",
        "<a:b:c/>",
        "<x xmlns:xml='other'/>",
        "<x xmlns:p=''/>",
        "<x xmlns:xmlns='urn:bad'/>",
        "<x xmlns='http://www.w3.org/2000/xmlns/'/>",
        "<?xml?><x/>",
        "<?XML version='1.0'?><x/>",
        " <?xml version='1.0'?><x/>",
        "<?xml version='1.0' encoding='a+'?><x/>",
        "<?xml standalone='yes'?><x/>",
        "<?xml version='1.0' standalone='true'?><x/>",
        "<?a:b?><x/>",
        "<x><?xml?></x>",
    ] {
        assert_eq!(parse(input, |_| {}), Err(XmlError), "{input}");
    }
}

#[test]
fn deep_extensions_use_an_iterative_stack() {
    let depth = 8_000;
    let input = "<x>".repeat(depth) + &"</x>".repeat(depth);
    let mut observed = 0;
    parse(&input, |event| {
        if let Event::Start(element) = event {
            assert_eq!(element.depth, observed);
            observed += 1;
        }
    })
    .unwrap();
    assert_eq!(observed, depth);
}

#[test]
fn callers_can_supply_larger_catalogs_without_lifting_the_reginfo_limit() {
    let row = "<country code='ZZ'><network-id mcc='000' mnc='00'/></country>";
    let input = "<catalog>".to_string() + &row.repeat(35_000) + "</catalog>";
    let mut count = 0;
    parse(&input, |event| {
        if let Event::Start(e) = event {
            if e.depth == 2 && e.name == "network-id" && e.namespace.is_none() {
                assert_eq!(e.attr("mcc"), Some("000"));
                assert_eq!(e.attr("mnc"), Some("00"));
                count += 1;
            }
        }
    })
    .unwrap();
    assert_eq!(count, 35_000);
}

#[test]
fn attribute_count_excludes_only_namespace_declarations() {
    let source = r#"<root xmlns="urn:base" xmlns:x="urn:x">
        <apn xmlns="" xmlns:y="urn:y" name="test" code="xx"/>
        <apn name="test" code="xx" x:code="xx" xml:lang="uk"/>
        <leaf xmlns:x="urn:other" xmlns_extra="kept" x:xmlns="also-kept"/>
    </root>"#;
    let mut counts = Vec::new();
    parse(source, |event| {
        if let Event::Start(e) = event {
            counts.push(e.attribute_count());
            if e.name == "apn" {
                assert_eq!(e.attr("code"), Some("xx"));
                assert_eq!(e.attr("x:code"), None);
            }
        }
    })
    .unwrap();
    assert_eq!(counts, [0, 2, 4, 2]);
}
