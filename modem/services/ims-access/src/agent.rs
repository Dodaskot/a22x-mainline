// SPDX-License-Identifier: GPL-2.0-or-later
//! One SIM's registration owner. Every call returns at once: poll() moves
//! packets and timers, the three lookups only hand out prepared values.
use crate::{
    agreement::{server_list, Client, Server},
    digest::{Challenge, Digest},
    equipment::{self, Equipment, Progress},
    esp::{self, Esp, Payload},
    identity::{self, Answer, Keys, Receipt},
    link::{Association, Link, Way},
    request::{without_body, Identity, Leg, Line, Tx, Verify},
    secret::{Secret, Sensitive},
    sip,
    stream::{Event, Inbound, OPEN_TICK_NS},
    Entropy, Error, Fault, Net, Result, Socket,
};
use a22x_ims_worker::session::{EquipmentError, RadioGeneration};
use std::{
    collections::VecDeque,
    net::Ipv6Addr,
    os::fd::{OwnedFd, RawFd},
};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;
/// ims.py: 4 s per unprotected or refresh offer, 6 s per protected request.
const OFFER_NS: u64 = 4 * SECOND;
const PROTECTED_NS: u64 = 6 * SECOND;
const ATTEMPTS: u8 = 3;
/// Report the last timeout just before the dispatcher's own timer. That one
/// cannot tell a silent network from an unknown local delivery, and fences
/// the bearer until it changes. ims.py tries again after its backoff.
const MARGIN_NS: u64 = 250 * MS;
/// The dispatcher's bounds for a complete exchange.
const INITIAL_NS: u64 = 64 * SECOND;
const RENEWAL_NS: u64 = 32 * SECOND;
const IMSI_NS: u64 = 3 * SECOND;
const SIM_NS: u64 = 8 * SECOND;
const ACCESS_NS: u64 = 250 * MS;
const REPLY_TICK_NS: u64 = 20 * MS;
/// Old associations stay for the transactions which began on them. The
/// scheduler retires its end after 32 s or with the old lease. Ours has to
/// outlive it, because a write to a closed pair is an unknown effect there.
const OVERLAP_NS: u64 = 34 * SECOND;
const OVERRUN_NS: u64 = 2 * SECOND;
/// All of ims.py's attempts have to fit into the shutdown of the service.
const LEAVE_NS: u64 = 45 * SECOND;
const RETRY_S: [u64; 6] = [30, 60, 120, 300, 600, 900];
const PACKETS: usize = 32;
const NOTES: usize = 32;
/// ims.py puts the access network value in front of exactly these lines,
/// which only the first INVITE of an outgoing call has.
const INVITE_MARK: &str = "\r\nSupported: 100rel,timer\r\nSession-Expires: 1800\r\n";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Clock {
    /// CLOCK_BOOTTIME, like every deadline here.
    pub boot_ns: u64,
    /// CLOCK_MONOTONIC, only to notice a suspend during the quiet interval.
    pub mono_ns: u64,
}

pub enum Query<'a> {
    /// 0a02 GET on this SIM's port.
    Identity,
    /// 0a03 GET, always on the first port. The module answers in ims_me.
    Equipment,
    /// 1618 GET on this SIM's port.
    Cell,
    /// 0509: the SIM's AUTHENTICATE.
    Challenge {
        rand: &'a [u8; 16],
        autn: &'a [u8; 16],
    },
    /// 1608 SET: the modem no longer has an IMS registration. Only after the
    /// worker, whose dispatcher normally reports this, has ended.
    Detached,
    /// 1611: the IMS application is idle.
    Idle,
}

/// Queries with an answer in the module's reply ring.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reply {
    Identity,
    Cell,
    Challenge,
}

/// The MM transport. It stays the only writer of modem commands, and only
/// returns replies which arrived after the matching query was written.
pub trait Modem {
    /// False if the port is busy now. Nothing was written in that case.
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault>;
    fn reply(&mut self, reply: Reply) -> Option<Sensitive>;
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault>;
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError>;
}

/// Public constants of the line, from the resolved home network.
pub struct Config {
    pub home: String,
    pub domain: String,
    pub policy: sip::VoicePolicy,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Initial,
    Refresh,
    Withdraw,
}

pub struct Ask {
    pub kind: Kind,
    pub expires: u32,
    pub local: Ipv6Addr,
    pub primary: Ipv6Addr,
    pub backup: Option<Ipv6Addr>,
}

pub struct Offer {
    pub user: String,
    pub call: String,
    pub primary: u64,
    pub backup: Option<u64>,
}

pub struct Begin {
    pub sequence: u32,
    pub branch: u64,
    pub offer: Option<Offer>,
}

pub struct Protected {
    pub route: u64,
    pub sequence: u32,
    pub branch: u64,
    pub client: u16,
    pub proxy: u16,
    pub server: String,
}

pub struct Record {
    pub bytes: Vec<u8>,
    /// The scheduler's end of a new path, with its first request.
    pub channel: Option<OwnedFd>,
}

/// Fixed, anonymous progress labels for the service journal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Note {
    Identity(bool),
    Equipment(Equipment),
    Offer,
    Challenge,
    Resync,
    Agreed,
    Refused(Error),
    Access(bool),
    Status(u16),
    Timeout,
    Registered(u32),
    Withdrawn,
}

enum Prepare {
    Identity { until_ns: u64, sent: bool },
    Equipment(equipment::Reader),
    Ready,
    Failed { retry_ns: u64 },
}

/// The SIM works on one challenge at a time. A cancelled one is consumed
/// before the next starts, and its keys are never adopted.
struct Pending {
    exchange: u64,
    until_ns: u64,
}

enum Wait {
    /// Until the modem port is free.
    Submit,
    Sim,
    /// A fresh challenge after AUTS.
    Network(Tx),
}

struct Keying {
    /// The first 401, held back from the dispatcher until we can answer it.
    held: String,
    challenge: Challenge,
    verify: String,
    server: Server,
    since_ns: u64,
    wait: Wait,
}

enum Stage {
    Offer,
    Keying(Box<Keying>),
    /// The dispatcher has the 401. None if the challenge has no answer.
    Handoff(Option<(u64, Tx)>),
    Protected(u64, Tx),
}

