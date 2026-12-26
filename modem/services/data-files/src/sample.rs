use crate::{
    directory::{Directory, Identity, Node, Stamp},
    Config, Dns64, Error, Lane, Primary, Session, Setting, Slot, Status,
};
use a22x_bearer_core::FastV4Epoch;
use a22x_network_core::{data_choice, data_owner, stand_in};
use std::fs::File;

const STATE_BYTES: usize = 8192;
const LANE_BYTES: usize = 4096;
const CHOICE_BYTES: usize = 4096;
const ALIAS_BYTES: usize = 512;
const DNS_BYTES: usize = 256;

/// One owner observation. No raw aliases, settings or APN values survive.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub lane: Option<Lane>,
    pub selected: Option<Slot>,
    pub explicit: Option<Slot>,
    /// The only card stands in for the absent one which the user chose.
    pub stand_in: bool,
    pub owner: Option<Slot>,
    pub radio_on: bool,
    pub mobile_enabled: bool,
    /// Some(empty) means PDN up and ifalias present but no address yet.
    pub session: Option<Session>,
    pub dns64: Dns64,
    pub status: Status,
    pub monotonic_ms: u64,
    pub now_ns: u64,
}

impl Snapshot {
    /// Preserve the distinction between absent, invalid, and explicit choices.
    /// Always the stored one, also while another card stands in.
    pub fn setting(&self) -> Setting<'static> {
        match (self.explicit, self.selected) {
            (Some(Slot::One), Some(Slot::One)) if self.stand_in => Setting::Text("2"),
            (Some(Slot::Two), Some(Slot::Two)) if self.stand_in => Setting::Text("1"),
            (Some(Slot::One), Some(Slot::One)) => Setting::Text("1"),
            (Some(Slot::Two), Some(Slot::Two)) => Setting::Text("2"),
            (None, Some(Slot::One)) => Setting::Missing,
            _ => Setting::Invalid,
        }
    }

    /// The caller owns a Primary per primary registration lifetime. Evaluate
    /// freshness only after observing both PDN and the network device.
    pub fn fresh(&self, primary: &mut Primary, managed: bool, missing: bool, ready: bool) -> bool {
        self.session.is_some()
            && primary.fresh(self.monotonic_ms, managed, missing, ready, self.status)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Observation {
    pub view: Snapshot,
    pub lane: Option<Stamp>,
    pub primary_apn: PrimaryActivation,
    pub choice: Option<Stamp>,
    markers: [Option<Stamp>; 2],
    alias: Option<Stamp>,
    epoch: Option<FastV4Epoch>,
}

impl Observation {
    pub fn has_interface(self) -> bool {
        self.alias.is_some()
    }

    pub fn matches(self, mut next: Self) -> bool {
        next.view.now_ns = self.view.now_ns;
        next.view.monotonic_ms = self.view.monotonic_ms;
        self == next
    }
}

/// Sequence numbers of the current service, owner and both card trackers.
/// A capable transport without a complete pair cannot accept a name.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum PrimaryActivation {
    Legacy,
    Unavailable,
    Pair([u64; 6]),
}

impl PrimaryActivation {
    fn parse(raw: &str) -> Result<Self, Error> {
        let mut features = raw
            .split_whitespace()
            .filter_map(|s| s.strip_prefix("apn0="));
        let value = match (features.next(), features.next()) {
            (None, None) => return Ok(Self::Legacy),
            (Some("1"), None) => return Ok(Self::Unavailable),
            (Some(value), None) => value.strip_prefix("1/").ok_or(Error::Protocol)?,
            _ => return Err(Error::Protocol),
        };
        let mut parts = value.split('/');
        let mut pair = [0u64; 6];
        for field in &mut pair {
            let part = parts.next().ok_or(Error::Protocol)?;
            if !(1..=20).contains(&part.len())
                || part.starts_with('0')
                || !part.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(Error::Protocol);
            }
            *field = part.parse().map_err(|_| Error::Protocol)?;
        }
        if parts.next().is_some()
            || pair.contains(&u64::MAX)
            || pair[1] > u32::MAX as u64
            || pair[2] > pair[3]
            || pair[4] > pair[5]
        {
            return Err(Error::Protocol);
        }
        Ok(Self::Pair(pair))
    }
}

