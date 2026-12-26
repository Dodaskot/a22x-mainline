use crate::sip::{digits, head, headers_with_compact, unfold, MAX_HEADER};
use crate::Error;
use std::net::Ipv6Addr;

/// Feature tag of SMS over IMS (TS 23.204, RFC 3840 form without a value).
pub const SMSIP: &str = "+g.3gpp.smsip";
pub const MMTEL_ICSI: &str = "urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel";

/// Values permitted in diagnostics. Neither the local nor peer URI is returned.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Echo {
    NotSent,
    Ambiguous,
    Absent,
    Matched,
    Different,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AudioEcho {
    NotSent,
    Ambiguous,
    Absent,
    Parameter,
    Bare,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeerKind {
    None,
    Multiple,
    Format,
    Port,
    Different,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RelativeTtl {
    Unknown,
    Zero,
    Shorter,
    Equal,
    Longer,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Grant {
    pub lifetime: u32,
    pub local_count: usize,
    pub other_count: usize,
    pub peer: PeerKind,
    pub peer_ttl: RelativeTtl,
    pub same_user: Option<bool>,
    pub audio: AudioEcho,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Endpoint<'a> {
    pub user: &'a str,
    pub address: Ipv6Addr,
    pub port: u16,
}

fn sip(uri: &str) -> Option<&str> {
    uri.get(..4)?
        .eq_ignore_ascii_case("sip:")
        .then(|| &uri[4..])
}

fn endpoint(uri: &str) -> Option<Endpoint<'_>> {
    let (user, rest) = sip(uri)?.split_once('@')?;
    let (address, port) = rest.rsplit_once(':')?;
    if user.is_empty()
        || user.contains(['@', ';', '?', '<', '>', '"', ','])
        || user.chars().any(|c| c.is_whitespace() || c.is_control())
        || !digits(port)
    {
        return None;
    }
    let port = port.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(Endpoint {
        user,
        address: crate::address::from_host(address)?,
        port,
    })
}

pub(crate) fn local_endpoint(contact: &str) -> Result<Endpoint<'_>, Error> {
    if contact.len() > MAX_HEADER || !contact.starts_with('<') {
        return Err(Error::InvalidContact);
    }
    let mut list = items(contact, b',');
    let item = list.next().ok_or(Error::InvalidContact)??;
    if list.next().is_some() {
        return Err(Error::Ambiguous);
    }
    endpoint(contact_item(item)?.uri).ok_or(Error::InvalidContact)
}

fn named_peer(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return false;
    };
    let Some((user, host)) = rest.split_once('@') else {
        return false;
    };
    let (name, port) = host
        .split_once(':')
        .map_or((host, None), |(n, p)| (n, Some(p)));
    (scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips"))
        && !user.is_empty()
        && !user.contains(['@', '<', '>', ','])
        && !user.chars().any(|c| c.is_whitespace() || c.is_control())
        && !name.is_empty()
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        && port.is_none_or(|p| digits(p) && p.len() <= 5 && p.parse::<u16>().is_ok_and(|p| p > 0))
}

/// Split outside quoted strings and angle brackets only. Quotes, escapes,
/// display labels and URI parameters must not synthesize another binding.
pub(crate) fn items(mut s: &str, sep: u8) -> impl Iterator<Item = Result<&str, Error>> {
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        let (mut quote, mut escape, mut angle) = (false, false, false);
        for (i, c) in s.bytes().enumerate() {
            if escape {
                escape = false;
            } else if quote && c == b'\\' {
                escape = true;
            } else if c == b'"' {
                quote = !quote;
            } else if !quote {
                match c {
                    b'<' if !angle => angle = true,
                    b'>' if angle => angle = false,
                    b'<' | b'>' | 0 | b'\r' | b'\n' => {
                        done = true;
                        return Some(Err(Error::InvalidHeader));
                    }
                    c if c == sep && !angle => {
                        let item = &s[..i];
                        s = &s[i + 1..];
                        return Some(Ok(item));
                    }
                    _ => {}
                }
            }
        }
        done = true;
        Some(if quote || escape || angle {
            Err(Error::InvalidHeader)
        } else {
            Ok(s)
        })
    })
}