struct Exchange {
    serial: u64,
    kind: Kind,
    expires: u32,
    /// The path of the offer, and for a renewal of every refusal.
    path: u64,
    backup: Option<u64>,
    client: Client,
    offer: Tx,
    stage: Stage,
    resynced: bool,
    /// The last attempt of the current leg has had its time.
    until_ns: u64,
    /// The dispatcher gives up the complete exchange shortly after this.
    end_ns: u64,
}

/// A withdrawal which this owner drives by itself. The dispatcher only
/// knows the one over the current association, and only while it runs.
struct Leaving {
    attempts: u8,
    next_ns: u64,
    limit_ns: u64,
    /// The last try, over a fresh association from this client port.
    fresh: Option<u16>,
    /// The worker is gone, so nothing follows.
    stop: bool,
    /// Reports to the modem which are still due at the very end.
    reports: u8,
}

#[derive(Default)]
struct Cell {
    /// A written query without its answer. A timeout does not clear it,
    /// otherwise the late answer would describe a later request.
    outstanding: bool,
    until_ns: Option<u64>,
}

pub struct Agent {
    line: Line,
    net: Box<dyn Net>,
    entropy: Box<dyn Entropy>,
    user: Option<Sensitive>,
    equipment: Option<Sensitive>,
    prepare: Prepare,
    failures: usize,
    ready: bool,
    registration: Option<Identity>,
    current: Option<u64>,
    lease_ns: u64,
    exchange: Option<Exchange>,
    leaving: Option<Leaving>,
    serial: u64,
    links: Vec<Link>,
    next_link: u64,
    esp: Option<(Ipv6Addr, Ipv6Addr, Box<dyn Socket>)>,
    sim: Option<Pending>,
    cell: Cell,
    lte: Option<bool>,
    notes: VecDeque<Note>,
    now_ns: u64,
    next_ns: Option<u64>,
    revoked: bool,
    buffer: Box<[u8]>,
}

impl Agent {
    pub fn new(config: Config, net: Box<dyn Net>, entropy: Box<dyn Entropy>, now_ns: u64) -> Self {
        Self {
            line: Line {
                home: config.home,
                domain: config.domain,
                policy: config.policy,
            },
            net,
            entropy,
            user: None,
            equipment: None,
            prepare: Prepare::Identity {
                until_ns: now_ns.saturating_add(IMSI_NS),
                sent: false,
            },
            failures: 0,
            ready: false,
            registration: None,
            current: None,
            lease_ns: 0,
            exchange: None,
            leaving: None,
            serial: 0,
            links: Vec::new(),
            next_link: 1,
            esp: None,
            sim: None,
            cell: Cell::default(),
            lte: None,
            notes: VecDeque::new(),
            now_ns,
            next_ns: Some(now_ns),
            revoked: false,
            buffer: vec![0; 65_536].into(),
        }
    }

    /// The scheduler may offer its bearer to the registration worker. Before
    /// this the first REGISTER could not be composed yet. It never goes back,
    /// because a running worker still needs samples for its cleanup.
    pub fn ready(&self) -> bool {
        !self.revoked && self.ready
    }

    pub fn note(&mut self) -> Option<Note> {
        self.notes.pop_front()
    }

    fn tell(&mut self, note: Note) {
        if self.notes.len() < NOTES {
            self.notes.push_back(note);
        }
    }

    /// The SIM or the worker behind this registration is gone. Keys are
    /// zeroed and every path is closed. Only a new Agent can register again.
    pub fn revoke(&mut self) {
        self.revoked = true;
        self.leaving = None;
        self.exchange = None;
        self.current = None;
        self.registration = None;
        self.links.clear();
        self.esp = None;
        self.user = None;
        self.equipment = None;
        self.ready = false;
        self.next_ns = None;
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.next_ns
    }

    pub fn fds(&self) -> Vec<RawFd> {
        let mut out: Vec<_> = self.esp.iter().map(|e| e.2.fd()).collect();
        for link in self.links.iter().filter(|l| !l.gone) {
            out.push(link.fd());
            match &link.way {
                Way::Offer(socket) => out.extend(socket.iter().map(|s| s.fd())),
                Way::Protected(a) => a.inbound.fds(&mut out),
            }
        }
        out
    }

    fn link(&mut self, id: u64) -> Option<&mut Link> {
        self.links.iter_mut().find(|l| l.id == id)
    }

    fn open_link(&mut self, peer: Ipv6Addr, way: Way) -> Result<u64> {
        let id = self.next_link;
        self.links
            .push(Link::new(id, peer, way).map_err(|_| Error::Io)?);
        self.next_link += 1;
        Ok(id)
    }

    fn branch(&mut self, other: Option<u64>) -> Result<u64> {
        let branch = self.entropy.word()? >> 16;
        Ok(if other == Some(branch) {
            branch ^ 1
        } else {
            branch
        })
    }

    /// Two fresh SPIs, unused by any association which is still open.
    fn client(&mut self, port_c: u16) -> Result<Client> {
        let mut spi = [0; 2];
        for i in 0..2 {
            for _ in 0..16 {
                let value = 0x1_0000 + (self.entropy.word()? % 0x7fff_0001) as u32;
                let packet = value.to_be_bytes();
                let used = self.links.iter().any(|l| l.owns(&packet));
                if !used && value != spi[0] {
                    spi[i] = value;
                    break;
                }
            }
        }
        if spi.contains(&0) {
            return Err(Error::Refused);
        }
        Ok(Client {
            spi_c: spi[0],
            spi_s: spi[1],
            port_c,
            port_s: self.line.policy.server,
        })
    }
}

// Lookups from the dispatcher. Only local state, no socket and no modem.
impl Agent {
    /// Compose the next offer. A new exchange replaces an unfinished one,
    /// whose sequence numbers stay consumed.
    pub fn begin(&mut self, ask: &Ask) -> Result<Begin> {
        if self.revoked || (ask.kind == Kind::Withdraw) != (ask.expires == 0) {
            return Err(Error::Stale);
        }
        // A new registration replaces the binding which was left over.
        self.leaving = None;
        self.start_exchange(ask)
    }

