//! The in-process registration owner behind handoff::Owner. The scheduler
//! asks it for prepared values, and polls it twice in every IMS turn. It is
//! the only holder of sockets, SIM answers and keys of this worker.
use super::super::history::Entry;
use super::{
    handoff::{Begin, Offer, Owner, Protected, Record, Request, Source},
    rt, Binding, Error, Result, Scope,
};
use crate::{engine::ims_ingress::Granted, service::ims_live::Turn, transport::Transport};
use a22x_ims_access::{
    Agent, Ask, Clock, Config, Equipment, EquipmentError, Fault, Kind, Linux, Modem, Note, Query,
    RadioGeneration, Receipt, Reply, Sensitive, StreamEvent, Urandom,
};
use a22x_ims_channel_native::{
    inbound::{Event, Peer, Scope as Admitted},
    registration::Leg,
    Kind as Ticketed, Path, Session,
};
use a22x_ims_line_native::{Ids, Line};
use std::{cell::RefCell, collections::VecDeque, os::fd::RawFd, rc::Rc};

/// One local write. Every later wait belongs to the agent.
const SUBMIT_NS: u64 = 100_000_000;
const TRANSFER_NS: u64 = 1_000_000_000;

type Shared = Rc<RefCell<Agent>>;
/// What happened, for the history of the line. Read in every IMS turn, and
/// an owner whose reader is gone keeps only the newest entries.
type Log = Rc<RefCell<VecDeque<(Entry, u64)>>>;
const LOG_MAX: usize = 64;

fn log(entries: &Log, entry: Entry, at: u64) {
    let mut entries = entries.borrow_mut();
    if entries.len() == LOG_MAX {
        entries.pop_front();
    }
    entries.push_back((entry, at));
}

/// The polled side of one owner. Dropping it closes every path of the SIM.
pub(in crate::service::ims_live) struct Access {
    agent: Shared,
    binding: Binding,
    worker: u64,
    tries: std::cell::Cell<Tries>,
    /// Set by a try which no proxy has answered, until it is asked for.
    unheard: std::cell::Cell<bool>,
    refused: std::cell::Cell<Option<u16>>,
    log: Log,
}

struct Lookup {
    agent: Shared,
    log: Log,
    /// Admission key of one path's private TCP endpoint.
    admitted: Option<(u64, rt::Key)>,
}

fn refused(error: a22x_ims_access::Error) -> Error {
    use a22x_ims_access::Error as E;
    match error {
        E::Stale => Error::Stale,
        _ => Error::Rejected,
    }
}

impl Access {
    /// No socket is opened yet. A missing entropy source only means that
    /// this line stays without IMS.
    pub(in crate::service::ims_live) fn linux(line: &Line, home: &str, now: u64) -> Result<Self> {
        let net = Linux::new(line.binding().slot);
        let entropy = Urandom::open().map_err(|_| Error::Unsupported)?;
        Ok(Self::new(
            line.binding(),
            Agent::new(
                Config {
                    home: home.into(),
                    domain: line.domain().into(),
                    policy: line.policy(),
                },
                Box::new(net),
                Box::new(entropy),
                now,
            ),
        ))
    }

    /// The same owner on the way through an ePDG. node is the address of the
    /// access point, which stands for the serving cell.
    #[cfg(any(test, feature = "swu"))]
    pub(in crate::service::ims_live) fn over_wifi(
        line: &Line,
        home: &str,
        net: Box<dyn a22x_ims_access::Net>,
        node: [u8; 6],
        now: u64,
    ) -> Result<Self> {
        let entropy = Urandom::open().map_err(|_| Error::Unsupported)?;
        let config = Config {
            home: home.into(),
            domain: line.domain().into(),
            policy: line.policy(),
        };
        let mut agent = Agent::new(config, net, Box::new(entropy), now);
        agent.on_wlan(node);
        Ok(Self::new(line.binding(), agent))
    }

    /// The last refusal of the registrar, until it has granted one.
    pub(super) fn refused(&self) -> Option<u16> {
        self.refused.get()
    }

    pub(super) fn new(binding: Binding, agent: Agent) -> Self {
        Self {
            agent: Rc::new(RefCell::new(agent)),
            binding,
            worker: 0,
            tries: Default::default(),
            unheard: Default::default(),
            refused: Default::default(),
            log: Default::default(),
        }
    }