fn after_label(s: &str) -> Option<&str> {
    let s = s.trim_start();
    if let Some(quoted) = s.strip_prefix('"') {
        let mut escape = false;
        for (i, c) in quoted.bytes().enumerate() {
            if escape {
                escape = false;
            } else if c == b'\\' {
                escape = true;
            } else if c == b'"' {
                return Some(quoted[i + 1..].trim_start());
            }
        }
        None
    } else {
        Some(s)
    }
}

/// Keep folded values borrowed when the URI itself is contiguous.
fn associated_field(response: &str, only: bool) -> Option<&str> {
    let h = head(response);
    if h.len() > MAX_HEADER || h.contains('\0') {
        return None;
    }
    if only && headers_with_compact(h, "P-Associated-URI").nth(1).is_some() {
        return None;
    }
    let mut field = None;
    let mut at = 0;
    for line in h.split("\r\n") {
        if !line.starts_with([' ', '\t']) {
            if let Some(start) = field {
                return Some(&h[start..at - 2]);
            }
            if let Some((key, _)) = line.split_once(':') {
                if key.trim_end().eq_ignore_ascii_case("P-Associated-URI") {
                    // Subscription can use a padded header. Revoking the
                    // whole registration requires the literal field name
                    // recognized by the service, with no second spelling.
                    if only && !key.eq_ignore_ascii_case("P-Associated-URI") {
                        return None;
                    }
                    field = Some(at + key.len() + 1);
                }
            }
        }
        at += line.len() + 2;
    }
    field.map(|start| &h[start..])
}

fn aor(response: &str, only: bool) -> Option<&str> {
    let value = associated_field(response, only)?.trim_start();
    let rest = after_label(value)?;
    let (label, rest) = rest.split_once('<')?;
    if label.contains(['"', ',', '>']) || (value.starts_with('"') && !label.trim().is_empty()) {
        return None;
    }
    let (uri, tail) = rest.split_once('>')?;
    if sip(uri)?.is_empty()
        || uri.contains(['<', '>', ','])
        || uri.bytes().any(|b| b <= b' ' || b == 127)
        || (only && !tail.trim().is_empty())
    {
        return None;
    }
    Some(uri)
}

/// Default public SIP identity for reg-event, never a later list item.
pub fn registration_aor(response: &str) -> Option<&str> {
    aor(response, false)
}

/// The worker can tear down a single binding only with a unique public identity.
pub fn sole_registration_aor(response: &str) -> Option<&str> {
    aor(response, true)
}

#[derive(Clone, Copy)]
struct Contact<'a> {
    uri: &'a str,
    params: &'a str,
}

fn contact_item(item: &str) -> Result<Contact<'_>, Error> {
    let item = after_label(item).ok_or(Error::InvalidHeader)?;
    let (uri, params) = if sip(item).is_some()
        || item
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("sips:"))
    {
        item.split_once(';').unwrap_or((item, ""))
    } else if let Some((label, tail)) = item.split_once('<') {
        if label.contains(['@', '>', ';', '"'])
            || label.split_ascii_whitespace().any(|s| sip(s).is_some())
        {
            return Err(Error::Ambiguous);
        }
        let (uri, params) = tail.split_once('>').ok_or(Error::InvalidContact)?;
        let params = params.trim();
        if !params.is_empty() && !params.starts_with(';') {
            return Err(Error::Ambiguous);
        }
        (uri, params)
    } else {
        item.split_once(';').unwrap_or((item, ""))
    };
    let uri = uri.trim();
    if uri.is_empty() || uri.contains(['<', '>', '"']) || uri.chars().any(char::is_whitespace) {
        return Err(Error::InvalidContact);
    }
    // A second unquoted name-addr inside parameters is a missing comma.
    for p in items(params, b';') {
        let p = p?;
        let (key, value) = p.split_once('=').unwrap_or((p, ""));
        if value.trim_start().starts_with('"') && !after_label(value).is_some_and(str::is_empty) {
            return Err(Error::Ambiguous);
        }
        if key.contains(['<', '>', '@'])
            || (!value.trim_start().starts_with('"')
                && (value.contains(['<', '>'])
                    || value.split_ascii_whitespace().any(|s| sip(s).is_some())))
        {
            return Err(Error::Ambiguous);
        }
    }
    Ok(Contact { uri, params })
}