    fn start_exchange(&mut self, ask: &Ask) -> Result<Begin> {
        self.drop_exchange();
        match ask.kind {
            Kind::Initial => self.begin_initial(ask),
            Kind::Refresh | Kind::Withdraw => self.begin_renewal(ask),
        }
    }

    /// The worker stops. Remove a binding which the network may still have,
    /// over its own association first. Call this until it returns false. The
    /// owner is revoked then, at the latest after LEAVE_NS.
    pub fn withdraw(&mut self) -> bool {
        if self.revoked {
            return false;
        }
        if let Some(leaving) = &mut self.leaving {
            leaving.stop = true;
            return true;
        }
        if let Some(Exchange {
            kind: Kind::Initial,
            stage: Stage::Protected(route, _),
            ..
        }) = &self.exchange
        {
            // Its answer can still be on the way.
            self.current = Some(*route);
            self.exchange = None;
        }
        self.leaving = Some(self.leaving(true));
        if self.registration.is_none() {
            // Nothing was ever announced to the network or to the modem.
            self.revoke();
            return false;
        }
        if self.exchange.as_ref().is_none_or(|x| x.expires != 0) && !self.restart(None) {
            self.drop_exchange();
        }
        self.next_ns = Some(self.now_ns);
        true
    }

    fn leaving(&self, stop: bool) -> Leaving {
        Leaving {
            attempts: 0,
            next_ns: self.now_ns,
            limit_ns: self.now_ns.saturating_add(LEAVE_NS),
            fresh: None,
            stop,
            reports: 2,
        }
    }

    fn restart(&mut self, fresh: Option<u16>) -> bool {
        let Some(identity) = &self.registration else {
            return false;
        };
        let mut peers = identity.advertised.iter().copied();
        let Some(primary) = peers.next() else {
            return false;
        };
        let ask = Ask {
            kind: match fresh {
                Some(_) => Kind::Initial,
                None => Kind::Withdraw,
            },
            expires: 0,
            local: identity.local,
            primary,
            backup: peers.next(),
        };
        if let Some(leaving) = &mut self.leaving {
            leaving.fresh = fresh;
            (leaving.attempts, leaving.next_ns) = (0, self.now_ns);
        }
        self.start_exchange(&ask).is_ok()
    }

    /// The network part is over. Without a worker the modem still has to
    /// hear about it, in the order of ims.py: first 1608, then 1611.
    fn left(&mut self, modem: &mut dyn Modem) {
        let now = self.now_ns;
        self.drop_exchange();
        self.current = None;
        self.links.clear();
        self.esp = None;
        let Some(leaving) = self.leaving.as_mut().filter(|l| l.stop) else {
            self.leaving = None;
            return;
        };
        while leaving.reports > 0 && now < leaving.limit_ns + 2 * SECOND {
            let query = if leaving.reports == 2 {
                Query::Detached
            } else {
                Query::Idle
            };
            match modem.submit(&query) {
                Ok(false) => return self.wake(now + REPLY_TICK_NS),
                _ => leaving.reports -= 1,
            }
        }
        self.revoke();
    }

    /// The dispatcher's part of one withdrawal: attempts and path changes.
    fn leave(&mut self, modem: &mut dyn Modem) {
        let now = self.now_ns;
        let Some(leaving) = &mut self.leaving else {
            return;
        };
        if now >= leaving.limit_ns {
            return self.left(modem);
        }
        let fresh = leaving.fresh;
        let Some(x) = &mut self.exchange else {
            if !leaving.stop && fresh.is_none() && now < leaving.next_ns {
                let at = leaving.next_ns;
                return self.wake(at);
            }
            // Withdrawn, or refused on the old association.
            let port = self
                .current
                .filter(|_| fresh.is_none())
                .and_then(|id| self.link(id)?.association().map(|a| a.client.port_c));
            if port.is_none() || !self.restart(port) {
                self.left(modem);
            }
            return;
        };
        if let Stage::Handoff(ready) = &mut x.stage {
            match ready.take() {
                Some((route, tx)) => {
                    x.stage = Stage::Protected(route, tx);
                    (leaving.attempts, leaving.next_ns) = (0, now);
                }
                None => {
                    self.exchange = None;
                    return self.wake(now);
                }
            }
        }
        if now < leaving.next_ns {
            let at = leaving.next_ns;
            return self.wake(at);
        }
        let (mut path, interval) = match &x.stage {
            Stage::Protected(route, _) => (*route, PROTECTED_NS),
            _ => (x.path, OFFER_NS),
        };
        if leaving.attempts == ATTEMPTS {
            match x.backup.take().filter(|_| matches!(x.stage, Stage::Offer)) {
                Some(backup) => {
                    let old = std::mem::replace(&mut x.path, backup);
                    path = backup;
                    leaving.attempts = 0;
                    self.links.retain(|l| l.id != old);
                }
                None if matches!(x.stage, Stage::Keying(_)) => return,
                None => {
                    self.exchange = None;
                    return self.wake(now);
                }
            }
        }
        if !self.transmit_register(path, modem) {
            return;
        }
        if let Some(leaving) = &mut self.leaving {
            leaving.attempts += 1;
            leaving.next_ns = now + interval;
            self.wake(now + interval);
        }
    }

    fn begin_initial(&mut self, ask: &Ask) -> Result<Begin> {
        // Whatever is left belongs to a registration which has ended.
        self.current = None;
        self.links.clear();
        self.esp = None;
        let user = self.user.as_ref().ok_or(Error::Identity)?;
        let user = user.text().to_owned();
        let call = format!("{:x}@a22x", self.entropy.word()?);
        let tag = format!("{:x}", self.entropy.word()? >> 32);
        let mut identity = Identity {
            local: ask.local,
            advertised: std::iter::once(ask.primary).chain(ask.backup).collect(),
            call: call.clone(),
            tag,
            sequence: 0,
        };
        let port = self.leaving.as_ref().and_then(|l| l.fresh);
        let client = self.client(port.unwrap_or(self.line.policy.client))?;
        let branch = self.branch(None)?;
        let offer = Leg {
            line: &self.line,
            identity: &mut identity,
            user: &user,
            client,
            expires: ask.expires,
            branch,
        }
        .offer()?;
        let primary = self.open_link(ask.primary, Way::Offer(None))?;
        let backup = ask
            .backup
            .map(|peer| self.open_link(peer, Way::Offer(None)))
            .transpose()?;
        self.registration = Some(identity);
        let begin = Begin {
            sequence: offer.sequence,
            branch,
            offer: Some(Offer {
                user,
                call,
                primary,
                backup,
            }),
        };
        self.start(ask, primary, backup, client, offer, INITIAL_NS);
        Ok(begin)
    }

