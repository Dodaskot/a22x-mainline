// SPDX-License-Identifier: GPL-2.0-or-later
//! The kinds of value a table can hold. Each has exactly one spelling, so
//! that two tables with the same content are the same bytes.

pub trait Value: Sized {
    fn read(text: &str) -> Option<Self>;
    fn show(&self) -> String;
}

impl Value for bool {
    fn read(text: &str) -> Option<Self> {
        match text {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        }
    }
    fn show(&self) -> String {
        if *self { "on" } else { "off" }.into()
    }
}

/// A decimal number between two bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Number<const LOW: u32, const HIGH: u32>(u32);

impl<const LOW: u32, const HIGH: u32> Number<LOW, HIGH> {
    pub(crate) const fn new(value: u32) -> Self {
        assert!(LOW <= value && value <= HIGH);
        Self(value)
    }
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl<const LOW: u32, const HIGH: u32> Value for Number<LOW, HIGH> {
    fn read(text: &str) -> Option<Self> {
        let value: u32 = text.parse().ok()?;
        ((LOW..=HIGH).contains(&value) && value.to_string() == text).then_some(Self(value))
    }
    fn show(&self) -> String {
        self.0.to_string()
    }
}

macro_rules! choice {
    ($(#[$meta:meta])* $name:ident { $($item:ident = $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($item),+ }
        impl Value for $name {
            fn read(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$item),)+ _ => None }
            }
            fn show(&self) -> String {
                match self { $(Self::$item => $text),+ }.into()
            }
        }
    };
}

choice!(
    /// Who refreshes the session timer when the offer names someone.
    Refresher { Unnamed = "none", Caller = "uac", Called = "uas" });
choice!(Refresh { Invite = "invite", Update = "update" });
choice!(
    /// IP versions of the IMS bearer. `Any` is an operator without a wish.
    Ip { Any = "any", V4 = "4", V6 = "6", Both = "46" });
choice!(
    /// The ID type of an access point name: ID_FQDN is the standard, and
    /// ID_KEY_ID is what some clients send.
    ApnType { Host = "fqdn", Opaque = "keyid" });
choice!(
    /// How an ePDG proves itself, at least.
    Proof { Certificate = "certificate", Eap = "eap" });
choice!(
/// A MODP group by its number in IKE.
Exchange {
    Bits1024 = "2", Bits1536 = "5", Bits2048 = "14", Bits3072 = "15", Bits4096 = "16",
});
choice!(Aka { V1 = "akav1", V2 = "akav2", Digest = "md5", Nothing = "none" });
choice!(
    /// The public identity which names the subscriber in calls: the first of
    /// the registrar's list, or the first of a kind.
    Naming { First = "first", Tel = "tel", Sip = "sip" });
choice!(Transport { Auto = "auto", Udp = "udp", Tcp = "tcp" });
choice!(
    /// What a 403 to REGISTER means for the next attempt.
    Forbidden { Stop = "stop", NextProxy = "next", SameProxy = "same" });
choice!(Integrity { Md5 = "md5", Sha1 = "sha1" });
choice!(Cipher { Null = "null", Aes = "aes", Des = "3des" });
choice!(
/// Octet aligned variants carry `-oa`.
Codec {
    Evs = "evs", WideOctet = "amrwb-oa", Wide = "amrwb", NarrowOctet = "amr-oa",
    Narrow = "amr", WideTones = "dtmf-wb", NarrowTones = "dtmf",
});
choice!(
    /// The dialog in which conference events are asked for, if at all.
    Watch { Never = "never", Inside = "inside", Outside = "outside" });
choice!(
    /// The URI which REFER names.
    ReferUri { Sip = "sip", SipOrTel = "sip-tel" });

/// A preference order without repetition; never empty.
impl<T: Value + PartialEq> Value for Vec<T> {
    fn read(text: &str) -> Option<Self> {
        let mut out = Vec::new();
        for word in text.split(',') {
            let item = T::read(word)?;
            if out.contains(&item) {
                return None;
            }
            out.push(item);
        }
        Some(out)
    }
    fn show(&self) -> String {
        self.iter().map(T::show).collect::<Vec<_>>().join(",")
    }
}

