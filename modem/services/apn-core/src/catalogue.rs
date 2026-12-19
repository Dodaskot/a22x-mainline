//! MBPI apns-conf.xml decisions. Results are published only after the whole
//! document has passed XML and catalogue structure validation.

use ims_reginfo::xml::{parse, Element, Event};

use super::{valid_apn, valid_home, Apn, IP, IPV4V6, IPV6};

pub const MAX_CATALOGUE_BYTES: usize = 4 << 20;

fn document(raw: &[u8]) -> Option<&str> {
    if raw.len() > MAX_CATALOGUE_BYTES {
        return None;
    }
    let xml = std::str::from_utf8(raw).ok()?;
    // The local catalogue policy rejects these tokens even in comments.
    if xml.split('<').skip(1).any(|s| {
        ["!DOCTYPE", "!ENTITY"].iter().any(|token| {
            s.get(..token.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(token))
        })
    }) {
        return None;
    }
    // The shared XML parser receives decoded strings. Reject declarations
    // naming another codec instead of interpreting them silently as UTF-8.
    let start = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    if let Some(decl) = start
        .strip_prefix("<?xml")
        .filter(|s| s.starts_with(char::is_whitespace))
    {
        let (decl, _) = decl.split_once("?>")?;
        if let Some((_, rest)) = decl.split_once("encoding") {
            let value = rest.trim_start().strip_prefix('=')?.trim_start();
            let quote = value.chars().next()?;
            let (encoding, _) = value.strip_prefix(quote)?.split_once(quote)?;
            if !(encoding.eq_ignore_ascii_case("utf-8")
                || encoding.eq_ignore_ascii_case("utf8")
                || (xml.is_ascii()
                    && (encoding.eq_ignore_ascii_case("us-ascii")
                        || encoding.eq_ignore_ascii_case("ascii"))))
            {
                return None;
            }
        }
    }
    Some(xml)
}