    fn begin_renewal(&mut self, ask: &Ask) -> Result<Begin> {
        let path = self.current.ok_or(Error::Stale)?;
        let old = self
            .link(path)
            .and_then(Link::association)
            .ok_or(Error::Stale)?
            .client
            .port_c;
        // TS 33.203 §7.4: a new client port, the server port stays.
        let port = self
            .line
            .policy
            .next_client(old)
            .map_err(|_| Error::Refused)?;
        let client = self.client(port)?;
        let branch = self.branch(None)?;
        let offer = self.protected_request(path, client, ask.expires, branch)?;
        let begin = Begin {
            sequence: offer.sequence,
            branch,
            offer: None,
        };
        self.start(ask, path, None, client, offer, RENEWAL_NS);
        Ok(begin)
    }

    fn start(
        &mut self,
        ask: &Ask,
        path: u64,
        backup: Option<u64>,
        client: Client,
        offer: Tx,
        limit_ns: u64,
    ) {
        self.serial += 1;
        let end_ns = self.now_ns.saturating_add(limit_ns - SECOND);
        self.exchange = Some(Exchange {
            serial: self.serial,
            kind: ask.kind,
            expires: ask.expires,
            path,
            backup,
            client,
            offer,
            stage: Stage::Offer,
            resynced: false,
            until_ns: end_ns,
            end_ns,
        });
        self.next_ns = Some(self.now_ns);
        self.tell(Note::Offer);
    }

    /// Sign with the association of this path and count its nonce up.
    fn protected_request(
        &mut self,
        path: u64,
        client: Client,
        expires: u32,
        branch: u64,
    ) -> Result<Tx> {
        let cnonce = self.entropy.word()?;
        let user = self.user.as_ref().ok_or(Error::Identity)?;
        let identity = self.registration.as_mut().ok_or(Error::Stale)?;
        let link = self
            .links
            .iter_mut()
            .find(|l| l.id == path)
            .ok_or(Error::Stale)?;
        let peer = link.peer;
        let a = link.association().ok_or(Error::Stale)?;
        a.count = a.count.checked_add(1).ok_or(Error::Refused)?;
        let authorization = Digest {
            user: &self.line.private(user.text()),
            realm: &a.realm,
            nonce: &a.nonce,
            uri: &self.line.uri(),
            count: a.count,
            client: cnonce,
        }
        .register(&a.res, None);
        Leg {
            line: &self.line,
            identity,
            user: user.text(),
            client,
            expires,
            branch,
        }
        .build(
            Some(Verify {
                peer,
                server: &a.verify,
                equipment: self.equipment.as_ref().map(Sensitive::text),
            }),
            authorization,
        )
    }

    /// The associations which the released 401 stands for.
    pub fn protected(&mut self, peer: Ipv6Addr, client: u16) -> Result<Protected> {
        let x = self.exchange.as_ref().ok_or(Error::Stale)?;
        let Stage::Handoff(Some((route, tx))) = &x.stage else {
            return Err(Error::Refused);
        };
        let (route, sequence, branch) = (*route, tx.sequence, tx.branch);
        if client != x.client.port_c {
            return Err(Error::Stale);
        }
        let link = self.link(route).filter(|l| l.peer == peer);
        let a = link.and_then(Link::association).ok_or(Error::Stale)?;
        Ok(Protected {
            route,
            sequence,
            branch,
            client,
            proxy: a.server.port_s,
            server: a.verify.clone(),
        })
    }

    /// One attempt of the dispatcher on this path. The scheduler writes the
    /// returned bytes to its own end, and poll() then sends the request.
    pub fn datagram(&mut self, path: u64, attempt: u8) -> Result<Record> {
        if !(1..=ATTEMPTS).contains(&attempt) {
            return Err(Error::Stale);
        }
        let now = self.now_ns;
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let mut left = None;
        if matches!(&x.stage, Stage::Handoff(Some((id, _))) if *id == path) {
            let Stage::Handoff(Some((id, tx))) =
                std::mem::replace(&mut x.stage, Stage::Handoff(None))
            else {
                return Err(Error::Stale);
            };
            x.stage = Stage::Protected(id, tx);
        }
        let (tx, interval) = match &x.stage {
            Stage::Offer | Stage::Keying(_) if path == x.path => (&x.offer, OFFER_NS),
            // The primary stayed silent for three attempts.
            Stage::Offer if Some(path) == x.backup => {
                left = Some(std::mem::replace(&mut x.path, path));
                x.backup = None;
                (&x.offer, OFFER_NS)
            }
            Stage::Protected(id, tx) if *id == path => (tx, PROTECTED_NS),
            _ => return Err(Error::Stale),
        };
        let bytes = tx.text().to_vec();
        if attempt == ATTEMPTS {
            x.until_ns = x.until_ns.min(now + interval - MARGIN_NS);
        }
        if let Some(old) = left {
            // Both proxies need local port 5060, one after the other.
            x.until_ns = x.end_ns;
            self.links.retain(|l| l.id != old);
        }
        let link = self.link(path).ok_or(Error::Stale)?;
        let channel = link.take_remote();
        if channel.is_some() != (attempt == 1 && !matches!(self.current, Some(id) if id == path)) {
            return Err(Error::Stale);
        }
        self.next_ns = Some(now);
        Ok(Record { bytes, channel })
    }

    /// The next local end of an incoming stream on this path, if any.
    pub fn stream(&mut self) -> Option<(u64, Event)> {
        let id = self.current?;
        let event = self.link(id)?.association()?.inbound.take()?;
        Some((id, event))
    }
}

