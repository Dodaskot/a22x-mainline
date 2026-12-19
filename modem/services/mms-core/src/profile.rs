use crate::Unavailable::{self, *};
use ims_reginfo::xml::{parse, Element, Event};
use std::borrow::Cow;
use std::net::{IpAddr, Ipv6Addr};

pub const MAX_DATABASE_SIZE: usize = 16 << 20;

/// The owner reports a missing database separately from a read failure. It
/// should read at most MAX_DATABASE_SIZE + 1 bytes for each local source.
#[derive(Clone, Copy, Default)]
pub enum Database<'a> {
    #[default]
    Missing,
    Unreadable,
    Bytes(&'a [u8]),
}

impl<'a> Database<'a> {
    fn xml(self) -> Result<Option<&'a str>, Unavailable> {
        match self {
            Self::Missing => Ok(None),
            Self::Unreadable => Err(UnreadableDatabase),
            Self::Bytes(data) if data.len() > MAX_DATABASE_SIZE => Err(DatabaseSize),
            Self::Bytes(data) => std::str::from_utf8(data)
                .map(Some)
                .map_err(|_| MalformedDatabase),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Protocol {
    Unspecified,
    Ip,
    Ipv6,
    Ipv4v6,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unspecified => "unspecified",
            Self::Ip => "IP",
            Self::Ipv6 => "IPV6",
            Self::Ipv4v6 => "IPV4V6",
        }
    }
}

#[derive(PartialEq, Eq)]
pub struct Profile {
    pub home: String,
    pub apn: String,
    pub mmsc: String,
    pub proxy: String,
    pub protocol: Protocol,
    pub combined: bool,
}

impl Profile {
    pub fn settings(&self) -> [(&'static str, &str); 3] {
        [
            ("MMS_APN", &self.apn),
            ("CarrierMMSC", &self.mmsc),
            (
                "CarrierMMSProxy",
                if self.proxy.is_empty() {
                    "NULL"
                } else {
                    &self.proxy
                },
            ),
        ]
    }
}

pub(super) fn usable_address(addr: IpAddr) -> bool {
    !addr.is_unspecified() && !addr.is_multicast() && !addr.is_loopback()
}

fn dotted_numeric(value: &str) -> bool {
    value.bytes().all(|c| c.is_ascii_digit() || c == b'.')
}

fn hostname(value: &str) -> bool {
    if value.is_empty() || value.len() > 253 {
        return false;
    }
    if let Ok(ip) = value.parse::<IpAddr>() {
        let ip = ip.to_canonical();
        return usable_address(ip)
            && match ip {
                IpAddr::V4(addr) => !addr.is_link_local(),
                IpAddr::V6(addr) => !addr.is_unicast_link_local(),
            };
    }
    !dotted_numeric(value)
        && !value
            .rsplit('.')
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("localhost"))
        && value.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

fn endpoint(value: &str, proxy: bool) -> Result<(), Unavailable> {
    if value.is_empty()
        || value.len() > 2048
        || value.contains('\\')
        || !value.bytes().all(|c| c.is_ascii_graphic())
    {
        return Err(BadEndpoint);
    }
    let (scheme, address) = if proxy {
        ("", value)
    } else if let Some(address) = value.strip_prefix("//") {
        ("", address)
    } else {
        value.split_once("://").ok_or(BadEndpoint)?
    };
    let (address, fragment) = address.split_once('#').unwrap_or((address, ""));
    let (address, query) = address.split_once('?').unwrap_or((address, ""));
    let host_port = address.split('/').next().ok_or(BadEndpoint)?;
    if host_port.contains('@') || !fragment.is_empty() {
        return Err(BadEndpoint);
    }
    let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or(BadEndpoint)?;
        if host.parse::<Ipv6Addr>().is_err() {
            return Err(BadEndpoint);
        }
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').ok_or(BadEndpoint)?)
        };
        (host, port)
    } else if let Some((host, port)) = host_port.split_once(':') {
        (host, Some(port))
    } else {
        (host_port, None)
    };
    if !hostname(host)
        || port.is_some_and(|s| {
            !s.bytes().all(|b| b.is_ascii_digit()) || s.parse::<u16>().unwrap_or(0) == 0
        })
    {
        return Err(BadEndpoint);
    }
    if proxy {
        if host_port.len() != address.len() || !query.is_empty() {
            return Err(BadProxy);
        }
    } else if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || host.eq_ignore_ascii_case("mms.invalid")
    {
        return Err(BadMmsc);
    }
    Ok(())
}

