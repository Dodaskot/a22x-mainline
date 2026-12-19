// SPDX-License-Identifier: GPL-2.0-or-later
//! A small reader for D-Bus rule files: which `<policy>` block grants an
//! `own` or `own_prefix` that covers one of the protected names. Comments and
//! everything else are ignored; an element that cannot be read is refused.
use a22x_admission_native::Result;

fn attribute<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(at) = rest.find(key) {
        let before = rest[..at].chars().last();
        let after = &rest[at + key.len()..];
        let after = after.trim_start();
        if before.is_some_and(char::is_whitespace) && after.starts_with('=') {
            let value = after[1..].trim_start();
            let quote = value.chars().next()?;
            if quote != '"' && quote != '\'' {
                return None;
            }
            let end = value[1..].find(quote)?;
            return Some(&value[1..1 + end]);
        }
        rest = &rest[at + key.len()..];
    }
    None
}

fn covers(name: &str, own: Option<&str>, prefix: Option<&str>) -> bool {
    own.is_some_and(|o| o == "*" || o == name)
        || prefix.is_some_and(|p| {
            p == "*" || name == p || name.strip_prefix(p).is_some_and(|r| r.starts_with('.'))
        })
}

/// Root (by name or number) may own the names. Nobody else may be granted it,
/// in any context, by any file the bus reads.
pub(crate) fn check(text: &str, names: &[&str]) -> Result<()> {
    let mut rest = text;
    let mut holder: Option<bool> = None;
    while let Some(open) = rest.find('<') {
        rest = &rest[open..];
        if let Some(body) = rest.strip_prefix("<!--") {
            let end = body.find("-->").ok_or("policy-syntax")?;
            rest = &body[end + 3..];
            continue;
        }
        let end = rest.find('>').ok_or("policy-syntax")?;
        let tag = &rest[1..end];
        rest = &rest[end + 1..];
        let element = tag
            .trim_start_matches('/')
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or_default();
        match (element, tag.starts_with('/')) {
            ("policy", false) => {
                let root = matches!(attribute(tag, "user"), Some("root" | "0"));
                holder = Some(root);
                if tag.trim_end().ends_with('/') {
                    holder = None;
                }
            }
            ("policy", true) => holder = None,
            ("allow", false) => {
                let own = attribute(tag, "own");
                let prefix = attribute(tag, "own_prefix");
                if names.iter().any(|n| covers(n, own, prefix)) {
                    match holder {
                        Some(true) => {}
                        Some(false) => return Err("policy-foreign-owner"),
                        None => return Err("policy-syntax"),
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}