impl Agent {
    /// Move packets, replies and timers. lte is the packet state of this SIM
    /// in the caller's current sample, None if there is none right now.
    pub fn poll(&mut self, clock: Clock, lte: Option<bool>, modem: &mut dyn Modem) {
        let now = clock.boot_ns;
        if self.revoked || now < self.now_ns {
            return;
        }
        self.now_ns = now;
        self.lte = lte;
        self.next_ns = None;
        self.prepare(clock, modem);
        self.receive_esp();
        self.receive_offer();
        self.keying(modem);
        for i in 0..self.links.len() {
            self.links[i].collect(&mut self.buffer);
            self.transmit(i, modem);
        }
        self.streams();
        self.timers();
        self.leave(modem);
        if self.revoked {
            return;
        }
        let mut blocked = false;
        for link in &mut self.links {
            link.flush();
            blocked |= link.blocked();
        }
        if blocked {
            self.wake(now + REPLY_TICK_NS);
        }
        self.links.retain(|l| l.until_ns.is_none_or(|t| now < t));
    }

    fn wake(&mut self, at: u64) {
        self.next_ns = Some(self.next_ns.map_or(at, |t| t.min(at)));
    }

    fn prepare(&mut self, clock: Clock, modem: &mut dyn Modem) {
        let now = self.now_ns;
        loop {
            match &mut self.prepare {
                Prepare::Ready => return,
                Prepare::Failed { retry_ns } => {
                    let at = *retry_ns;
                    if now < at {
                        return self.wake(at);
                    }
                    self.prepare = if self.user.is_some() {
                        Prepare::Equipment(equipment::Reader::new())
                    } else {
                        Prepare::Identity {
                            until_ns: now.saturating_add(IMSI_NS),
                            sent: false,
                        }
                    };
                }
                Prepare::Identity { until_ns, sent } => {
                    let (mut result, limit) = (None, *until_ns);
                    if !*sent {
                        match modem.submit(&Query::Identity) {
                            Ok(written) => *sent = written,
                            Err(_) => result = Some(Err(Error::Identity)),
                        }
                    } else if let Some(reply) = modem.reply(Reply::Identity) {
                        // The line was selected by this home network. Any
                        // other card here means that the line has changed.
                        result = Some(identity::imsi(&reply).and_then(|id| {
                            id.text()
                                .starts_with(&self.line.home)
                                .then_some(id)
                                .ok_or(Error::Identity)
                        }));
                    }
                    match result {
                        Some(Ok(user)) => {
                            self.user = Some(user);
                            self.prepare = Prepare::Equipment(equipment::Reader::new());
                            self.tell(Note::Identity(true));
                        }
                        None if now < limit => return self.wake(now + REPLY_TICK_NS),
                        _ => {
                            self.tell(Note::Identity(false));
                            return self.postpone();
                        }
                    }
                }
                Prepare::Equipment(reader) => match reader.poll(modem, clock) {
                    Progress::Until(at) => return self.wake(at),
                    Progress::Done(result, value) => {
                        self.tell(Note::Equipment(result));
                        self.equipment = value;
                        if result == Equipment::Changed {
                            return self.postpone();
                        }
                        self.prepare = Prepare::Ready;
                        self.ready = true;
                        self.failures = 0;
                    }
                },
            }
        }
    }

    fn postpone(&mut self) {
        let delay = RETRY_S[self.failures.min(RETRY_S.len() - 1)];
        self.failures += 1;
        let retry_ns = self.now_ns.saturating_add(delay * SECOND);
        self.prepare = Prepare::Failed { retry_ns };
        self.wake(retry_ns);
    }

    fn receive_esp(&mut self) {
        for _ in 0..PACKETS {
            let Some((_, _, socket)) = &mut self.esp else {
                return;
            };
            // A pending network error is not a failure. Timers decide that.
            let n = match socket.recv(&mut self.buffer) {
                Ok(Some(n)) => n,
                Ok(None) => return,
                Err(_) => return self.wake(self.now_ns + REPLY_TICK_NS),
            };
            let packet = &self.buffer[..n];
            let now = self.now_ns;
            let Some(link) = self.links.iter_mut().find(|l| l.owns(packet)) else {
                continue;
            };
            let id = link.id;
            let Some(a) = link.association() else {
                continue;
            };
            let (spi_s, ports) = (a.client.spi_s, (a.server.port_c, a.client.port_s));
            let text = match a.esp.open(packet, |spi, segment| {
                spi == spi_s && segment_matches(segment, ports)
            }) {
                Some(Payload::Udp(bytes)) => String::from_utf8_lossy(bytes).into_owned(),
                Some(Payload::Tcp(segment)) => {
                    if a.inbound.segment(now, segment) {
                        let (local, peer) = match &self.esp {
                            Some((local, peer, _)) => (*local, *peer),
                            None => return,
                        };
                        a.inbound
                            .opened(now, self.net.stream(local, peer, a.client.port_s));
                    }
                    continue;
                }
                None => continue,
            };
            self.incoming(id, &text);
        }
        // More can be queued than one turn should take.
        self.wake(self.now_ns);
    }

    fn receive_offer(&mut self) {
        let Some(path) = self.exchange.as_ref().map(|x| x.path) else {
            return;
        };
        for _ in 0..PACKETS {
            let Some(link) = self.links.iter_mut().find(|l| l.id == path) else {
                return;
            };
            let Way::Offer(Some(socket)) = &mut link.way else {
                return;
            };
            let n = match socket.recv(&mut self.buffer) {
                Ok(Some(n)) => n,
                Ok(None) => return,
                Err(_) => return self.wake(self.now_ns + REPLY_TICK_NS),
            };
            let text = String::from_utf8_lossy(&self.buffer[..n]).into_owned();
            self.incoming(path, &text);
        }
    }

    fn incoming(&mut self, id: u64, text: &str) {
        let register = sip::status(text) != 0
            && sip::header(text, "CSeq").split_ascii_whitespace().nth(1) == Some("REGISTER");
        if register {
            // Provisional, late and foreign ones belong to no transaction.
            if sip::status(text) >= 200 {
                self.registration_final(id, text);
            }
            return;
        }
        // Only a REGISTER answer is usable on a path without a grant.
        if let Some(link) = self.link(id) {
            if matches!(link.way, Way::Protected(_)) {
                link.deliver(text);
            }
        }
    }