fn entry(
    home: &str,
    apn: &str,
    mmsc: &str,
    proxy: &str,
    protocol: &str,
    combined: bool,
) -> Result<Profile, Unavailable> {
    if apn.len() > 99 || !hostname(apn) || apn.contains(':') || dotted_numeric(apn) {
        return Err(BadApn);
    }
    let protocol = match protocol {
        "" => Protocol::Unspecified,
        "IP" => Protocol::Ip,
        "IPV6" => Protocol::Ipv6,
        "IPV4V6" => Protocol::Ipv4v6,
        _ => return Err(UnknownProtocol),
    };
    endpoint(mmsc, false)?;
    if !proxy.is_empty() {
        endpoint(proxy, true)?;
    }
    Ok(Profile {
        home: home.into(),
        apn: apn.into(),
        mmsc: mmsc.into(),
        proxy: proxy.into(),
        protocol,
        combined,
    })
}

/// Keep one distinct candidate, remembering further conflicts without
/// allocating a set of profiles or retaining any authentication material.
#[derive(Default)]
struct Choices {
    candidate: Option<Profile>,
    ambiguous: bool,
    rejected: Option<Unavailable>,
}

impl Choices {
    fn add(&mut self, choice: Result<Option<Profile>, Unavailable>) {
        match choice {
            Ok(Some(profile)) => {
                if let Some(first) = &self.candidate {
                    self.ambiguous |= *first != profile;
                } else {
                    self.candidate = Some(profile);
                }
            }
            Err(reason) => {
                self.rejected.get_or_insert(reason);
            }
            Ok(None) => {}
        }
    }

    fn result(self) -> Result<Option<Profile>, Unavailable> {
        if let Some(reason) = self.rejected {
            return Err(reason);
        }
        if self.ambiguous {
            return Err(AmbiguousProfile);
        }
        Ok(self.candidate)
    }
}

fn matches_home(node: &Element<'_>, home: &str) -> bool {
    node.attr("mcc") == Some(&home[..3]) && node.attr("mnc") == Some(&home[3..])
}

fn android_candidate(
    home: &str,
    row: &Element<'_>,
    roaming: bool,
) -> Result<Option<Profile>, Unavailable> {
    if !matches_home(row, home) {
        return Ok(None);
    }
    let field = |key| row.attr(key).unwrap_or_default();
    let uses = |wanted: &str| {
        field("type")
            .split(',')
            .any(|role| role.trim().eq_ignore_ascii_case(wanted))
    };
    let enabled = row.attr("carrier_enabled").unwrap_or("true");
    if !uses("mms") || enabled == "0" || enabled.eq_ignore_ascii_case("false") {
        return Ok(None);
    }
    if enabled != "1" && !enabled.eq_ignore_ascii_case("true") {
        return Err(UnknownAvailability);
    }
    if ["ims", "emergency", "*"].into_iter().any(uses) {
        return Err(MixedRole);
    }
    if [
        "mvno_type",
        "mvno_match_data",
        "carrier_id",
        "network_type_bitmask",
        "bearer_bitmask",
        "bearer",
    ]
    .iter()
    .any(|key| !field(key).is_empty())
    {
        return Err(UnresolvedQualifier);
    }
    if !field("user").is_empty()
        || !field("password").is_empty()
        || !matches!(row.attr("authtype"), None | Some("-1" | "0"))
    {
        return Err(AuthenticationRequired);
    }
    let mut proxy = Cow::Borrowed(field("mmsproxy"));
    let port = field("mmsport");
    if !port.is_empty() {
        if proxy.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BadProxy);
        }
        if proxy.contains(':') && !proxy.starts_with('[') {
            if !hostname(&proxy) {
                return Err(BadProxy);
            }
            proxy = Cow::Owned(format!("[{proxy}]:{port}"));
        } else {
            proxy = Cow::Owned(format!("{proxy}:{port}"));
        }
    }
    let protocol = field(if roaming {
        "roaming_protocol"
    } else {
        "protocol"
    });
    entry(
        home,
        field("apn"),
        field("mmsc"),
        &proxy,
        &protocol.to_ascii_uppercase(),
        uses("default"),
    )
    .map(Some)
}

