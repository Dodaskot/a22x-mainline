//! Translate public provider and APN XML into compact immutable rows.
use std::borrow::Cow;

use ims_reginfo::xml::{parse, Event};

use super::{digits, operator, Network, SourceStatus};

pub(super) fn append(
    rows: &mut Vec<Network>,
    input: Option<&[u8]>,
    names: Option<&mut operator::Names>,
) -> SourceStatus {
    let Some(input) = input else {
        return SourceStatus::Missing;
    };
    let Ok(input) = std::str::from_utf8(input) else {
        return SourceStatus::Invalid;
    };
    let (xml, tag) = match names {
        Some(_) => (provider_document(input), "network-id"),
        None => (Cow::Borrowed(input), "apn"),
    };
    let mut labels = operator::Builder::default();
    let mark = rows.len();
    let mut region = [0; 2];
    let result = parse(&xml, |event| {
        if names.is_some() {
            labels.visit(&event, rows);
        }
        match event {
            Event::Start(node) if node.namespace.is_none() => {
                // ElementTree's root.findall("country") considers direct children
                // only. network-id rows anywhere still count towards home_plmn.
                if names.is_some() && node.depth == 1 && node.name == "country" {
                    region = node.attr("code").and_then(country_code).unwrap_or_default();
                }
                if node.name == tag {
                    if let (Some(mcc), Some(mnc)) = (node.attr("mcc"), node.attr("mnc")) {
                        if digits(mcc, 3..=3) && digits(mnc, 2..=3) {
                            let mut plmn = [0; 6];
                            plmn[..3].copy_from_slice(mcc.as_bytes());
                            plmn[3..3 + mnc.len()].copy_from_slice(mnc.as_bytes());
                            rows.push(Network { plmn, region });
                        }
                    }
                }
            }
            Event::End { depth: 1 } => region = [0; 2],
            _ => {}
        }
    });
    if result.is_err() {
        rows.truncate(mark);
        return SourceStatus::Invalid;
    }
    if let Some(output) = names {
        *output = labels.finish();
    }
    SourceStatus::Parsed
}

// Match uppercasing before testing the ASCII range, including expansions.
fn country_code(code: &str) -> Option<[u8; 2]> {
    let mut chars = code.chars().flat_map(char::to_uppercase);
    let a = chars.next()?;
    let b = chars.next()?;
    (a.is_ascii_uppercase() && b.is_ascii_uppercase() && chars.next().is_none())
        .then_some([a as u8, b as u8])
}

fn trim_xml(s: &str) -> &str {
    s.trim_start_matches([' ', '\t', '\r', '\n'])
}

fn after_space(s: &str) -> Option<&str> {
    let rest = trim_xml(s);
    (rest.len() < s.len()).then_some(rest)
}

// mobile-broadband-provider-info declares its local DTD in the prologue.
// Do not load it, resolve entities or admit an arbitrary internal subset.
// All other markup is left to the shared, DTD-free XML parser.
fn provider_document(input: &str) -> Cow<'_, str> {
    // Leave the original BOM for the shared parser to consume exactly once.
    let mut tail = trim_xml(input.strip_prefix('\u{feff}').unwrap_or(input));
    loop {
        let next = if let Some(pi) = tail.strip_prefix("<?") {
            pi.split_once("?>")
        } else if let Some(comment) = tail.strip_prefix("<!--") {
            comment.split_once("-->")
        } else {
            None
        };
        let Some((_, rest)) = next else { break };
        tail = trim_xml(rest);
    }
    let Some(rest) = after_provider_declaration(tail) else {
        return Cow::Borrowed(input);
    };
    let mut xml = String::with_capacity(input.len());
    xml.push_str(&input[..input.len() - tail.len()]);
    xml.push_str("<!---->");
    xml.push_str(rest);
    Cow::Owned(xml)
}

fn after_provider_declaration(s: &str) -> Option<&str> {
    let s = after_space(s.strip_prefix("<!DOCTYPE")?)?;
    let s = after_space(s.strip_prefix("serviceproviders")?)?;
    let s = after_space(s.strip_prefix("SYSTEM")?)?;
    let quote = s.chars().next().filter(|q| matches!(q, '\'' | '"'))?;
    let (file, rest) = s.strip_prefix(quote)?.split_once(quote)?;
    if !matches!(file, "serviceproviders.2.dtd" | "serviceproviders.dtd") {
        return None;
    }
    trim_xml(rest).strip_prefix('>')
}