    fn registration_final(&mut self, id: u64, text: &str) {
        let Some(x) = &self.exchange else { return };
        let status = sip::status(text);
        match &x.stage {
            Stage::Offer if id == x.path && x.offer.matches(text) => {
                self.tell(Note::Status(status));
                match status {
                    401 => self.challenge(text, false),
                    _ => self.conclude(id, status, text),
                }
            }
            Stage::Keying(k) if id == x.path => {
                if matches!(&k.wait, Wait::Network(tx) if tx.matches(text)) {
                    self.tell(Note::Status(status));
                    if status == 401 {
                        self.challenge(text, true);
                    } else {
                        self.release(Err(Error::Challenge));
                    }
                }
            }
            Stage::Protected(route, tx) if tx.matches(text) => {
                // SM12 succeeds on the new association. A refusal of the
                // authenticated renewal arrives on the existing one.
                let expected = if status == 200 || x.kind == Kind::Initial {
                    *route
                } else {
                    x.path
                };
                if id == expected {
                    self.tell(Note::Status(status));
                    self.conclude(id, status, text);
                }
            }
            _ => {}
        }
    }

    fn challenge(&mut self, text: &str, fresh: bool) {
        let now = self.now_ns;
        let parsed = Challenge::parse(sip::header(text, "WWW-Authenticate")).and_then(|c| {
            let list = server_list(text)?;
            let server = Server::parse(&list)?;
            Ok((c, list, server))
        });
        let held = without_body(text).unwrap_or_default();
        let Some(x) = &mut self.exchange else { return };
        match parsed {
            Ok((challenge, verify, server)) => {
                // After a resynchronization the dispatcher still waits for
                // the answer to its own request, so the first 401 is kept.
                let held = match &mut x.stage {
                    Stage::Keying(k) if fresh => std::mem::take(&mut k.held),
                    _ => held,
                };
                x.stage = Stage::Keying(Box::new(Keying {
                    held,
                    challenge,
                    verify,
                    server,
                    since_ns: now,
                    wait: Wait::Submit,
                }));
                self.tell(Note::Challenge);
            }
            Err(error) => {
                if !fresh {
                    x.stage = Stage::Handoff(None);
                    let path = x.path;
                    self.tell(Note::Refused(error));
                    if let Some(link) = self.link(path) {
                        link.deliver(&held);
                    }
                } else {
                    self.release(Err(error));
                }
            }
        }
    }

    /// Drive the SIM operation, also one which nobody waits for any more.
    fn keying(&mut self, modem: &mut dyn Modem) {
        let now = self.now_ns;
        let mut answer = None;
        if let Some(pending) = &self.sim {
            let reply = modem.reply(Reply::Challenge);
            if reply.is_none() && now < pending.until_ns {
                self.wake(now + REPLY_TICK_NS);
            } else {
                let result = reply.map_or(Err(Error::Sim), |r| identity::aka(&r));
                let serial = pending.exchange;
                self.sim = None;
                answer = Some((serial, result));
            }
        }
        let Some(x) = &mut self.exchange else { return };
        let serial = x.serial;
        let Stage::Keying(k) = &mut x.stage else {
            return;
        };
        match (&k.wait, answer) {
            (Wait::Submit, _) if self.sim.is_none() => {
                let query = Query::Challenge {
                    rand: &k.challenge.rand,
                    autn: &k.challenge.autn,
                };
                match modem.submit(&query) {
                    Ok(true) => {
                        k.wait = Wait::Sim;
                        self.sim = Some(Pending {
                            exchange: serial,
                            until_ns: now + SIM_NS,
                        });
                    }
                    Ok(false) if now < k.since_ns + SIM_NS => {}
                    _ => return self.release(Err(Error::Sim)),
                }
                self.wake(now + REPLY_TICK_NS);
            }
            (Wait::Submit, _) => self.wake(now + REPLY_TICK_NS),
            (Wait::Sim, Some((id, result))) if id == serial => match result {
                Ok(Answer::Keys(keys)) => {
                    let ready = self.agree(keys);
                    self.release(ready);
                }
                Ok(Answer::Auts(auts)) if !x.resynced => {
                    x.resynced = true;
                    if let Err(error) = self.resync(&auts) {
                        self.release(Err(error));
                    }
                }
                Ok(Answer::Auts(_)) | Err(_) => self.release(Err(Error::Sim)),
            },
            _ => {}
        }
    }

    /// RFC 3310 §3.4: report AUTS, so that the network skips ahead and sends
    /// a usable challenge. The request goes out on the same path.
    fn resync(&mut self, auts: &Secret<14>) -> Result<()> {
        let branch = self.branch(self.exchange.as_ref().map(|x| x.offer.branch))?;
        let cnonce = self.entropy.word()?;
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let path = x.path;
        let link = self.links.iter_mut().find(|l| l.id == path);
        let link = link.ok_or(Error::Stale)?;
        let peer = link.peer;
        let user = self.user.as_ref().ok_or(Error::Identity)?;
        let Stage::Keying(k) = &mut x.stage else {
            return Err(Error::Stale);
        };
        let authorization = Digest {
            user: &self.line.private(user.text()),
            realm: &k.challenge.realm,
            nonce: &k.challenge.nonce,
            uri: &self.line.uri(),
            count: 1,
            client: cnonce,
        }
        .register(b"", Some(auts));
        let verify = link.association().map(|a| Verify {
            peer,
            server: &a.verify,
            equipment: self.equipment.as_ref().map(Sensitive::text),
        });
        let mut tx = Leg {
            line: &self.line,
            identity: self.registration.as_mut().ok_or(Error::Stale)?,
            user: user.text(),
            client: x.client,
            expires: x.expires,
            branch,
        }
        .build(verify, authorization)?;
        tx.access = Some(None);
        let text = tx.text();
        k.wait = Wait::Network(tx);
        self.tell(Note::Resync);
        self.send(path, &text);
        Ok(())
    }