    /// An owner without a bearer and without a request so far.
    #[cfg(test)]
    pub(in crate::service::ims_live) fn lab(line: &Line, worker: u64) -> Self {
        use a22x_ims_access::lab::{Numbers, Registrar};
        let config = Config {
            home: "00101".into(),
            domain: line.domain().into(),
            policy: line.policy(),
        };
        let agent = Agent::new(config, Registrar::new(60).1, Box::new(Numbers(1)), 1);
        let mut this = Self::new(line.binding(), agent);
        this.worker = worker;
        this
    }

    #[cfg(test)]
    pub(in crate::service::ims_live) fn hurried(&self) -> bool {
        self.agent.borrow().hurried()
    }

    #[cfg(test)]
    pub(in crate::service::ims_live) fn doubt(&self) {
        self.agent.borrow_mut().doubt();
    }

    /// See `Agent::doubted`.
    pub(super) fn doubted(&self) -> bool {
        self.agent.borrow().doubted()
    }

    /// A first registration went without any answer, told once.
    pub(super) fn take_unheard(&self) -> bool {
        self.unheard.take()
    }

    pub(super) fn entries(&self) -> Vec<(Entry, u64)> {
        self.log.borrow_mut().drain(..).collect()
    }

    pub(in crate::service::ims_live) fn invite_terms(&self, words: &str) {
        let terms = a22x_ims_access::InviteTerms::parse(words);
        if self.agent.borrow_mut().invite_terms(terms) {
            eprintln!(
                "a22x-modemd: ims{} trial {terms:?}",
                self.binding.slot.number()
            );
        }
    }

    pub(in crate::service::ims_live) fn expect_call(&self) {
        self.agent.borrow_mut().expect_call();
    }

    /// What the operator of the card asks of the next registration.
    pub(in crate::service::ims_live) fn follow(&self, wish: &super::super::Wish) {
        let mut agent = self.agent.borrow_mut();
        agent.secure(wish.security);
        agent.carry(wish.transport);
        agent.register_at(wish.registrar.clone());
        agent.name_by(wish.naming);
        agent.receive_sms(wish.smsip);
    }

    pub(in crate::service::ims_live) fn sms(&self) -> a22x_ims_access::Sms {
        self.agent.borrow().sms()
    }

    pub(in crate::service::ims_live) fn place_pending(&self, now_ns: u64) -> bool {
        self.agent.borrow().place_pending(now_ns)
    }

    /// Provide the lookups for exactly one worker.
    pub(super) fn bind(&mut self, source: &mut Source, worker: u64) -> Result<()> {
        if self.worker != 0 || worker == 0 || source.is_some() {
            return Err(Error::InProgress);
        }
        self.worker = worker;
        *source = Some(Box::new(Lookup {
            agent: self.agent.clone(),
            log: self.log.clone(),
            admitted: None,
        }));
        Ok(())
    }

    pub(in crate::service::ims_live) fn owner(&self) -> (Binding, u64) {
        (self.binding, self.worker)
    }

    pub(super) fn ready(&self) -> bool {
        self.agent.borrow().ready()
    }

    /// True while the owner still removes its binding from the network.
    pub(in crate::service::ims_live) fn leaving(&self) -> bool {
        self.agent.borrow_mut().withdraw()
    }

    pub(super) fn unanswered(&self) -> Option<u64> {
        self.agent.borrow().unanswered()
    }

    pub(super) fn give_up(&self) -> bool {
        self.agent.borrow_mut().give_up()
    }

    /// See `Agent::hurry`.
    pub(in crate::service::ims_live) fn hurry(&self) {
        self.agent.borrow_mut().hurry();
    }

    pub(in crate::service::ims_live) fn revoke(&self) {
        self.agent.borrow_mut().revoke();
    }

    pub(in crate::service::ims_live) fn bearer_released(&self, now: u64) {
        self.agent.borrow_mut().bearer_released(now);
    }

    pub(in crate::service::ims_live) fn deadline(&self) -> Option<u64> {
        self.agent.borrow().deadline_ns()
    }

    pub(in crate::service::ims_live) fn fds(&self) -> Vec<RawFd> {
        self.agent.borrow().fds()
    }

