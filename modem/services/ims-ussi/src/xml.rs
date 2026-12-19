//! 3GPP USSD XML. Only unqualified, direct children carry data. Extension
//! elements are still parsed and checked for well-formedness.

use crate::{wire::valid_text, Error};
use ims_reginfo::xml::{parse, Event};

const OPEN: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\r\n<ussd-data>";
const CLOSE: &str = "</ussd-data>";
const MAX_DOCUMENT: usize = 8192;
const MAX_TEXT: usize = 2048;

#[derive(PartialEq, Eq)]
pub enum Body {
    Text(String),
    Error(u8),
}

pub fn text(value: &str) -> Result<String, Error> {
    if !valid_text(value) {
        return Err(Error::InvalidText);
    }
    let mut result = String::with_capacity(OPEN.len() + CLOSE.len() + 27 + value.len());
    result.push_str(OPEN);
    result.push_str("<ussd-string>");
    for c in value.chars() {
        match c {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            _ => result.push(c),
        }
    }
    result.push_str("</ussd-string>");
    result.push_str(CLOSE);
    Ok(result)
}

pub fn error(code: u8) -> Result<String, Error> {
    if !(1..=4).contains(&code) {
        return Err(Error::InvalidText);
    }
    Ok(format!("{OPEN}<error-code>{code}</error-code>{CLOSE}"))
}

pub fn read(document: &str) -> Result<Body, Error> {
    if document.is_empty()
        || document.len() > MAX_DOCUMENT
        || document.contains('\u{fffd}')
        || document.contains("<!DOCTYPE")
        || document.contains("<!ENTITY")
    {
        return Err(Error::InvalidXml);
    }

    let mut fields = [None, None, None];
    let mut collecting: Option<usize> = None;
    let mut invalid = false;
    parse(document, |event| match event {
        Event::Start(elem) if elem.depth == 0 => {
            invalid |= elem.namespace.is_some() || elem.name != "ussd-data";
        }
        Event::Start(elem) if elem.depth == 1 => {
            collecting = match (elem.namespace, elem.name) {
                (None, "ussd-string") => Some(0),
                (None, "language") => Some(1),
                (None, "error-code") => Some(2),
                _ => None,
            };
            if let Some(idx) = collecting {
                invalid |= fields[idx].replace(String::new()).is_some();
            }
        }
        Event::Start(_) => invalid |= collecting.is_some(),
        Event::Text(fragment) => {
            if let Some(idx) = collecting {
                if let Some(field) = &mut fields[idx] {
                    field.push_str(fragment);
                }
            }
        }
        Event::End { depth: 1 } => collecting = None,
        Event::End { .. } => {}
    })
    .map_err(|_| Error::InvalidXml)?;

    let [text, language, code] = fields;
    if invalid
        || language.is_some_and(|s| {
            !(2..=8).contains(&s.len()) || !s.bytes().all(|b| b.is_ascii_alphabetic())
        })
    {
        return Err(Error::InvalidXml);
    }
    if let Some(code) = code {
        let code = code.trim();
        let digits = code.strip_prefix(['+', '-']).unwrap_or(code);
        if !(1..=10).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::InvalidXml);
        }
        // Unknown but syntactically valid error codes mean network error.
        let code = code.parse::<i64>().map_err(|_| Error::InvalidXml)?;
        return Ok(Body::Error(if (1..=4).contains(&code) {
            code as u8
        } else {
            1
        }));
    }
    text.filter(|s| s.len() <= MAX_TEXT)
        .map(Body::Text)
        .ok_or(Error::InvalidXml)
}