fn android(home: &str, text: &str, roaming: bool) -> Result<Option<Profile>, Unavailable> {
    let mut choices = Choices::default();
    parse(text, |event| {
        if let Event::Start(node) = event {
            if node.namespace.is_none() && node.name == "apn" {
                choices.add(android_candidate(home, &node, roaming));
            }
        }
    })
    .map_err(|_| MalformedDatabase)?;
    choices.result()
}

#[derive(Default)]
enum Capture {
    #[default]
    None,
    Mmsc,
    Proxy,
    Authentication,
}

#[derive(Default)]
struct Row {
    apn: String,
    uses: usize,
    combined: Option<bool>,
    auth: bool,
    mmscs: usize,
    proxies: usize,
    mmsc: String,
    proxy: String,
    capture: Capture,
}

impl Row {
    fn child(&mut self, element: &Element<'_>) {
        self.capture = match element.name {
            "usage" => {
                self.uses += 1;
                if self.uses == 1 {
                    self.combined = match element.attr("type") {
                        Some("mms") => Some(false),
                        Some("mms-internet-hipri" | "mms-internet-hipri-fota") => Some(true),
                        _ => None,
                    };
                }
                Capture::None
            }
            "mmsc" => {
                self.mmscs += 1;
                Capture::Mmsc
            }
            "mmsproxy" => {
                self.proxies += 1;
                Capture::Proxy
            }
            "authentication" => {
                self.auth = true;
                Capture::None
            }
            "username" | "password" => Capture::Authentication,
            _ => Capture::None,
        };
    }

    fn text(&mut self, value: &str) {
        match self.capture {
            Capture::Authentication => self.auth |= !value.is_empty(),
            Capture::Mmsc if self.mmscs == 1 => self.mmsc.push_str(value),
            Capture::Proxy if self.proxies == 1 => self.proxy.push_str(value),
            _ => {}
        }
    }

    fn candidate(self, home: &str) -> Result<Option<Profile>, Unavailable> {
        let Some(combined) = self.combined else {
            return Ok(None);
        };
        if self.auth {
            return Err(AuthenticationRequired);
        }
        if self.mmsc.is_empty() {
            return Err(MissingMmsc);
        }
        if self.mmscs != 1 || self.proxies > 1 || self.uses != 1 {
            return Err(AmbiguousSettings);
        }
        entry(home, &self.apn, &self.mmsc, &self.proxy, "", combined).map(Some)
    }
}

#[derive(Default)]
struct Gsm {
    depth: usize,
    matches: bool,
    row: Option<Row>,
    choices: Choices,
}