    pub(in crate::service::ims_live) fn poll(
        &self,
        lte: Option<bool>,
        modem: &mut dyn Modem,
    ) -> Result<()> {
        let at = rt::clock()?;
        let clock = Clock {
            boot_ns: at.boot_ns,
            mono_ns: at.monotonic_ns,
        };
        let mut agent = self.agent.borrow_mut();
        agent.poll(clock, lte, modem);
        while let Some(shape) = agent.sent() {
            eprintln!(
                "a22x-modemd: ims{} shape sent {shape}",
                self.binding.slot.number()
            );
        }
        while let Some(note) = agent.note() {
            let mut tries = self.tries.get();
            let resting = tries.note(&note);
            if tries.silent(&note) {
                self.unheard.set(true);
            }
            match note {
                Note::Status(code) if code >= 300 && (code != 401 || tries.agreed) => {
                    self.refused.set(Some(code));
                }
                Note::Registered(_) => self.refused.set(None),
                _ => {}
            }
            self.tries.set(tries);
            log(&self.log, Entry::Note(note), clock.boot_ns);
            report(self.binding, note);
            if let Some(answer) = resting {
                eprintln!(
                    "a22x-modemd: SIM{} stays without IMS, {answer}; its calls use the circuit network, next try in an hour or on a new connection",
                    self.binding.slot.number()
                );
            }
        }
        Ok(())
    }
}

/// The registrations refused since the start of this owner, until the first
/// one is accepted. The worker counts the same way for its pauses.
#[derive(Clone, Copy, Default)]
struct Tries {
    accepted: bool,
    refused: usize,
    /// The offer of this try has no end yet.
    open: bool,
    /// The network and the card have agreed on keys in this try.
    agreed: bool,
    /// Some answer came in this try.
    heard: bool,
}

impl Tries {
    /// The end of a try without one answer, and never registered before.
    fn silent(&self, note: &Note) -> bool {
        matches!(note, Note::Timeout) && !self.heard && !self.accepted
    }

    /// Some at the last of the quick tries, with the reason for the user.
    fn note(&mut self, note: &Note) -> Option<String> {
        self.heard |= matches!(note, Note::Status(_) | Note::Challenge);
        let answer = match note {
            Note::Offer => {
                (self.open, self.agreed, self.heard) = (true, false, false);
                return None;
            }
            Note::Agreed => {
                self.agreed = true;
                return None;
            }
            Note::Registered(_) => {
                self.accepted = true;
                return None;
            }
            // The first 401 is the ordinary question of the network.
            Note::Status(code) if *code >= 300 && (*code != 401 || self.agreed) => {
                format!("the operator refused with {code}")
            }
            Note::Refused(_) => "the network and the card did not agree".into(),
            Note::Timeout => "the operator does not answer".into(),
            _ => return None,
        };
        // A try can end with two notes and counts once.
        if self.accepted || !std::mem::take(&mut self.open) {
            return None;
        }
        self.refused += 1;
        (self.refused == a22x_ims_worker::registration::RETRY.len() + 1).then_some(answer)
    }
}

/// Fixed labels and public status codes. No address, identity or message.
fn report(binding: Binding, note: Note) {
    let slot = binding.slot as u8 + 1;
    match note {
        Note::Identity(ok) => eprintln!("a22x-modemd: ims{slot} subscriber ok={ok}"),
        Note::Equipment(Equipment::Ready) => {}
        Note::Equipment(e) => eprintln!("a22x-modemd: ims{slot} equipment {}", e.label()),
        Note::Offer => eprintln!("a22x-modemd: ims{slot} register offer"),
        Note::Challenge => eprintln!("a22x-modemd: ims{slot} challenge"),
        Note::ChallengeFormat(reason) => {
            eprintln!("a22x-modemd: ims{slot} header category {reason:?}")
        }
        Note::Sms(kept) => eprintln!(
            "a22x-modemd: ims{slot} SMS over IMS offered, {}",
            if kept {
                "kept by the registrar"
            } else {
                "not confirmed: sending stays with the modem"
            }
        ),
        Note::Resync => eprintln!("a22x-modemd: ims{slot} sequence resync"),
        Note::Agreed => eprintln!("a22x-modemd: ims{slot} associations ready"),
        Note::Refused(e) => eprintln!("a22x-modemd: ims{slot} challenge refused {e:?}"),
        Note::Access(sent) => eprintln!("a22x-modemd: ims{slot} access header={sent}"),
        Note::Named(schemes) => eprintln!("a22x-modemd: ims{slot} identities {schemes}"),
        Note::Place(known) => eprintln!("a22x-modemd: ims{slot} call place known={known}"),
        Note::CallStatus(method, code) => {
            eprintln!("a22x-modemd: ims{slot} dialog {method:?} status {code}")
        }
        Note::CallDatagram(method, code, large, result) => {
            eprintln!("a22x-modemd: ims{slot} udp {method:?} {code} large={large} {result:?}")
        }
        Note::CallStream(method, over) => {
            eprintln!("a22x-modemd: ims{slot} tcp {method:?} over1300={over}")
        }
        Note::Stream(event) => eprintln!("a22x-modemd: ims{slot} tcp {event:?}"),
        Note::Listener(event) => eprintln!("a22x-modemd: ims{slot} listener {event:?}"),
        Note::Status(code) => eprintln!("a22x-modemd: ims{slot} register status {code}"),
        Note::Withheld(method) => eprintln!("a22x-modemd: ims{slot} trial withheld {method:?}"),
        Note::Timeout => eprintln!("a22x-modemd: ims{slot} register timeout"),
        Note::Registered(life) => eprintln!("a22x-modemd: ims{slot} granted {life} s"),
        Note::Others(n) => eprintln!("a22x-modemd: ims{slot} other contacts of this number: {n}"),
        Note::Withdrawn => eprintln!("a22x-modemd: ims{slot} withdrawn"),
    }
}

