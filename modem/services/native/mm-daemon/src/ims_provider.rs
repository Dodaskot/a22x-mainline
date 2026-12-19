//! The in-process registration owner behind handoff::Owner. The scheduler
//! asks it for prepared values, and polls it twice in every IMS turn. It is
//! the only holder of sockets, SIM answers and keys of this worker.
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
use std::{cell::RefCell, os::fd::RawFd, rc::Rc};

/// One local write. Every later wait belongs to the agent.
const SUBMIT_NS: u64 = 100_000_000;
const TRANSFER_NS: u64 = 1_000_000_000;

type Shared = Rc<RefCell<Agent>>;

/// The polled side of one owner. Dropping it closes every path of the SIM.
pub(in crate::service::ims_live) struct Access {
    agent: Shared,
    binding: Binding,
    worker: u64,
}

struct Lookup {
    agent: Shared,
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

    pub(super) fn new(binding: Binding, agent: Agent) -> Self {
        Self {
            agent: Rc::new(RefCell::new(agent)),
            binding,
            worker: 0,
        }
    }

    /// Provide the lookups for exactly one worker.
    pub(super) fn bind(&mut self, source: &mut Source, worker: u64) -> Result<()> {
        if self.worker != 0 || worker == 0 || source.is_some() {
            return Err(Error::InProgress);
        }
        self.worker = worker;
        *source = Some(Box::new(Lookup {
            agent: self.agent.clone(),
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

    pub(in crate::service::ims_live) fn revoke(&self) {
        self.agent.borrow_mut().revoke();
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
        while let Some(note) = agent.note() {
            report(self.binding, note);
        }
        Ok(())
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
        Note::Resync => eprintln!("a22x-modemd: ims{slot} sequence resync"),
        Note::Agreed => eprintln!("a22x-modemd: ims{slot} associations ready"),
        Note::Refused(e) => eprintln!("a22x-modemd: ims{slot} challenge refused {e:?}"),
        Note::Access(sent) => eprintln!("a22x-modemd: ims{slot} access header={sent}"),
        Note::Status(code) => eprintln!("a22x-modemd: ims{slot} register status {code}"),
        Note::Timeout => eprintln!("a22x-modemd: ims{slot} register timeout"),
        Note::Registered(life) => eprintln!("a22x-modemd: ims{slot} granted {life} s"),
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

    fn query(&mut self, query: &Query<'_>) -> Result<bool> {
        if self.turn.b.line(self.owner.slot).owner != self.owner {
            return Err(Error::Stale);
        }
        if self.turn.scheduler.fault()
            || !self.turn.scheduler.journal().idle()
            || !self.turn.work.io()?.access_quiet()?
            || !self.turn.policy.permit_write(self.turn.bus, None)
        {
            return Ok(false);
        }
        let serial = self.turn.work.next_serial()?;
        let expires = rt::clock()?.boot_ns.saturating_add(SUBMIT_NS);
        let io = self.turn.work.io()?;
        io.confirm_line(self.owner)?;
        io.access_query(self.owner, serial, query, expires)
    }
}

impl Modem for Port<'_, '_> {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        match self.query(query) {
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