struct Interface {
    root: Directory,
    id: Option<Identity>,
}

impl Interface {
    fn new(root: File) -> Result<Self, Error> {
        let root = Directory::new(root)?;
        let id = root.probe(Node::Alias)?.map(|s| s.id);
        Ok(Self { root, id })
    }
}

pub(super) struct Sources {
    pub sms: Directory,
    pub settings: Directory,
    markers: Directory,
    state: Identity,
    lane: Option<Identity>,
    interface: Option<Interface>,
    /// The one card in the phone, when the other slot is known to be empty.
    pub only: Option<Slot>,
}

fn pinned(dir: &Directory, node: Node, id: Option<Identity>) -> Result<Option<Stamp>, Error> {
    let found = dir.probe(node)?;
    if found.map(|s| s.id) != id {
        return Err(Error::Changed);
    }
    Ok(found)
}

fn record<'a>(
    dir: &Directory,
    node: Node,
    stamp: Stamp,
    dst: &'a mut [u8],
) -> Result<&'a str, Error> {
    let n = dir.read(node, stamp, dst)?;
    let text = std::str::from_utf8(&dst[..n]).map_err(|_| Error::Protocol)?;
    let body = text.strip_suffix('\n').ok_or(Error::Protocol)?;
    let multiline = body.contains('\n');
    if multiline && node != Node::State {
        return Err(Error::Protocol);
    }
    // n084 state spans several lines in one read. Keep its final LF and
    // validate fields across the whole record, including non-data counters.
    let mut keys = std::collections::BTreeSet::new();
    for row in body.split('\n') {
        if row.trim_ascii().is_empty()
            || !row
                .bytes()
                .all(|b| b.is_ascii_graphic() || matches!(b, b' ' | b'\t'))
        {
            return Err(Error::Protocol);
        }
        if multiline {
            for field in row.split_ascii_whitespace() {
                let (key, value) = field.split_once('=').ok_or(Error::Protocol)?;
                if key.is_empty() || value.is_empty() || value.contains('=') || !keys.insert(key) {
                    return Err(Error::Protocol);
                }
            }
        }
    }
    Ok(text)
}

impl Sources {
    pub fn new(config: Config) -> Result<Self, Error> {
        let sms = Directory::new(config.sms)?;
        let settings = Directory::new(config.settings)?;
        let markers = Directory::new(config.markers)?;
        let state = sms.probe(Node::State)?.ok_or(Error::Node)?.id;
        let lane = sms.probe(Node::Lane)?.map(|s| s.id);
        let interface = config.interface.map(Interface::new).transpose()?;
        Ok(Self {
            sms,
            settings,
            markers,
            state,
            lane,
            interface,
            only: None,
        })
    }

    pub fn replace_interface(&mut self, root: Option<File>) -> Result<(), Error> {
        self.interface = None;
        self.interface = root.map(Interface::new).transpose()?;
        Ok(())
    }

    fn status(&self, monotonic_ms: u64) -> Result<(Status, Option<FastV4Epoch>), Error> {
        let stamp = pinned(&self.sms, Node::State, Some(self.state))?.ok_or(Error::Node)?;
        let mut buf = [0; STATE_BYTES];
        let raw = record(&self.sms, Node::State, stamp, &mut buf)?;
        let parsed = Status::parse(raw).map_err(|_| Error::Protocol)?;
        if parsed.pdn.is_none() {
            return Err(Error::Protocol);
        }
        Ok((parsed, FastV4Epoch::parse(raw, monotonic_ms)))
    }

    fn lane(&self) -> Result<Option<(Stamp, Lane, PrimaryActivation)>, Error> {
        let Some(stamp) = pinned(&self.sms, Node::Lane, self.lane)? else {
            return Ok(None);
        };
        let mut buf = [0; LANE_BYTES];
        let raw = record(&self.sms, Node::Lane, stamp, &mut buf)?;
        let lane = Lane::parse(raw).ok_or(Error::Protocol)?;
        let primary_apn = PrimaryActivation::parse(raw)?;
        Ok(Some((stamp, lane, primary_apn)))
    }