    /// Derive the new associations and the request which proves them.
    fn agree(&mut self, keys: Keys) -> Result<(u64, Tx)> {
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let Stage::Keying(k) = &mut x.stage else {
            return Err(Error::Stale);
        };
        let (path, client, expires, offered) = (x.path, x.client, x.expires, x.offer.branch);
        let server = Server { ..k.server };
        let association = Association {
            client,
            esp: Esp::new(server.integrity, &keys.ik, [client.spi_c, client.spi_s]),
            server,
            verify: std::mem::take(&mut k.verify),
            realm: std::mem::take(&mut k.challenge.realm),
            nonce: std::mem::take(&mut k.challenge.nonce),
            res: keys.res,
            count: 0,
            inbound: Inbound::new(),
        };
        let peer = self.link(path).ok_or(Error::Stale)?.peer;
        let local = self.registration.as_ref().ok_or(Error::Stale)?.local;
        if self
            .esp
            .as_ref()
            .is_none_or(|e| (e.0, e.1) != (local, peer))
        {
            let socket = self.net.esp(local, peer).map_err(|_| Error::Io)?;
            self.esp = Some((local, peer, socket));
        }
        let route = self.open_link(peer, Way::Protected(Box::new(association)))?;
        let branch = self.branch(Some(offered))?;
        match self.protected_request(route, client, expires, branch) {
            Ok(tx) => Ok((route, tx)),
            Err(error) => {
                self.links.retain(|l| l.id != route);
                Err(error)
            }
        }
    }

    /// Let the dispatcher see the challenge. Without keys it then gets a
    /// definite refusal, so the worker applies its normal backoff.
    fn release(&mut self, ready: Result<(u64, Tx)>) {
        self.tell(match &ready {
            Ok(_) => Note::Agreed,
            Err(error) => Note::Refused(*error),
        });
        let Some(x) = &mut self.exchange else { return };
        let path = x.path;
        let Stage::Keying(k) = std::mem::replace(&mut x.stage, Stage::Handoff(ready.ok())) else {
            return;
        };
        // The unprotected port closes with the challenge, as in ims.py.
        if let Some(link) = self.link(path) {
            link.deliver(&k.held);
            if let Way::Offer(socket) = &mut link.way {
                *socket = None;
            }
        }
        if let Some(x) = &mut self.exchange {
            x.until_ns = x.end_ns;
        }
    }

    /// Give the final to the dispatcher. A positive answer without a usable
    /// grant becomes a refusal, otherwise its parser would stop the service.
    fn conclude(&mut self, id: u64, status: u16, text: &str) {
        let now = self.now_ns;
        let Some(x) = self.exchange.take() else {
            return;
        };
        let (tx, route) = match &x.stage {
            Stage::Protected(route, tx) => (tx, Some(*route)),
            _ => (&x.offer, None),
        };
        let metadata = tx.metadata.text();
        let mut answer = without_body(text);
        let mut lifetime = None;
        if status == 200 {
            lifetime = match x.kind {
                // Nothing can be granted without a challenge.
                Kind::Initial if route.is_none() => None,
                _ if x.expires == 0 => {
                    sip::binding_lifetime(text, sip::header(metadata, "Contact"), 0).ok()
                }
                _ => answer
                    .as_deref()
                    .and_then(|r| sip::registered_fields(metadata, r).ok())
                    .map(|f| f.lifetime),
            };
            if lifetime.is_none() {
                answer = Some(tx.local_failure(500, "Unusable Grant"));
            }
        }
        // Refusals of a protected renewal count on the previous path only.
        let target = match (lifetime, route) {
            (None, Some(_)) if x.kind != Kind::Initial => x.path,
            _ => id,
        };
        if let (Some(link), Some(answer)) = (self.link(target), answer) {
            link.deliver(&answer);
        }
        let Some(lifetime) = lifetime else {
            self.finish_failed(x.kind, route);
            return;
        };
        if x.expires == 0 {
            self.current = None;
            for link in &mut self.links {
                link.until_ns = Some(now + SECOND);
            }
            self.tell(Note::Withdrawn);
            return;
        }
        if let Some(route) = route {
            for link in &mut self.links {
                if link.id != route && link.until_ns.is_none() {
                    link.until_ns = Some(match link.way {
                        Way::Offer(_) => now + SECOND,
                        Way::Protected(_) => (now + OVERLAP_NS).min(self.lease_ns + OVERRUN_NS),
                    });
                }
            }
            self.current = Some(route);
        }
        self.lease_ns = now.saturating_add(u64::from(lifetime) * SECOND);
        self.tell(Note::Registered(lifetime));
    }

    fn finish_failed(&mut self, kind: Kind, route: Option<u64>) {
        let until = self.now_ns + SECOND;
        if let Some(link) = route.and_then(|id| self.link(id)) {
            link.until_ns = Some(until);
        }
        if kind == Kind::Withdraw && self.leaving.is_none() {
            // First let the dispatcher read the result on the old path.
            let next_ns = self.now_ns + SECOND;
            self.leaving = Some(Leaving {
                next_ns,
                ..self.leaving(false)
            });
        }
        if kind == Kind::Initial && self.equipment.is_none() && self.leaving.is_none() {
            // ims.py asks again for every new registration object.
            self.prepare = Prepare::Equipment(equipment::Reader::new());
            self.wake(self.now_ns);
        }
    }

    fn drop_exchange(&mut self) {
        let Some(x) = self.exchange.take() else {
            return;
        };
        let route = match x.stage {
            Stage::Handoff(Some((id, _))) | Stage::Protected(id, _) => Some(id),
            _ => None,
        };
        if let Some(route) = route {
            self.links.retain(|l| l.id != route);
        }
    }

    fn timers(&mut self) {
        let now = self.now_ns;
        let Some(x) = &mut self.exchange else { return };
        if now < x.until_ns {
            let at = x.until_ns;
            return self.wake(at);
        }
        let (id, tx) = match &x.stage {
            // With a silent primary the dispatcher goes on to the backup.
            Stage::Offer if x.backup.is_some() && now < x.end_ns => {
                x.until_ns = x.end_ns;
                let at = x.until_ns;
                return self.wake(at);
            }
            Stage::Keying(_) => {
                self.tell(Note::Timeout);
                return self.release(Err(Error::Sim));
            }
            Stage::Protected(route, tx) if x.kind == Kind::Initial => (*route, tx),
            Stage::Protected(_, tx) => (x.path, tx),
            Stage::Offer | Stage::Handoff(_) => (x.path, &x.offer),
        };
        let text = tx.local_failure(408, "Request Timeout");
        self.tell(Note::Timeout);
        self.conclude(id, 408, &text);
    }

