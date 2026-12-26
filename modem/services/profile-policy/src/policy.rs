use crate::{digits, operator, Binding, Slot};
use a22x_network_core::{profile_slot, DEVICE_IDS, PORTS};
use std::collections::BTreeSet;

pub const MARKER: &str = "org.a22x.slot-profile";
pub const VALUE: &str = "auto-v1";
pub const ROLE: &str = "org.a22x.role";
pub const MAX_CONNECTIONS: usize = 128;

/// Keep absence distinct from an explicitly empty APN, without retaining its value.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Apn {
    #[default]
    Absent,
    Empty,
    Reserved,
    Other,
}

impl Apn {
    pub fn classify(value: Option<&str>) -> Self {
        match value {
            None => Self::Absent,
            Some("") => Self::Empty,
            Some(s) => {
                let first = s.split('.').next().unwrap_or("");
                if ["ims", "sos", "mms", "xcap", "emergency"]
                    .iter()
                    .any(|label| first.eq_ignore_ascii_case(label))
                {
                    Self::Reserved
                } else {
                    Self::Other
                }
            }
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Connection<'a> {
    /// Absent if either the connection section or the type key is missing.
    pub kind: Option<&'a str>,
    pub interface_name: &'a str,
    pub autoconnect: Option<bool>,
    pub priority: i32,
    /// Nonempty controller, master, or secondaries.
    pub linked: bool,
}

/// The decoder must reject wrong variant types, including integer or text
/// substitutes for the three boolean GSM properties. Absent flags are false.
#[derive(Clone, Copy, Default)]
pub struct Gsm<'a> {
    pub device_id: &'a str,
    pub sim_id: &'a str,
    pub sim_operator_id: &'a str,
    pub network_id: &'a str,
    pub home_only: bool,
    pub auto_config: bool,
    pub initial_eps_bearer_configure: bool,
    pub apn: Apn,
    /// Presence flags denote nonempty values, never the values themselves.
    pub has_initial_apn: bool,
    pub has_device_uid: bool,
    pub has_username: bool,
    pub has_password: bool,
    pub has_number: bool,
}

#[derive(Clone, Copy, Default)]
pub struct Ip<'a> {
    pub method: &'a str,
    pub never_default: bool,
}

/// Project only the fields needed for policy. For user.data, copy references
/// to the MARKER and ROLE values. Missing and empty role have different meanings.
#[derive(Clone, Copy, Default)]
pub struct Profile<'a> {
    pub connection: Connection<'a>,
    pub gsm: Gsm<'a>,
    pub ipv4: Ip<'a>,
    pub ipv6: Ip<'a>,
    pub marker: Option<&'a str>,
    pub role: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub struct Row<'a> {
    pub path: &'a str,
    pub profile: Profile<'a>,
}

#[derive(Clone, Copy, Default)]
pub struct Context<'a> {
    pub device: &'a str,
    pub sim: &'a str,
    pub home: &'a str,
    pub port: &'a str,
    pub network: &'a str,
    pub roaming: Option<bool>,
    pub active: Option<&'a str>,
}

#[derive(Clone, Copy)]
pub struct DevicePolicy<'a> {
    pub device: &'a str,
    pub home: &'a str,
    pub roaming: bool,
}