/// A mode set of AMR or AMR-WB, one bit for each mode. Empty: no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes(pub u16);

impl Value for Modes {
    fn read(text: &str) -> Option<Self> {
        if text == "all" {
            return Some(Self(0));
        }
        let (mut mask, mut next) = (0, 0);
        for word in text.split(',') {
            let mode = Number::<0, 8>::read(word)?.get();
            if mode < next {
                return None;
            }
            next = mode + 1;
            mask |= 1 << mode;
        }
        Some(Self(mask))
    }
    fn show(&self) -> String {
        if self.0 == 0 {
            return "all".into();
        }
        (0..9)
            .filter(|m| self.0 >> m & 1 == 1)
            .map(|m| m.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Final SIP answers 300 to 699, as ascending, separate ranges.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Codes(Vec<(u16, u16)>);

impl Codes {
    pub fn contains(&self, code: u16) -> bool {
        self.0.iter().any(|(a, b)| (*a..=*b).contains(&code))
    }
}

impl Value for Codes {
    fn read(text: &str) -> Option<Self> {
        if text == "none" {
            return Some(Self::default());
        }
        let mut out: Vec<(u16, u16)> = Vec::new();
        for word in text.split(',') {
            let one = |t: &str| Number::<300, 699>::read(t).map(|n| n.get() as u16);
            let range = match word.split_once('-') {
                Some((a, b)) => (one(a)?, one(b)?),
                None => (one(word)?, one(word)?),
            };
            // Neighbouring ranges have to be written as one.
            let apart = out.last().is_none_or(|last| range.0 > last.1 + 1);
            if !apart || range.0 > range.1 || (word.contains('-') && range.0 == range.1) {
                return None;
            }
            out.push(range);
        }
        Some(Self(out))
    }
    fn show(&self) -> String {
        if self.0.is_empty() {
            return "none".into();
        }
        self.0
            .iter()
            .map(|(a, b)| {
                if a == b {
                    a.to_string()
                } else {
                    format!("{a}-{b}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// A host name of the operator, or the one made from the home network code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Domain(Option<Box<str>>);

fn host(text: &str) -> bool {
    (1..=100).contains(&text.len())
        && text.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The home domain of TS 23.003 13.2, whose MNC always has three digits.
/// `width` 0 leaves the MNC as it is, for the few operators which do so.
fn standard(home: &str, width: usize) -> Option<String> {
    let digits = matches!(home.len(), 5 | 6) && home.bytes().all(|b| b.is_ascii_digit());
    digits.then(|| {
        let (mcc, mnc) = home.split_at(3);
        format!("ims.mnc{mnc:0>width$}.mcc{mcc}.3gppnetwork.org")
    })
}

impl Domain {
    /// The host name of the operator, if it does not use the standard one.
    pub fn own(&self) -> Option<&str> {
        self.0.as_deref()
    }

    /// None for anything but a network code of five or six digits.
    pub fn of(&self, home: &str) -> Option<String> {
        let standard = standard(home, 3)?;
        Some(self.0.as_deref().map_or(standard, str::to_owned))
    }
}

impl Value for Domain {
    fn read(text: &str) -> Option<Self> {
        match text {
            "home" => Some(Self(None)),
            _ => (text.contains('.') && host(text)).then(|| Self(Some(text.into()))),
        }
    }
    fn show(&self) -> String {
        self.0.as_deref().unwrap_or("home").into()
    }
}

/// The conference server (TS 23.003 13.10 unless the operator has another).
/// An address can end in `{home}`, the home domain, or in `{short}`, the
/// same with an MNC of two digits left as it is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Factory(Option<Box<str>>);

const HOME: &str = "{home}";
const SHORT: &str = "{short}";
const FACTORY: &str = "sip:mmtel@conf-factory.{home}";

impl Factory {
    pub fn of(&self, home: &str) -> Option<String> {
        let uri = self.0.as_deref().unwrap_or(FACTORY);
        Some(
            uri.replace(HOME, &standard(home, 3)?)
                .replace(SHORT, &standard(home, 0)?),
        )
    }
}

impl Value for Factory {
    fn read(text: &str) -> Option<Self> {
        if text == "home" {
            return Some(Self(None));
        }
        if text == FACTORY {
            return None; // written as "home"
        }
        let end = [HOME, SHORT].iter().find_map(|t| text.strip_suffix(t));
        // Any label stands for the domain in the checks below.
        let plain = end.map_or(text.to_owned(), |head| format!("{head}home"));
        let user = |u: &str| {
            (1..=40).contains(&u.len())
                && u.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"+-_.*".contains(&b))
        };
        let valid = if let Some(number) = plain.strip_prefix("tel:") {
            (1..=20).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit())
        } else {
            let rest = plain.strip_prefix("sip:")?;
            match rest.split_once('@') {
                Some((name, domain)) => user(name) && host(domain),
                None => host(rest),
            }
        };
        valid.then(|| Self(Some(text.into())))
    }
    fn show(&self) -> String {
        self.0.as_deref().unwrap_or("home").into()
    }
}

/// The host name of the operator's ePDG, or the one which TS 23.003
/// 19.4.2.9.2 makes from the home network code.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gateway(Option<Box<str>>);

impl Gateway {
    /// None for anything but a network code of five or six digits.
    pub fn of(&self, home: &str) -> Option<String> {
        let standard = standard(home, 3)?;
        let network = standard
            .strip_prefix("ims.")?
            .strip_suffix("3gppnetwork.org")?;
        let standard = format!("epdg.epc.{network}pub.3gppnetwork.org");
        Some(self.0.as_deref().map_or(standard, str::to_owned))
    }
}

impl Value for Gateway {
    fn read(text: &str) -> Option<Self> {
        let named = |t: &str| {
            // A certificate cannot name an address.
            let last = t.rsplit('.').next().unwrap_or_default();
            t.contains('.') && host(t) && !last.bytes().all(|b| b.is_ascii_digit())
        };
        match text {
            "home" => Some(Self(None)),
            _ => named(text).then(|| Self(Some(text.into()))),
        }
    }
    fn show(&self) -> String {
        self.0.as_deref().unwrap_or("home").into()
    }
}

/// The access point name of IMS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apn(Box<str>);

impl Default for Apn {
    fn default() -> Self {
        Self("ims".into())
    }
}

impl Apn {
    pub fn name(&self) -> &str {
        &self.0
    }
}

impl Value for Apn {
    fn read(text: &str) -> Option<Self> {
        host(&text.to_ascii_lowercase()).then(|| Self(text.into()))
    }
    fn show(&self) -> String {
        self.0.as_ref().into()
    }
}

impl Exchange {
    pub fn number(self) -> u16 {
        match self {
            Self::Bits1024 => 2,
            Self::Bits1536 => 5,
            Self::Bits2048 => 14,
            Self::Bits3072 => 15,
            Self::Bits4096 => 16,
        }
    }
}

/// Two attribute numbers, or all which are known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Numbers(pub Option<(u16, u16)>);

impl Value for Numbers {
    fn read(text: &str) -> Option<Self> {
        if text == "any" {
            return Some(Self(None));
        }
        let (old, new) = text.split_once('/')?;
        let pair = (old.parse().ok()?, new.parse().ok()?);
        // The ones of RFC 7651, or private ones. 15 bits are all there are.
        let valid = |n: u16, standard| n == standard || (0x4000..0x8000).contains(&n);
        let this = Self(Some(pair));
        (valid(pair.0, 20) && valid(pair.1, 21) && this.show() == text).then_some(this)
    }
    fn show(&self) -> String {
        self.0
            .map_or("any".into(), |(old, new)| format!("{old}/{new}"))
    }
}
