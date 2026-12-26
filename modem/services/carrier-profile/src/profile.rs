// SPDX-License-Identifier: GPL-2.0-or-later
//! The settings of one operator. The default is the one of the open Android
//! CarrierConfigManager (Apache 2.0, which names the 3GPP rule for most of
//! them); where Android has none, the comment at the field says why.
use crate::value::*;

macro_rules! fields {
    ($($(#[$meta:meta])* $name:ident: $kind:ty = $default:expr;)+) => {
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub struct Profile { $($(#[$meta])* pub $name: $kind),+ }

        impl Default for Profile {
            fn default() -> Self {
                Self { $($name: $default),+ }
            }
        }

        impl Profile {
            /// Every field name, in the order of a table.
            pub const NAMES: &'static [&'static str] = &[$(stringify!($name)),+];

            /// One field from its spelling. None: no such field, or a value
            /// which it cannot have.
            pub(crate) fn set(&mut self, name: &str, text: &str) -> Option<()> {
                match name {
                    $(stringify!($name) => self.$name = Value::read(text)?,)+
                    _ => return None,
                }
                Some(())
            }

            /// Name and spelling of every field.
            pub fn values(&self) -> Vec<(&'static str, String)> {
                vec![$((stringify!($name), self.$name.show())),+]
            }
        }
    };
}

fields! {
    /// Only compare this profile. Its card works today with other settings,
    /// and each change has to be tried on that card first.
    held: bool = false;
    // The call.
    precondition: bool = true;
    /// Seconds; 0 is a call without a session timer.
    session_expires: Number<0, 600_000> = Number::new(1800);
    min_se: Number<90, 1800> = Number::new(90);
    refresher: Refresher = Refresher::Caller;
    refresh_method: Refresh = Refresh::Update;
    /// Acknowledge a ringing answer even if it does not ask for it.
    prack_always: bool = false;
    /// `P-Early-Media: supported` (TS 24.229 5.1.3.1); Android has no key.
    early_media: bool = true;
    /// The option tag 199 (RFC 6228); Android has no key.
    early_dialog_end: bool = false;
    /// The option tag histinfo; Android has no key.
    history_info: bool = false;
    gruu: bool = false;
    /// Answers after which a voice call is tried over a circuit.
    circuit_voice: Codes = Codes::default();
    /// The same for a call of any kind.
    circuit_any: Codes = Codes::default();
    /// Seconds an incoming call rings; 0 is without a limit.
    ringing: Number<0, 3600> = Number::new(90);
    ringback: Number<0, 3600> = Number::new(90);
    /// Seconds without RTP or RTCP which end a call; 0 is never.
    rtp_timeout: Number<0, 3600> = Number::new(20);
    rtcp_timeout: Number<0, 3600> = Number::new(20);
    /// Do not count the absence of RTCP while one side holds the call.
    rtcp_hold_exempt: bool = false;
    // The sound.
    codecs: Vec<Codec> = vec![
        Codec::Wide, Codec::Narrow, Codec::WideTones, Codec::NarrowTones,
    ];
    amr_modes: Modes = Modes(0);
    amrwb_modes: Modes = Modes(0);
    ptime: Number<20, 200> = Number::new(20);
    maxptime: Number<20, 240> = Number::new(240);
    bandwidth_as: Number<0, 256> = Number::new(41);
    bandwidth_rs: Number<0, 10_000> = Number::new(600);
    bandwidth_rr: Number<0, 10_000> = Number::new(2000);
    // The registration.
    ip: Ip = Ip::Any;
    ipsec: bool = true;
    integrity: Vec<Integrity> = vec![Integrity::Md5, Integrity::Sha1];
    cipher: Vec<Cipher> = vec![Cipher::Null, Cipher::Aes];
    aka: Aka = Aka::V1;
    domain: Domain = Domain::default();
    /// The default public identity (TS 24.229 5.1.1.2); Android has no key.
    identity: Naming = Naming::First;
    expires: Number<60, 600_000> = Number::new(600_000);
    subscription: Number<60, 600_000> = Number::new(600_000);
    retry_base: Number<1, 3600> = Number::new(30);
    retry_max: Number<30, 86_400> = Number::new(1800);
    forbidden: Forbidden = Forbidden::Stop;
    /// The protected ports. Not a wish of a network: any free pair works.
    client_port: Number<1024, 65_525> = Number::new(5061);
    server_port: Number<1024, 65_535> = Number::new(5062);
    // SIP itself.
    transport: Transport = Transport::Auto;
    sip_mtu: Number<576, 10_000> = Number::new(1500);
    /// Milliseconds (TS 24.229 table 7.7.1).
    t1: Number<100, 10_000> = Number::new(2000);
    t2: Number<500, 64_000> = Number::new(16_000);
    t4: Number<500, 64_000> = Number::new(17_000);
    timer_b: Number<2000, 256_000> = Number::new(128_000);
    timer_f: Number<2000, 256_000> = Number::new(128_000);
    // Services.
    ussi: bool = false;
    /// SMS over IMS (TS 24.341). Android says yes for everybody. Here no,
    /// until it was seen to work with the operator: a message which the
    /// network believes to be received must not get lost.
    smsip: bool = false;
    transfer: bool = false;
    conference: Factory = Factory::default();
    conference_events: Watch = Watch::Inside;
    conference_refer: ReferUri = ReferUri::SipOrTel;
    // The way over Wi-Fi (TS 24.302). Without a wish it is the standard one.
    wifi_gateway: Gateway = Gateway::default();
    wifi_apn: Apn = Apn::default();
    /// Under which type the ePDG expects the name of the access point.
    wifi_apn_type: ApnType = ApnType::Host;
    /// Without a certificate the ePDG is only proven by EAP-AKA.
    wifi_proof: Proof = Proof::Certificate;
    /// IP versions there. The bearer is another one than that of `ip`.
    wifi_ip: Ip = Ip::Any;
    /// Numbers of the P-CSCF attributes for IPv4 and IPv6 there.
    wifi_pcscf: Numbers = Numbers::default();
    /// Diffie-Hellman groups of the ePDG, the first one to be tried first.
    /// Only a table names the short ones.
    wifi_groups: Vec<Exchange> = vec![
        Exchange::Bits2048, Exchange::Bits3072, Exchange::Bits4096,
    ];
}

/// A setting which this service cannot follow. It says so instead of
/// failing without a word; it never replaces the operator's wish by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// IMS over IPv4 only. The code follows what the network gives, but no
    /// phone has proven it yet.
    OnlyV4,
    /// A password instead of the SIM, which nobody has given to this phone.
    Password,
    /// No challenge at all. A network which sends one gets its answer.
    NoChallenge,
    /// No other IPsec than with triple DES, which is not implemented. The
    /// network may accept another one all the same.
    OnlyDes,
}

impl Limit {
    /// Whether a registration can be tried in spite of it.
    pub fn worth_trying(self) -> bool {
        self != Self::Password
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::OnlyV4 => "the operator has IMS over IPv4 only, which is not proven on a phone",
            Self::Password => "IMS with a password instead of the SIM is not supported",
            Self::NoChallenge => {
                "the operator may register without authentication, which is refused"
            }
            Self::OnlyDes => "the operator asks for IPsec with triple DES, which is not offered",
        }
    }
}

impl Profile {
    pub fn limits(&self) -> Vec<Limit> {
        let mut out = Vec::new();
        if self.ip == Ip::V4 {
            out.push(Limit::OnlyV4);
        }
        match self.aka {
            // The challenge itself says which of the two it is.
            Aka::V1 | Aka::V2 => {}
            Aka::Digest => out.push(Limit::Password),
            Aka::Nothing => out.push(Limit::NoChallenge),
        }
        if self.ipsec && self.cipher == [Cipher::Des] {
            out.push(Limit::OnlyDes);
        }
        out
    }

    /// The default with these fields set. None: a wrong name or value.
    pub fn with(fields: &[(&str, &str)]) -> Option<Self> {
        let mut out = Self::default();
        for (name, value) in fields {
            out.set(name, value)?;
        }
        Some(out)
    }

    /// This profile with the named fields taken from another one.
    pub fn taking(&self, names: &[&str], other: &Self) -> Self {
        let mut out = self.clone();
        for (name, value) in other.values() {
            if names.contains(&name) {
                // Its own spelling of a valid value can always be read.
                let _ = out.set(name, &value);
            }
        }
        out
    }

    /// The fields in which `other` differs: name, own value, other value.
    pub fn differences(&self, other: &Self) -> Vec<(&'static str, String, String)> {
        self.values()
            .into_iter()
            .zip(other.values())
            .filter(|(a, b)| a.1 != b.1)
            .map(|((name, a), (_, b))| (name, a, b))
            .collect()
    }
}