impl<'a> DevicePolicy<'a> {
    pub(crate) fn context(self) -> Context<'a> {
        Context {
            device: self.device,
            home: self.home,
            roaming: Some(self.roaming),
            ..Default::default()
        }
    }

    pub(crate) fn valid(self) -> bool {
        !self.device.is_empty() && operator(self.home)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Active,
    Sim,
    Operator,
    Auto,
    /// No connection stands for this card: the carrier table alone.
    Table,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reject {
    Invalid,
    Malformed,
    Duplicate,
    UnmatchedActive,
    Ambiguous,
    None,
    HomeOnly,
    Restricted,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Choice<P> {
    pub kind: Kind,
    pub path: P,
    pub home_only: bool,
}

pub type Preference<'a> = Result<Choice<&'a str>, Reject>;

pub fn marked(v: &Profile<'_>) -> bool {
    v.marker == Some(VALUE)
}

pub fn auto(v: &Profile<'_>, device: &str) -> bool {
    auto_for(v, device, "")
}

/// A managed profile in explicit per-slot mode. A marker alone never grants
/// this slot permission to use a profile from the other modem.
pub fn auto_pinned(v: &Profile<'_>, binding: Binding) -> bool {
    let i = binding.slot as usize;
    binding.generation != 0
        && profile_slot(v.gsm.device_id, v.connection.interface_name, v.gsm.sim_id)
            == Some(binding.slot)
        && auto_for(v, DEVICE_IDS[i], PORTS[i])
}

fn auto_for(v: &Profile<'_>, device: &str, port: &str) -> bool {
    let (g, c) = (&v.gsm, &v.connection);
    !device.is_empty()
        && marked(v)
        && c.kind == Some("gsm")
        && g.device_id == device
        && g.auto_config
        && c.autoconnect == Some(false)
        && g.apn == Apn::Absent
        && g.sim_id.is_empty()
        && g.sim_operator_id.is_empty()
        && !g.has_device_uid
        && g.network_id.is_empty()
        && !g.has_username
        && !g.has_number
        && !g.has_initial_apn
        && !g.initial_eps_bearer_configure
        && matches(c.interface_name, port)
        && !c.linked
}

fn matches(value: &str, expected: &str) -> bool {
    value.is_empty() || value == expected
}

// Derived ordering mirrors Python's descending tuple comparison.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
struct Rank {
    card: bool,
    carrier: bool,
    bound: bool,
    priority: i32,
}

fn rank(v: &Profile<'_>, ctx: Context<'_>) -> Option<Rank> {
    let (g, c) = (&v.gsm, &v.connection);
    let ip = [v.ipv4, v.ipv6];
    if c.kind != Some("gsm")
        || c.linked
        || g.has_device_uid
        || !matches(c.interface_name, ctx.port)
        || !matches(g.sim_id, ctx.sim)
        || !matches(g.sim_operator_id, ctx.home)
        || !matches(g.network_id, ctx.network)
        || (g.sim_id.is_empty() && g.sim_operator_id.is_empty())
        || (!g.auto_config && g.apn != Apn::Other)
        || ip.iter().any(|i| i.never_default)
        || ip.iter().all(|i| matches!(i.method, "disabled" | "ignore"))
        || v.role.is_some_and(|s| s != "internet")
        || g.apn == Apn::Reserved
    {
        return None;
    }
    Some(Rank {
        card: !g.sim_id.is_empty(),
        carrier: !g.sim_operator_id.is_empty(),
        bound: !g.device_id.is_empty(),
        priority: c.priority,
    })
}

#[derive(Clone, Copy)]
struct Candidate<P> {
    path: P,
    home_only: bool,
    clean: bool,
}

impl<P> Candidate<P> {
    fn new(path: P, v: &Profile<'_>, ctx: Context<'_>, reserved: bool) -> Self {
        let g = &v.gsm;
        let clean = g.auto_config
            && g.apn == Apn::Absent
            && !g.has_username
            && !g.has_password
            && !g.has_number
            && !g.has_device_uid
            && g.sim_id.is_empty()
            && [v.ipv4, v.ipv6]
                .iter()
                .all(|ip| ip.method == "auto" && !ip.never_default)
            && (reserved
                || (v.connection.autoconnect != Some(false) && g.sim_operator_id == ctx.home));
        Self {
            path,
            home_only: g.home_only,
            clean,
        }
    }
}

/// A single-pass reducer shared by synchronous selection and asynchronous reads.
/// No credential, APN, or card identifier is kept in the ranking.
#[derive(Default)]
pub(crate) struct Ranking<P> {
    restricted: bool,
    /// A connection which itself names the attach profile of this card.
    attach_named: bool,
    /// A connection of this device which stays off abroad.
    home_only: bool,
    malformed: bool,
    duplicate: bool,
    reserved: Option<Candidate<P>>,
    active: Option<Candidate<P>>,
    best: Option<(Rank, Candidate<P>)>,
    tie: bool,
}

impl<P: Copy> Ranking<P> {
    pub(crate) fn push(
        &mut self,
        key: P,
        row: Row<'_>,
        mut ctx: Context<'_>,
        pinned: Option<Slot>,
    ) {
        let v = &row.profile;
        let g = &v.gsm;
        if !matches(g.device_id, ctx.device) {
            return;
        }
        // A SIM-bound or EPS-pinned profile can veto acceptance even if
        // another profile has higher priority or this row cannot be ranked.
        if v.connection.kind == Some("gsm")
            && (g.device_id == ctx.device || g.sim_operator_id == ctx.home)
            && (!g.sim_id.is_empty()
                || !g.network_id.is_empty()
                || g.has_initial_apn
                || g.initial_eps_bearer_configure)
        {
            self.restricted = true;
            self.attach_named |= g.has_initial_apn || g.initial_eps_bearer_configure;
        }
        self.home_only |= g.device_id == ctx.device && g.home_only;
        let reserved = marked(v) && g.device_id == ctx.device;
        // Filter candidates only after applying the existing safety veto.
        // The reader stores the complete stamp even for rows filtered here.
        let managed_port = if let Some(slot) = pinned {
            if profile_slot(g.device_id, v.connection.interface_name, g.sim_id) != Some(slot) {
                self.malformed |= reserved;
                return;
            }
            ctx.port = PORTS[slot as usize];
            ctx.port
        } else {
            ""
        };
        let candidate = Candidate::new(key, v, ctx, reserved);
        if reserved {
            if !auto_for(v, ctx.device, managed_port) {
                self.malformed = true;
                return;
            }
            if self.reserved.replace(candidate).is_some() {
                self.duplicate = true;
            }
        } else {
            let Some(score) = rank(v, ctx) else { return };
            match self.best {
                Some((old, _)) if old > score => (),
                Some((old, _)) if old == score => self.tie = true,
                _ => {
                    self.best = Some((score, candidate));
                    self.tie = false;
                }
            }
        }
        if ctx.active == Some(row.path) {
            self.active = Some(candidate);
        }
    }

    pub(crate) fn finish(self, ctx: Context<'_>, strict: bool) -> Result<Choice<P>, Reject> {
        if strict && self.restricted {
            return Err(Reject::Restricted);
        }
        if self.malformed {
            return Err(Reject::Malformed);
        }
        if self.duplicate {
            return Err(Reject::Duplicate);
        }
        let (kind, selected) = if ctx.active.is_some() {
            (Kind::Active, self.active.ok_or(Reject::UnmatchedActive)?)
        } else if let Some((score, entry)) = self.best {
            if self.tie {
                return Err(Reject::Ambiguous);
            }
            (
                if score.card {
                    Kind::Sim
                } else {
                    Kind::Operator
                },
                entry,
            )
        } else {
            (Kind::Auto, self.reserved.ok_or(Reject::None)?)
        };
        if selected.home_only && ctx.roaming != Some(false) {
            return Err(Reject::HomeOnly);
        }
        if strict && (!selected.clean || !matches!(kind, Kind::Operator | Kind::Auto)) {
            return Err(Reject::Restricted);
        }
        Ok(Choice {
            kind,
            path: selected.path,
            home_only: selected.home_only,
        })
    }

    /// Whether the attach profile of the carrier table may go to the modem.
    /// It belongs to the card, not to a connection: without it the network
    /// refuses LTE and the card stays on 2G. So a connection of the slot
    /// which was made for another card, or none at all, is no refusal. The
    /// user's own attach profile and a ban on roaming are.
    pub(crate) fn finish_attach(self, ctx: Context<'_>) -> Result<Choice<Option<P>>, Reject> {
        if self.attach_named {
            return Err(Reject::Restricted);
        }
        if self.home_only && ctx.roaming != Some(false) {
            return Err(Reject::HomeOnly);
        }
        Ok(match self.finish(ctx, true) {
            Ok(choice) => choice.some(),
            Err(_) => Choice {
                kind: Kind::Table,
                path: None,
                home_only: false,
            },
        })
    }
}

impl<P> Choice<P> {
    pub(crate) fn some(self) -> Choice<Option<P>> {
        Choice {
            kind: self.kind,
            path: Some(self.path),
            home_only: self.home_only,
        }
    }
}

fn reduce<'a>(
    rows: &[Row<'a>],
    ctx: Context<'_>,
    strict: bool,
    pinned: Option<Slot>,
) -> Preference<'a> {
    let mut paths = BTreeSet::new();
    let mut ranking = Ranking::default();
    for &row in rows {
        if !paths.insert(row.path) {
            return Err(Reject::Invalid);
        }
        ranking.push(row.path, row, ctx, pinned);
    }
    ranking.finish(ctx, strict)
}

/// General preference. This may select a manually disabled profile and gives
/// no authority to activate a connection.
pub fn prefer<'a>(rows: &[Row<'a>], ctx: Context<'_>) -> Preference<'a> {
    if ctx.device.is_empty()
        || (!ctx.home.is_empty() && !operator(ctx.home))
        || (!ctx.network.is_empty() && !operator(ctx.network))
        || (!ctx.sim.is_empty() && !digits(ctx.sim, 10..=24))
    {
        return Err(Reject::Invalid);
    }
    reduce(rows, ctx, false, None)
}