impl Owner for Lookup {
    fn begin(&mut self, request: Request, requested: u32) -> Result<Begin> {
        let kind = match request.ticket.kind {
            Ticketed::Initial => Kind::Initial,
            Ticketed::Refresh => Kind::Refresh,
            Ticketed::Withdraw => Kind::Withdraw,
            Ticketed::Confirm => return Err(Error::WrongState),
        };
        let begin = self
            .agent
            .borrow_mut()
            .begin(&Ask {
                kind,
                expires: requested,
                local: request.session.local(),
                primary: request.session.primary(),
                backup: request.session.backup(),
            })
            .map_err(refused)?;
        log(&self.log, Entry::Try(kind), rt::clock()?.boot_ns);
        Ok(Begin {
            request,
            requested,
            leg: Leg {
                sequence: begin.sequence,
                branch: begin.branch,
            },
            offer: begin.offer.map(|offer| Offer {
                user: offer.user.into(),
                call: offer.call.into(),
                paths: Ids {
                    primary: offer.primary,
                    backup: offer.backup,
                },
            }),
        })
    }

    fn protected(&mut self, request: Request, selected: Path, client: u16) -> Result<Protected> {
        let p = self
            .agent
            .borrow_mut()
            .protected(selected.peer, client)
            .map_err(refused)?;
        Ok(Protected {
            request,
            selected,
            route: p.route,
            leg: Leg {
                sequence: p.sequence,
                branch: p.branch,
            },
            client: p.client,
            proxy: p.proxy,
            server: p.server.into(),
            naming: p.naming,
        })
    }

    fn datagram(&mut self, request: Request, path: Path, attempt: u8) -> Result<Record> {
        let record = self
            .agent
            .borrow_mut()
            .datagram(path.id, attempt)
            .map_err(refused)?;
        Ok(Record {
            request,
            path,
            attempt,
            bytes: record.bytes.into(),
            channel: record.channel,
        })
    }

    fn inbound(&mut self, scope: Scope, session: Session) -> Result<Option<Granted<'static>>> {
        let Some((path, event)) = self.agent.borrow_mut().stream() else {
            return Ok(None);
        };
        if matches!(event, StreamEvent::Attach { .. }) {
            // Path numbers only grow, also across registrations.
            self.admitted = Some((
                path,
                rt::Key {
                    binding: scope.binding,
                    serial: path,
                },
            ));
        }
        let key = self
            .admitted
            .filter(|(id, _)| *id == path)
            .ok_or(Error::Stale)?
            .1;
        Ok(Some(Granted {
            scope: Admitted {
                key,
                worker_epoch: scope.worker_epoch,
                registration_epoch: scope.registration_epoch,
                path,
            },
            session,
            until_ns: rt::clock()?.boot_ns.saturating_add(TRANSFER_NS),
            event: match event {
                StreamEvent::Attach {
                    input_channel,
                    output_channel,
                    peer_port,
                    link,
                    forward,
                } => Event::Attach {
                    input_channel,
                    output_channel,
                    peer_port,
                    link,
                    forward,
                },
                StreamEvent::Input { channel, socket } => Event::Input { channel, socket },
                StreamEvent::Connected { peer, port, stream } => Event::Connected {
                    peer: Peer {
                        address: peer,
                        port,
                    },
                    stream,
                },
            },
        }))
    }
}