// The MBPI format declares an external DTD. Recognise only its literal,
// inert preamble. Never fetch, expand or interpret a DTD or entity.
fn mbpi_document(text: &str) -> Cow<'_, str> {
    let mut rest = text.strip_prefix('\u{feff}').unwrap_or(text);
    loop {
        rest = rest.trim_start_matches([' ', '\n', '\r', '\t']);
        if let Some((_, tail)) = rest.strip_prefix("<?").and_then(|s| s.split_once("?>")) {
            rest = tail;
        } else if let Some((_, tail)) = rest.strip_prefix("<!--").and_then(|s| s.split_once("-->"))
        {
            rest = tail;
        } else {
            break;
        }
    }
    if let Some((declaration, tail)) = rest.split_once('>') {
        let mut words = declaration
            .split([' ', '\t', '\r', '\n'])
            .filter(|s| !s.is_empty());
        if words.next() == Some("<!DOCTYPE")
            && words.next() == Some("serviceproviders")
            && words.next() == Some("SYSTEM")
            && matches!(
                words.next(),
                Some(
                    r#""serviceproviders.2.dtd""#
                        | "'serviceproviders.2.dtd'"
                        | r#""serviceproviders.dtd""#
                        | "'serviceproviders.dtd'"
                )
            )
            && words.next().is_none()
        {
            // Preserve a markup boundary, so an XML declaration cannot
            // become valid by moving to the beginning of the document.
            let prefix = &text[..text.len() - rest.len()];
            return Cow::Owned([prefix, "<!---->", tail].concat());
        }
    }
    Cow::Borrowed(text)
}

fn providers(home: &str, text: &str) -> Result<Option<Profile>, Unavailable> {
    let mut choices = Choices::default();
    let mut groups = Vec::<Gsm>::new();
    parse(&mbpi_document(text), |event| {
        match event {
            Event::Start(node) => {
                if let Some(gsm) = groups.last_mut() {
                    if let Some(row) = &mut gsm.row {
                        row.capture = Capture::None;
                        if node.namespace.is_none() && node.depth == gsm.depth + 2 {
                            row.child(&node);
                        }
                    } else if node.namespace.is_none() && node.depth == gsm.depth + 1 {
                        match node.name {
                            "network-id" => gsm.matches |= matches_home(&node, home),
                            "apn" => {
                                gsm.row = Some(Row {
                                    apn: node.attr("value").unwrap_or_default().into(),
                                    ..Row::default()
                                })
                            }
                            _ => {}
                        }
                    }
                }
                if node.namespace.is_none() && node.name == "gsm" {
                    groups.push(Gsm {
                        depth: node.depth,
                        ..Gsm::default()
                    });
                }
            }
            Event::Text(value) => {
                if let Some(row) = groups.last_mut().and_then(|g| g.row.as_mut()) {
                    row.text(value);
                }
            }
            Event::End { depth } => {
                let Some(gsm) = groups.last_mut() else { return };
                if depth == gsm.depth {
                    // A network-id may follow its APNs. Ignore even invalid
                    // profiles belonging to a different home network.
                    if let Some(group) = groups.pop().filter(|g| g.matches) {
                        choices.ambiguous |= group.choices.ambiguous;
                        if let Some(reason) = group.choices.rejected {
                            choices.add(Err(reason));
                        }
                        choices.add(Ok(group.choices.candidate));
                    }
                } else if depth == gsm.depth + 1 {
                    if let Some(row) = gsm.row.take() {
                        gsm.choices.add(row.candidate(home));
                    }
                } else if let Some(row) = &mut gsm.row {
                    row.capture = Capture::None;
                }
            }
        }
    })
    .map_err(|_| MalformedDatabase)?;
    choices.result()
}

/// Select by SIM home, never by the visited network. Android is consulted
/// only if MBPI has no matching MMS profile. Invalid entries fail closed.
pub fn select_profile(
    home: &str,
    mbpi: Database<'_>,
    apns: Database<'_>,
    roaming: bool,
) -> Result<Profile, Unavailable> {
    if !(5..=6).contains(&home.len()) || !home.bytes().all(|b| b.is_ascii_digit()) {
        return Err(MissingHome);
    }
    if let Some(xml) = mbpi.xml()? {
        if let Some(selected) = providers(home, xml)? {
            return Ok(selected);
        }
    }
    if let Some(xml) = apns.xml()? {
        if let Some(selected) = android(home, xml, roaming)? {
            return Ok(selected);
        }
    }
    Err(NoProfile)
}