/// Strict single-snapshot policy. Use ReadSettings for a live two-pass decision.
pub fn accepted<'a>(rows: &[Row<'a>], policy: DevicePolicy<'_>) -> Option<Choice<&'a str>> {
    if !policy.valid() || rows.is_empty() || rows.len() > MAX_CONNECTIONS {
        return None;
    }
    reduce(rows, policy.context(), true, None).ok()
}

/// Same ranking and tie handling as prefer, restricted to the supplied
/// generation's explicit device and port. Card identifiers are unsupported.
pub fn prefer_pinned<'a>(rows: &[Row<'a>], binding: Binding, ctx: Context<'_>) -> Preference<'a> {
    if binding.generation == 0
        || profile_slot(ctx.device, ctx.port, ctx.sim) != Some(binding.slot)
        || (!ctx.home.is_empty() && !operator(ctx.home))
        || (!ctx.network.is_empty() && !operator(ctx.network))
        || rows.len() > MAX_CONNECTIONS
    {
        return Err(Reject::Invalid);
    }
    reduce(rows, ctx, false, Some(binding.slot))
}

/// Strict acceptance for either slot without a synthetic card identifier.
/// The input retains all GSM rows, including unselected rows on the peer.
pub fn accepted_pinned<'a>(
    rows: &[Row<'a>],
    binding: Binding,
    policy: DevicePolicy<'_>,
) -> Option<Choice<&'a str>> {
    if binding.generation == 0
        || !policy.valid()
        || policy.device != DEVICE_IDS[binding.slot as usize]
        || rows.is_empty()
        || rows.len() > MAX_CONNECTIONS
    {
        return None;
    }
    reduce(rows, policy.context(), true, Some(binding.slot)).ok()
}