    /// Send the queue of one link in order. A request which needs an access
    /// network value holds the ones behind it for at most 250 ms.
    fn transmit(&mut self, i: usize, modem: &mut dyn Modem) {
        while let Some(message) = self.links[i].outgoing.front() {
            let id = self.links[i].id;
            if message.starts_with(b"REGISTER ") {
                if !self.transmit_register(id, modem) {
                    return;
                }
                if let Some(link) = self.link(id) {
                    link.outgoing.pop_front();
                }
                continue;
            }
            let text = message.text();
            let Some(at) = text.find(INVITE_MARK).filter(|_| {
                text.starts_with("INVITE ") && !text.contains("\r\nP-Access-Network-Info:")
            }) else {
                if let Some(message) = self.links[i].outgoing.pop_front() {
                    self.send(id, &message);
                }
                continue;
            };
            let key = sip::header(text, "Via").to_owned();
            let access = match &self.links[i].invite {
                Some((via, access)) if *via == key => access.clone(),
                _ => {
                    let Some(access) = self.access(modem) else {
                        return;
                    };
                    self.links[i].invite = Some((key, access.clone()));
                    access
                }
            };
            let Some(message) = self.links[i].outgoing.pop_front() else {
                return;
            };
            let Some(value) = access else {
                self.send(id, &message);
                continue;
            };
            let line = format!("\r\nP-Access-Network-Info: {value}");
            let mut out = Vec::with_capacity(message.len() + line.len());
            out.extend_from_slice(&message[..at]);
            out.extend_from_slice(line.as_bytes());
            out.extend_from_slice(&message[at..]);
            self.send(id, &Sensitive::new(out));
        }
    }

    /// The scheduler wrote the copy it got from datagram(). Send the current
    /// request of this path instead. False while its access value is open.
    fn transmit_register(&mut self, id: u64, modem: &mut dyn Modem) -> bool {
        let Some(x) = &self.exchange else { return true };
        let tx = match &x.stage {
            Stage::Offer if id == x.path => &x.offer,
            Stage::Protected(route, tx) if id == *route => tx,
            // The network already answered. Its timer only repeats a lost
            // resynchronization.
            Stage::Keying(k) if id == x.path => match &k.wait {
                Wait::Network(tx) => tx,
                _ => return true,
            },
            _ => return true,
        };
        if tx.access.is_none() {
            let Some(access) = self.access(modem) else {
                return false;
            };
            self.tell(Note::Access(access.is_some()));
            if let Some(x) = &mut self.exchange {
                match &mut x.stage {
                    Stage::Protected(_, tx) => tx.access = Some(access),
                    _ => x.offer.access = Some(access),
                }
            }
            return self.transmit_register(id, modem);
        }
        let text = tx.text();
        self.send(id, &text);
        true
    }

    /// ims.py pani(): one query of the serving cell, never stored. None while
    /// it runs. A missing or late answer gives Some(None).
    fn access(&mut self, modem: &mut dyn Modem) -> Option<Option<String>> {
        let now = self.now_ns;
        let started = self.cell.until_ns.is_some();
        let until = *self.cell.until_ns.get_or_insert(now + ACCESS_NS);
        let mut result = None;
        if self.cell.outstanding {
            match modem.reply(Reply::Cell) {
                Some(reply) if started => {
                    self.cell.outstanding = false;
                    result = Some(
                        (self.lte != Some(false))
                            .then(|| sip::pani_from_network_info(&reply))
                            .flatten(),
                    );
                }
                // The late answer to an abandoned query.
                Some(_) => self.cell.outstanding = false,
                None if !started => result = Some(None),
                None => {}
            }
        }
        if result.is_none() && !self.cell.outstanding {
            match self.lte {
                Some(true) => match modem.submit(&Query::Cell) {
                    Ok(true) => self.cell.outstanding = true,
                    Ok(false) => {}
                    Err(_) => result = Some(None),
                },
                Some(false) => result = Some(None),
                None => {}
            }
        }
        if result.is_none() && now >= until {
            result = Some(None);
        }
        if result.is_some() {
            self.cell.until_ns = None;
        } else {
            self.wake(until.min(now + equipment::TICK_NS));
        }
        result
    }

    /// Best effort, like UDP itself. The dispatcher repeats a lost request.
    fn send(&mut self, id: u64, message: &[u8]) {
        let Some(link) = self.links.iter_mut().find(|l| l.id == id) else {
            return;
        };
        let peer = link.peer;
        let Some(local) = self.registration.as_ref().map(|r| r.local) else {
            return;
        };
        match &mut link.way {
            Way::Offer(socket) => {
                if socket.is_none() {
                    *socket = self.net.offer(local, peer).ok();
                }
                if let Some(socket) = socket {
                    let _ = socket.send(message);
                }
            }
            Way::Protected(a) => {
                let ports = (a.client.port_c, a.server.port_s);
                let spi = a.server.spi_s;
                let Some(packet) = esp::udp(local, peer, ports, message)
                    .and_then(|inner| a.esp.seal(spi, esp::UDP, &inner))
                else {
                    return;
                };
                if let Some((_, _, socket)) = &mut self.esp {
                    let _ = socket.send(&packet);
                }
            }
        }
    }

    fn streams(&mut self) {
        let Some((_, peer, socket)) = &mut self.esp else {
            return;
        };
        let mut ticking = false;
        for link in &mut self.links {
            let channel = link.id * 2;
            let Some(a) = link.association() else {
                continue;
            };
            let Association {
                inbound,
                esp,
                server,
                ..
            } = a;
            inbound.poll(
                (*peer, server.port_c),
                (esp, server.spi_c),
                channel,
                &mut self.buffer,
                &mut |packet| {
                    let _ = socket.send(packet);
                },
            );
            ticking |= inbound.ticking();
        }
        if ticking {
            self.wake(self.now_ns + OPEN_TICK_NS);
        }
    }
}

fn segment_matches(segment: &[u8], (from, to): (u16, u16)) -> bool {
    segment.len() >= 20
        && (20..=segment.len()).contains(&(usize::from(segment[12] >> 4) * 4))
        && segment[..2] == from.to_be_bytes()
        && segment[2..4] == to.to_be_bytes()
}

#[cfg(test)]
#[path = "../tests/unit/agent.rs"]
mod tests;