fn contacts(h: &str) -> impl Iterator<Item = Result<Contact<'_>, Error>> {
    headers_with_compact(h, "Contact")
        .flat_map(|field| items(field, b','))
        .map(|part| part.and_then(contact_item))
}

fn parameter<'a>(params: &'a str, key: &str) -> Result<Option<Option<&'a str>>, Error> {
    let mut found = None;
    for part in items(params, b';') {
        let part = part?;
        let (name, value) = part
            .split_once('=')
            .map_or((part, None), |(n, v)| (n, Some(v.trim())));
        if name.trim().eq_ignore_ascii_case(key) {
            if found.is_some() {
                return Err(Error::Ambiguous);
            }
            found = Some(value);
        }
    }
    Ok(found)
}

fn seconds(value: &str) -> Result<u32, Error> {
    if !digits(value) || value.len() > 10 {
        return Err(Error::InvalidExpiry);
    }
    value.parse().map_err(|_| Error::InvalidExpiry)
}

fn peer_profile(
    own: Endpoint<'_>,
    count: usize,
    peer: Option<(Endpoint<'_>, &str)>,
    grant: u32,
) -> (PeerKind, RelativeTtl, Option<bool>) {
    let kind = match count {
        0 => PeerKind::None,
        1 => PeerKind::Format,
        _ => PeerKind::Multiple,
    };
    if let (1, Some((ep, params))) = (count, peer) {
        let same = ep.user == own.user;
        let kind = if same && ep.address == own.address {
            PeerKind::Port
        } else {
            PeerKind::Different
        };
        let duration = parameter(params, "expires")
            .ok()
            .flatten()
            .flatten()
            .and_then(|v| seconds(v).ok());
        let ttl = match duration {
            None => RelativeTtl::Unknown,
            Some(0) => RelativeTtl::Zero,
            Some(v) if v < grant => RelativeTtl::Shorter,
            Some(v) if v > grant => RelativeTtl::Longer,
            _ => RelativeTtl::Equal,
        };
        return (kind, ttl, Some(same));
    }
    (kind, RelativeTtl::Unknown, None)
}

/// Resolve the numeric local endpoint, never a peer or a rewritten URI.
/// Withdrawal requires a complete response with no unresolved binding.
pub fn binding_grant(response: &str, contact: &str, requested: u32) -> Result<Grant, Error> {
    binding_grant_observed(response, contact, requested, |_, _| {})
}

/// Report only the local and other entry counts, after parsing all fields
/// and before checking for an expired, missing or still-active binding.
/// Observing counts alone is never confirmation of a grant or withdrawal.
pub fn binding_grant_observed(
    response: &str,
    contact: &str,
    requested: u32,
    observe: impl FnOnce(usize, usize),
) -> Result<Grant, Error> {
    if head(response).len() > MAX_HEADER || contact.len() > MAX_HEADER {
        return Err(Error::TooLarge);
    }
    let own = local_endpoint(contact)?;
    let h = if requested == 0 {
        crate::withdrawal_head(response)?
    } else {
        unfold(head(response))
    };
    if h.contains('\0') {
        return Err(Error::InvalidHeader);
    }
    if requested == 0 {
        // A malformed line could conceal a Contact. Never interpret that as
        // proof of removal, even when no correctly spelled Contact remains.
        for line in h.split("\r\n").skip(1) {
            let (name, value) = line.split_once(':').ok_or(Error::InvalidHeader)?;
            if !crate::sip::token(name.trim_end_matches([' ', '\t']))
                || value.contains(['\r', '\n'])
            {
                return Err(Error::InvalidHeader);
            }
        }
    }
    let mut defaults = headers_with_compact(&h, "Expires");
    let default = defaults.next();
    if defaults.next().is_some() {
        return Err(Error::Ambiguous);
    }
    let (mut local, mut others, mut lifetime, mut audio, mut peer) =
        (0, 0, u32::MAX, AudioEcho::NotSent, None);
    let offered = contact
        .split_once('>')
        .is_some_and(|(_, p)| p.split(';').any(|p| p == "audio"));
    let mut still_active = false;
    for entry in contacts(&h) {
        let Contact { uri, params } = entry?;
        let base = uri.split([';', '?']).next().ok_or(Error::InvalidContact)?;
        let parsed = endpoint(base);
        if parsed != Some(own) {
            if requested == 0 && parsed.is_none() && !named_peer(base) {
                return Err(Error::InvalidContact);
            }
            others += 1;
            peer = parsed.map(|p| (p, params));
            continue;
        }
        if base != uri {
            return Err(Error::Ambiguous);
        }
        let expires = parameter(params, "expires")?
            .unwrap_or(default)
            .ok_or(Error::InvalidExpiry)?;
        let duration = seconds(expires)?;
        still_active |= requested == 0 && duration != 0;
        lifetime = lifetime.min(duration);
        local += 1;
        if offered {
            audio = match (local, parameter(params, "audio")) {
                (1, Ok(Some(None))) => AudioEcho::Bare,
                (1, Ok(Some(Some(_)))) => AudioEcho::Parameter,
                (1, Ok(None)) => AudioEcho::Absent,
                _ => AudioEcho::Ambiguous,
            };
        }
    }
    observe(local, others);
    if still_active {
        return Err(Error::BindingActive);
    }
    if requested == 0 {
        lifetime = 0;
    } else if local == 0 || lifetime == 0 {
        return Err(Error::BindingMissing);
    }
    let (peer, peer_ttl, same_user) = peer_profile(own, others, peer, lifetime);
    Ok(Grant {
        lifetime,
        local_count: local,
        other_count: others,
        peer,
        peer_ttl,
        same_user,
        audio,
    })
}

pub fn binding_lifetime(response: &str, contact: &str, requested: u32) -> Result<u32, Error> {
    Ok(binding_grant(response, contact, requested)?.lifetime)
}

fn feature_echo(response: &str, contact: &str, name: &str, wanted: &str) -> Echo {
    let Ok(own) = local_endpoint(contact) else {
        return Echo::Ambiguous;
    };
    if head(response).len() > MAX_HEADER {
        return Echo::Ambiguous;
    }
    let h = unfold(head(response));
    let mut result = None;
    for item in contacts(&h) {
        let Ok(item) = item else {
            return Echo::Ambiguous;
        };
        if endpoint(item.uri) != Some(own) {
            continue;
        }
        if result.is_some() {
            return Echo::Ambiguous;
        }
        result = Some(match parameter(item.params, name) {
            Ok(None) => Echo::Absent,
            Ok(Some(Some(value))) if value == wanted => Echo::Matched,
            Ok(Some(_)) => Echo::Different,
            Err(_) => Echo::Ambiguous,
        });
    }
    result.unwrap_or(Echo::Ambiguous)
}

pub fn mmtel_echo(response: &str, contact: &str) -> Echo {
    feature_echo(
        response,
        contact,
        "+g.3gpp.icsi-ref",
        "\"urn%3Aurn-7%3A3gpp-service.ims.icsi.mmtel\"",
    )
}

/// Whether the registrar kept the tag of SMS over IMS on our own binding.
/// It has no value, so only the bare parameter counts.
pub fn smsip_echo(response: &str, contact: &str) -> bool {
    let Ok(own) = local_endpoint(contact) else {
        return false;
    };
    if head(response).len() > MAX_HEADER {
        return false;
    }
    let h = unfold(head(response));
    let mut found = None;
    for item in contacts(&h) {
        let Ok(item) = item else { return false };
        if endpoint(item.uri) == Some(own) {
            // Two entries for one endpoint are no clear answer.
            if found.is_some() {
                return false;
            }
            found = Some(parameter(item.params, SMSIP) == Ok(Some(None)));
        }
    }
    found == Some(true)
}

/// Optional local device feature, never part of a dialog or subscription Contact.
pub fn instance_parameter(value: &str) -> Result<String, Error> {
    if value.len() != 14 || !digits(value) || value.starts_with("00000000") {
        return Err(Error::InvalidContext);
    }
    Ok(format!(
        ";+sip.instance=\"<urn:gsma:imei:{}-{}-0>\"",
        &value[..8],
        &value[8..]
    ))
}

pub fn instance_echo(response: &str, contact: &str, value: Option<&str>) -> Result<Echo, Error> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(Echo::NotSent);
    };
    let parameter = instance_parameter(value)?;
    let (_, wanted) = parameter.split_once('=').ok_or(Error::InvalidContext)?;
    Ok(feature_echo(response, contact, "+sip.instance", wanted))
}