    fn choice(&self, stamp: Option<Stamp>) -> Result<Setting<'static>, Error> {
        let Some(stamp) = stamp else {
            return Ok(Setting::Missing);
        };
        let mut buf = [0; CHOICE_BYTES];
        let n = match self.settings.read(Node::Choice, stamp, &mut buf) {
            Ok(n) => n,
            Err(Error::TooLarge) => return Ok(Setting::Invalid),
            Err(e) => return Err(e),
        };
        Ok(
            match std::str::from_utf8(&buf[..n])
                .ok()
                .and_then(|v| Setting::Text(v).explicit())
            {
                Some(Slot::One) => Setting::Text("1"),
                Some(Slot::Two) => Setting::Text("2"),
                _ => Setting::Invalid,
            },
        )
    }

    fn dns64(&self) -> Dns64 {
        // This input is optional. Every bad file or malformed line disables
        // the complete fallback. No static resolver is ever inserted.
        let Ok(Some(stamp)) = self.settings.probe(Node::Dns64) else {
            return Dns64::default();
        };
        let mut buf = [0; DNS_BYTES];
        match self.settings.read(Node::Dns64, stamp, &mut buf) {
            Ok(n) => Dns64::parse(&buf[..n]),
            Err(_) => Dns64::default(),
        }
    }

    fn markers(&self) -> Result<[Option<Stamp>; 2], Error> {
        Ok([
            self.markers.probe(Node::RadioOff)?,
            self.markers.probe(Node::DataOff)?,
        ])
    }

    /// Read state on each side of ifalias. A stale IPv6 address is suppressed
    /// only when FastV4Epoch validates both complete records and they agree.
    pub fn sample(&self, now_ns: u64, monotonic_ns: u64) -> Result<Observation, Error> {
        self.sample_with(now_ns, monotonic_ns, || {})
    }

    pub fn sample_with(
        &self,
        now_ns: u64,
        monotonic_ns: u64,
        after_alias: impl FnOnce(),
    ) -> Result<Observation, Error> {
        let monotonic_ms = monotonic_ns / 1_000_000;
        let markers = self.markers()?;
        let choice = self.settings.probe(Node::Choice)?;
        let file = self.choice(choice)?;
        let stand_in = stand_in(file, self.only);
        let selected = stand_in.or_else(|| data_choice(file));
        let first_lane = self.lane()?;
        let (status, before) = self.status(monotonic_ms)?;
        let mut buf = [0; ALIAS_BYTES];
        let mut alias = None;
        let mut text = None;
        if let Some(iface) = &self.interface {
            alias = pinned(&iface.root, Node::Alias, iface.id)?;
            if let Some(stamp) = alias.filter(|_| status.pdn == Some(5)) {
                let n = iface.root.read(Node::Alias, stamp, &mut buf)?;
                let value = std::str::from_utf8(&buf[..n]).map_err(|_| Error::Protocol)?;
                if value.trim_end_matches('\n').contains('\n') || value.contains('\0') {
                    return Err(Error::Protocol);
                }
                text = Some(value);
            }
        }
        after_alias();
        let (second, after) = self.status(monotonic_ms)?;
        let dns64 = self.dns64();
        if let Some(iface) = &self.interface {
            if pinned(&iface.root, Node::Alias, iface.id)? != alias {
                return Err(Error::Changed);
            }
        }
        if status != second
            || self.lane()? != first_lane
            || self.markers()? != markers
            || self.settings.probe(Node::Choice)? != choice
        {
            return Err(Error::Changed);
        }
        let session = text
            .map(|s| Session::from_alias(s, before, after))
            .transpose()
            .map_err(|_| Error::Protocol)?;
        let lane = first_lane.map(|(_, l, _)| l);
        Ok(Observation {
            view: Snapshot {
                lane,
                selected,
                explicit: stand_in.or_else(|| file.explicit()),
                stand_in: stand_in.is_some(),
                owner: data_owner(lane, selected),
                radio_on: markers[0].is_none(),
                mobile_enabled: markers[1].is_none(),
                session,
                dns64,
                status,
                monotonic_ms,
                now_ns,
            },
            lane: first_lane.map(|(stamp, _, _)| stamp),
            primary_apn: first_lane.map_or(PrimaryActivation::Legacy, |(_, _, feature)| feature),
            choice,
            markers,
            alias,
            epoch: before.filter(|_| before == after),
        })
    }
}