/// The MM transport for one turn. A query needs the same authority as every
/// other command of this writer, but never waits for it.
pub(in crate::service::ims_live) struct Port<'a, 't> {
    turn: &'a mut Turn<'t>,
    owner: Binding,
}

impl<'a, 't> Port<'a, 't> {
    pub(in crate::service::ims_live) fn new(turn: &'a mut Turn<'t>, owner: Binding) -> Self {
        Self { turn, owner }
    }

    fn io(&mut self) -> Option<&mut Transport> {
        self.turn.work.io().ok()
    }

    /// Without `keep` the answer is a sign of life and nothing else. It does
    /// not take the place of the question of a registration.
    fn query(&mut self, query: &Query<'_>, keep: bool) -> Result<bool> {
        if self.turn.b.line(self.owner.slot).owner != self.owner {
            return Err(Error::Stale);
        }
        if self.turn.scheduler.fault()
            || !self.turn.scheduler.journal().idle()
            || !self.turn.work.io()?.query_quiet(query)?
            || !self.turn.policy.permit_write(self.turn.bus, None)
        {
            return Ok(false);
        }
        let serial = self.turn.work.next_serial()?;
        let expires = rt::clock()?.boot_ns.saturating_add(SUBMIT_NS);
        let io = self.turn.work.io()?;
        io.confirm_line(self.owner)?;
        io.access_query(self.owner, serial, query, keep, expires)
    }
}

impl Port<'_, '_> {
    /// Whether the modem was asked for a sign of life. Anything in the way
    /// only means that it was not.
    pub(in crate::service::ims_live) fn ask(&mut self) -> bool {
        self.query(&Query::Cell, false).unwrap_or(false)
    }
}

impl Modem for Port<'_, '_> {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        match self.query(query, true) {
            Ok(written) => Ok(written),
            // The snapshot moved during the checks. Nothing was written.
            Err(Error::InProgress | Error::Stale | Error::Timeout | Error::WrongState) => Ok(false),
            Err(_) => Err(Fault::Lost),
        }
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        let owner = self.owner;
        self.io()?.access_device()?.access_reply(owner, reply)
    }
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault> {
        self.io()
            .and_then(Transport::access_device)
            .map_or(Err(Fault::Lost), |wire| wire.equipment())
    }
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError> {
        self.io()
            .and_then(Transport::access_device)
            .map_or(Err(EquipmentError::Unavailable), |wire| {
                wire.equipment_radio()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(tries: &mut Tries, notes: &[Note]) -> Option<String> {
        assert!(tries.note(&Note::Offer).is_none());
        let mut out: Vec<_> = notes.iter().filter_map(|n| tries.note(n)).collect();
        assert!(out.len() <= 1);
        out.pop()
    }

    #[test]
    fn only_a_first_try_without_any_answer_is_silent() {
        let mut tries = Tries::default();
        let _ = end(&mut tries, &[Note::Timeout]);
        assert!(tries.silent(&Note::Timeout) && !tries.silent(&Note::Offer));
        // The keys were agreed on, then nothing: the way to it works.
        let _ = end(&mut tries, &[Note::Status(401), Note::Timeout]);
        assert!(!tries.silent(&Note::Timeout));
        let _ = end(&mut tries, &[Note::Status(200), Note::Registered(3600)]);
        let _ = end(&mut tries, &[Note::Timeout]);
        assert!(!tries.silent(&Note::Timeout));
    }

    #[test]
    fn the_user_hears_once_why_a_card_stays_without_ims() {
        use a22x_ims_access::Error as E;
        let quick = a22x_ims_worker::registration::RETRY.len();
        let mut tries = Tries::default();
        for _ in 0..quick {
            // Refused with keys, which gives two notes, is one try.
            let notes = [
                Note::Status(401),
                Note::Status(500),
                Note::Refused(E::Challenge),
            ];
            assert!(end(&mut tries, &notes).is_none());
        }
        let last = [Note::Status(401), Note::Agreed, Note::Status(401)];
        let reason = end(&mut tries, &last).unwrap();
        assert_eq!(reason, "the operator refused with 401");
        assert!(end(&mut tries, &[Note::Timeout]).is_none());
        // Accepted at any time: later trouble is not about the operator.
        let mut tries = Tries::default();
        assert!(end(&mut tries, &[Note::Status(200), Note::Registered(3600)]).is_none());
        for _ in 0..2 * quick {
            assert!(end(&mut tries, &[Note::Status(503)]).is_none());
        }
    }
}