fn scan(home: &str, raw: &[u8], mut consider: impl FnMut(&Element<'_>) -> bool) -> Option<()> {
    if !valid_home(home) {
        return None;
    }
    let (mcc, mnc) = home.split_at(3);
    let mut valid = true;
    parse(document(raw)?, |event| {
        let Event::Start(node) = event else { return };
        if !valid || node.depth > 1 {
            return;
        }
        let expected = if node.depth == 0 { "apns" } else { "apn" };
        if node.namespace.is_some() || node.name != expected {
            valid = false;
        } else if node.depth == 1 && node.attr("mcc") == Some(mcc) && node.attr("mnc") == Some(mnc)
        {
            valid = consider(&node);
        }
    })
    .ok()?;
    valid.then_some(())
}

fn protocol(value: &str) -> Option<u8> {
    if value.eq_ignore_ascii_case("ip") || value.eq_ignore_ascii_case("ipv4") {
        Some(IP)
    } else if value.eq_ignore_ascii_case("ipv6") {
        Some(IPV6)
    } else if value.eq_ignore_ascii_case("ipv4v6") {
        Some(IPV4V6)
    } else {
        None
    }
}

fn present(node: &Element<'_>, key: &str) -> bool {
    node.attr(key).is_some_and(|s| !s.is_empty())
}

// A disabled or different service can be ignored. An unusable matching
// Internet row must invalidate the result, even if a usable row was seen.
enum Internet {
    Skip,
    Reject,
    Usable { kind: u8, name: String },
}

fn internet_row(node: &Element<'_>) -> Internet {
    let service = node.attr("type").filter(|s| !s.is_empty()).unwrap_or("*");
    let enabled = node.attr("carrier_enabled").unwrap_or("true");
    if enabled == "0"
        || enabled.eq_ignore_ascii_case("false")
        || !service
            .split(',')
            .map(str::trim)
            .any(|s| s == "*" || s.eq_ignore_ascii_case("default"))
    {
        return Internet::Skip;
    }
    let Some(kind) = protocol(
        node.attr("protocol")
            .filter(|s| !s.is_empty())
            .unwrap_or("ipv4v6"),
    ) else {
        return Internet::Reject;
    };
    let roaming = node.attr("roaming_protocol").filter(|s| !s.is_empty());
    let name = node.attr("apn").unwrap_or_default().to_lowercase();
    if !(enabled == "1" || enabled.eq_ignore_ascii_case("true"))
        || !valid_apn(&name)
        || roaming.is_some_and(|s| protocol(s) != Some(kind))
        || [
            "mvno_type",
            "mvno_match_data",
            "proxy",
            "port",
            "roaming",
            "databearer",
        ]
        .iter()
        .any(|key| present(node, key))
        || [
            "bearer",
            "bearer_bitmask",
            "network_type_bitmask",
            "profile_id",
        ]
        .iter()
        .any(|key| !matches!(node.attr(key), None | Some("" | "0")))
        || ["carrier_id", "apn_set_id"]
            .iter()
            .any(|key| !matches!(node.attr(key), None | Some("" | "-1")))
    {
        return Internet::Reject;
    }
    Internet::Usable { kind, name }
}

fn allowed_field(field: &str) -> bool {
    field.len() <= 99
        && field.bytes().all(|b| b.is_ascii_graphic())
        && !matches!(field, "-" | "reopen")
}

/// Match only a single distinct usable local Internet tuple for this home.
/// Repeated identical rows are harmless. Never select by ordering.
pub fn local_apn(home: &str, catalogue: &[u8]) -> Option<Apn> {
    let mut selected: Option<Apn> = None;
    scan(home, catalogue, |node| {
        let (kind, name) = match internet_row(node) {
            Internet::Skip => return true,
            Internet::Reject => return false,
            Internet::Usable { kind, name } => (kind, name),
        };
        let auth_type = node.attr("authtype").unwrap_or_default();
        let user = node.attr("user").unwrap_or_default();
        let password = node.attr("password").unwrap_or_default();
        if present(node, "auth")
            || !matches!(auth_type, "" | "-1" | "0")
            || (auth_type == "0" && (!user.is_empty() || !password.is_empty()))
            || !allowed_field(user)
            || !allowed_field(password)
        {
            return false;
        }
        if let Some(previous) = &selected {
            return previous.fields() == (kind, name.as_str(), user, password);
        }
        selected = Some(Apn {
            kind,
            name,
            user: user.to_owned(),
            password: password.to_owned(),
        });
        true
    })?;
    selected
}

fn default_and_supl(flags: &str) -> bool {
    let mut flags = flags.split(',').map(str::trim);
    let (Some(a), Some(b), None) = (flags.next(), flags.next(), flags.next()) else {
        return false;
    };
    (a.eq_ignore_ascii_case("default") && b.eq_ignore_ascii_case("supl"))
        || (a.eq_ignore_ascii_case("supl") && b.eq_ignore_ascii_case("default"))
}

/// Check all rows with the requested name and home network. Only anonymous
/// default + SUPL dual-stack rows with an exact attribute whitelist qualify.
pub fn initial_from_catalogue<'a>(home: &str, name: &'a str, catalogue: &[u8]) -> Option<&'a str> {
    const ALLOWED: &[&str] = &[
        "carrier",
        "apn",
        "mcc",
        "mnc",
        "type",
        "protocol",
        "carrier_enabled",
    ];
    if !valid_apn(name) {
        return None;
    }
    let mut found = false;
    scan(home, catalogue, |node| {
        if node.attr("apn").unwrap_or_default().to_lowercase() != name {
            return true;
        }
        // The whitelist excludes all authentication and service qualifiers,
        // including empty and namespace-qualified extra attributes.
        if !default_and_supl(node.attr("type").unwrap_or_default())
            || node.attribute_count()
                != ALLOWED
                    .iter()
                    .filter(|key| node.attr(key).is_some())
                    .count()
            || !matches!(internet_row(node), Internet::Usable { kind: IPV4V6, .. })
        {
            return false;
        }
        found = true;
        true
    })?;
    found.then_some(name)
}
