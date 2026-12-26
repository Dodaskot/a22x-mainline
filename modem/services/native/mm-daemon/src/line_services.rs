// SPDX-License-Identifier: GPL-2.0-or-later
//! `org.a22x.LineServices1`: supplementary services and the VoLTE choice of
//! each line, on its own object outside the ModemManager tree.
//!
//! Opening the object or reading a property never asks the network. `Read`
//! and `Change` do, one at a time, and only as far as the administrator
//! allows it in `etc/a22x/line-services`. Without that file neither is sent.
use super::{failure, Binding, Manager, Message, MethodErr, ObjectPath, Result, Slot};
use crate::bus::{
    line_services, line_services_slot, modem, properties, signal, validate_with, value, Interfaces,
    Props, CALL, FORWARDED, LINE_SERVICES, PROPS,
};
use a22x_line_services::{
    notice::{self, Kind},
    wire::Request,
    Allowed, Change, Entry, Finished, Gate, Link, Reason, Service, Session, Shift, Trouble, Turn,
};
use a22x_telephony::{
    backend::{CallState, Direction, Id, Object, State},
    Error,
};

/// How long a prepared request waits for a free modem port.
const PORT_NS: u64 = 3_000_000_000;
/// The local write itself, as for the other queries.
const WRITE_NS: u64 = 2_000_000_000;
/// A notice and its call are two reports, in either order.
const NOTICE_NS: u64 = 5_000_000_000;

type Checked<T> = std::result::Result<T, MethodErr>;
type Row = (String, String, u32, String, String, u32, u32);

struct Open {
    message: Message,
    request: Option<Request>,
    until_ns: u64,
}

#[derive(Default)]
pub(super) struct LineServices {
    session: Session,
    open: Option<Open>,
    told: u32,
    notices: [Option<(Binding, Kind, u64)>; 2],
    forwarded: Vec<Id>,
    #[cfg(test)]
    lab: Option<tests::Lab>,
}

impl LineServices {
    pub(super) fn busy(&self) -> bool {
        self.session.busy()
    }

    pub(super) fn deadline_ns(&self) -> Option<u64> {
        self.session.deadline_ns()
    }

    pub(super) fn forwarded(&self, id: Id) -> bool {
        self.forwarded.contains(&id)
    }

    /// The bytes are only given out while the port may still take them.
    fn due(&mut self, now: u64) -> Option<Request> {
        self.open
            .as_mut()
            .filter(|o| now < o.until_ns)?
            .request
            .take()
    }

    fn expired(&self, now: u64) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.request.is_some() && now >= o.until_ns)
    }
}

/// An error name has no dashes: "not-registered" becomes "NotRegistered".
fn error_name(trouble: Trouble) -> String {
    let mut name = format!("{LINE_SERVICES}.Error.");
    for word in trouble.name().split('-') {
        let mut letters = word.chars();
        name.extend(letters.next().map(|c| c.to_ascii_uppercase()));
        name.push_str(letters.as_str());
    }
    name
}

/// A reason in English for logs and simple clients. Never subscriber data.
fn refusal(trouble: Trouble) -> MethodErr {
    let text = match trouble {
        Trouble::Disabled => "not enabled on this phone",
        Trouble::Invalid => "not a rule which a network can hold",
        Trouble::Busy => "another request is open, nothing was sent",
        Trouble::Call => "not during a call",
        Trouble::NotRegistered => "this line has no network for the service",
        Trouble::Withdrawn => "the SIM card or its line went away",
        Trouble::Refused(_) => "refused by the modem or the network",
        Trouble::FellBack => "the line lost LTE or IMS during this request, ask later",
        Trouble::NoAnswer => "the network did not answer, the state is unchanged",
        Trouble::Unclear => "the answer does not describe this service",
        Trouble::Unseen => "read the present state again first",
        Trouble::Cost => "a possible charge was not accepted",
        Trouble::Unconfirmed => "sent, but the network did not confirm the change",
        Trouble::Different => "the network shows another state than requested",
    };
    (error_name(trouble), text).into()
}

fn row(service: Service, entry: &Entry, now: u64) -> Row {
    let rule = entry.rule.as_ref();
    (
        service.name().into(),
        rule.map_or("unknown", |r| r.state.name()).into(),
        rule.and_then(|r| r.seconds).map_or(0, u32::from),
        rule.and_then(|r| r.number.clone()).unwrap_or_default(),
        entry.trouble.map_or("", Trouble::name).into(),
        rule.map_or(u32::MAX, |_| {
            u32::try_from(now.saturating_sub(entry.seen_ns) / 1_000_000_000).unwrap_or(u32::MAX - 1)
        }),
        entry.revision,
    )
}

const LTE_ACCESS: u32 = 1 << 14;
const NR_ACCESS: u32 = 1 << 15;

/// What keeps VoLTE from being used now although it is allowed. The choice
/// itself stays as it is and works again when the condition ends.
fn volte_limit(flight: bool, allowed: Option<u32>, registered: bool, access: u32) -> &'static str {
    const LTE_MODE: u32 = 1 << 3;
    if flight {
        "flight"
    } else if allowed.is_some_and(|mask| mask & LTE_MODE == 0) {
        "network-mode"
    } else if !registered {
        "no-service"
    } else if access & LTE_ACCESS == 0 {
        // Also a standalone 5G cell: this client has no voice over NR.
        "no-lte"
    } else {
        ""
    }
}

pub(super) fn availability(usable: Option<bool>) -> &'static str {
    match usable {
        None => "unknown",
        Some(false) => "unavailable",
        Some(true) => "available",
    }
}

fn live(object: &Object) -> Option<CallState> {
    match object.state {
        State::Call(phase, _) if phase != CallState::Ended => Some(phase),
        _ => None,
    }
}

impl Manager<'_> {
    fn service_allowed(&self) -> Allowed {
        #[cfg(test)]
        if let Some(lab) = &self.line_services.lab {
            return lab.allowed;
        }
        self.policy
            .map_or(Allowed::Nothing, |p| p.profile.line_services())
    }

    fn service_writer(&self) -> bool {
        #[cfg(test)]
        if self.line_services.lab.is_some() {
            return true;
        }
        self.policy
            .is_some_and(|p| p.operational() && p.permit_write(self.connection, None))
    }

    /// False if the modem port is busy: then nothing was written.
    fn service_port(
        &mut self,
        owner: Binding,
        request: &Request,
        now: u64,
    ) -> std::result::Result<bool, Error> {
        #[cfg(test)]
        if let Some(lab) = &mut self.line_services.lab {
            return lab.write(owner, request);
        }
        if !self.books_writer() || self.books.busy() || !self.work.profile_resting(&self.backend) {
            return Ok(false);
        }
        let serial = self.work.next_serial()?;
        let io = self.work.io()?;
        io.confirm_line(owner)?;
        io.line_service(owner, serial, request, now.saturating_add(WRITE_NS))
    }

    /// The stock RIL refuses this group during a call. Both lines share one
    /// radio, so here a call on either of them counts.
    fn service_gate(&self, slot: Slot) -> Gate {
        Gate {
            allowed: self.service_allowed(),
            registered: self.radios[slot as usize]
                .is_some_and(|r| r.circuit && r.status.registered()),
            call: self.backend.objects().any(|o| live(o).is_some())
                || self.work.ims_voice_pending(&self.backend),
            link: self.service_link(slot),
        }
    }

    /// The technology and the IMS registration of a line at this moment.
    fn service_link(&self, slot: Slot) -> Link {
        #[cfg(test)]
        if let Some(lab) = &self.line_services.lab {
            return lab.links[slot as usize];
        }
        Link {
            packet: self.radios[slot as usize]
                .is_some_and(|r| r.status.registered() && r.access & (LTE_ACCESS | NR_ACCESS) != 0),
            ims: self.current_registration(self.backend.line(slot).owner) == Some(true),
        }
    }

    /// For the journal: which lines have LTE or 5G and IMS now.
    fn service_links(&self) -> String {
        let [one, two] = Slot::ALL.map(|slot| {
            let link = self.service_link(slot);
            format!(
                "SIM{} lte={} ims={}",
                slot.number(),
                u8::from(link.packet),
                u8::from(link.ims)
            )
        });
        format!("{one}, {two}")
    }

    /// A line which leaves LTE or IMS ends its request. The network is not
    /// asked again before both are back.
    fn service_shift(&mut self, slot: Slot, now: u64) -> Result<()> {
        let owner = self.backend.line(slot).owner;
        let link = self.service_link(slot);
        match self.line_services.session.observe(owner, link, now) {
            None => Ok(()),
            Some(Shift::Back) => {
                eprintln!(
                    "a22x-modemd: SIM{} has LTE and IMS again after a service request ({})",
                    slot.number(),
                    self.service_links()
                );
                Ok(())
            }
            Some(Shift::Lost(done)) => {
                eprintln!(
                    "a22x-modemd: SIM{} lost LTE or IMS during a service request ({})",
                    slot.number(),
                    self.service_links()
                );
                done.map_or(Ok(()), |done| self.service_done(done))
            }
        }
    }

    fn service_line(&self, slot: Slot, epoch: u64) -> Checked<Binding> {
        self.authority_binding(slot)
            .filter(|owner| epoch != 0 && self.authority_matches(*owner, epoch))
            .ok_or_else(|| refusal(Trouble::Withdrawn))
    }

    /// For an indicator: only a confirmed rule for all voice calls is "on".
    /// Forwarding of video or in some cases only does not count.
    fn forward_always(&self, owner: Binding) -> &'static str {
        self.line_services
            .session
            .entry(owner, Service::Forward(Reason::Always))
            .and_then(|entry| entry.rule.as_ref())
            .map_or("unknown", |rule| rule.state.name())
    }

    pub(super) fn line_services_object(&self, slot: Slot) -> Option<Interfaces> {
        self.published_radio(slot)?;
        let fields: Props = properties! {
            "Slot"=>u32::from(slot.number()),
            "Modem"=>ObjectPath::from(modem(slot)),
            "Revision"=>self.line_services.session.revision(),
            "ForwardAlways"=>self.forward_always(self.backend.line(slot).owner).to_owned()
        };
        Some(Interfaces::from([(LINE_SERVICES.into(), fields)]))
    }

    /// `Ok(None)` keeps the caller waiting for its network.
    pub(super) fn line_services_request(&mut self, m: &Message) -> Checked<Option<Message>> {
        let path = m.path().ok_or_else(crate::bus::invalid)?;
        let member = m.member().ok_or_else(crate::bus::invalid)?;
        let slot = line_services_slot(&path).ok_or_else(|| failure("NotFound"))?;
        if self.line_services_object(slot).is_none() {
            return Err(MethodErr::no_path(&path));
        }
        validate_with(m, LINE_SERVICES, &member, crate::bus::methods)?;
        if !self.allowed(m, false) || !self.owns_mm() {
            return Err(failure("Unauthorized"));
        }
        let epoch = m.read1::<u64>().map_err(|_| crate::bus::invalid())?;
        let owner = self.service_line(slot, epoch)?;
        let now = a22x_n084_io::clock().map_err(|e| failure(e.mm()))?.boot_ns;
        if matches!(&*member, "Read" | "Change" | "SetVolte") && !self.service_writer() {
            return Err(failure("Unauthorized"));
        }
        let gate = self.service_gate(slot);
        let request = match &*member {
            "GetServices" => return Ok(Some(self.services_reply(m, owner, now, gate))),
            "GetCalling" => return self.calling_reply(m, owner).map(Some),
            "SetVolte" => {
                let (_, on) = m.read2::<u64, bool>().map_err(|_| crate::bus::invalid())?;
                self.set_volte(slot, on)?;
                return Ok(Some(m.method_return()));
            }
            "Read" => {
                let (_, name) = m.read2::<u64, &str>().map_err(|_| crate::bus::invalid())?;
                let service = Service::from_name(name).ok_or_else(|| refusal(Trouble::Invalid))?;
                self.line_services.session.read(owner, service, now, gate)
            }
            "Change" => {
                let wish = wish(m)?;
                self.line_services.session.change(owner, wish, now, gate)
            }
            _ => return Err(failure("Unsupported")),
        }
        .map_err(refusal)?;
        self.line_services.open = Some(Open {
            // The session refuses a second request, so nobody waits here.
            message: match super::controls_live::keep(m) {
                Ok(message) => message,
                Err(error) => {
                    self.line_services.session.unsent();
                    return Err(error);
                }
            },
            request: Some(request),
            until_ns: now.saturating_add(PORT_NS),
        });
        Ok(None)
    }

    fn services_reply(&self, m: &Message, owner: Binding, now: u64, gate: Gate) -> Message {
        let rows: Vec<Row> = Service::ALL
            .into_iter()
            .map(|service| {
                let known = self.line_services.session.entry(owner, service);
                row(service, known.unwrap_or(&Entry::default()), now)
            })
            .collect();
        let mut reply = m.method_return();
        reply.append_all((
            self.line_services.session.revision(),
            gate.allowed != Allowed::Nothing,
            gate.allowed == Allowed::Change,
            rows,
        ));
        reply
    }

    fn calling_reply(&self, m: &Message, owner: Binding) -> Checked<Message> {
        let slot = owner.slot;
        let prefs = self
            .policy
            .and_then(|p| p.profile.ims_line_preferences(slot).ok())
            .ok_or_else(|| failure("Failed"))?;
        let radio = self.published_radio(slot);
        let limit = volte_limit(
            prefs.radio_blocked,
            self.shown_modes().map(|modes| modes[slot as usize].0),
            radio.is_some_and(|r| r.status.registered()),
            radio.map_or(0, |r| r.access),
        );
        let registration = match self.current_registration(owner) {
            None => 0u32,
            Some(false) => 1,
            Some(true) => 2,
        };
        // The client registers for speech only. Messages go through the
        // modem and there is no video: neither follows from a registration.
        let voice = availability(self.work.ims_voice_usable(owner));
        let mut reply = m.method_return();
        reply.append_all((
            prefs.switch_on,
            limit,
            registration,
            voice,
            "not-offered",
            "not-offered",
        ));
        Ok(reply)
    }

    /// A choice of this phone for one line. It does not touch the other
    /// line, the mobile data or any service of the subscriber.
    pub(super) fn set_volte(&mut self, slot: Slot, on: bool) -> Checked<()> {
        let profile = &self.policy.ok_or_else(|| failure("Unauthorized"))?.profile;
        let before = profile
            .ims_line_preferences(slot)
            .map_err(|_| failure("Failed"))?;
        if before.switch_on == on {
            return Ok(());
        }
        // Taken at any time. A call keeps the client which carries it, and
        // the choice takes effect at its end (Preferences::during_call).
        let path = profile.volte_choice(slot);
        super::controls_live::save_text(&path, if on { "on\n" } else { "off\n" })
            .map_err(|_| failure("Failed"))?;
        // Only a choice which the service itself reads back counts.
        let after = profile
            .ims_line_preferences(slot)
            .map_err(|_| failure("Failed"))?;
        if after.switch_on != on {
            return Err(failure("Failed"));
        }
        eprintln!(
            "a22x-modemd: VoLTE of SIM{} {}",
            slot.number(),
            if on { "on" } else { "off" }
        );
        self.card_choice_made();
        self.service_signal(slot).map_err(|_| failure("Failed"))
    }

    fn service_signal(&self, slot: Slot) -> Result<()> {
        if self.published_radio(slot).is_none() {
            return Ok(());
        }
        self.send(signal(&line_services(slot), LINE_SERVICES, "Changed"))
    }

    fn service_done(&mut self, done: Finished) -> Result<()> {
        let (slot, name) = (done.owner.slot.number(), done.service.name());
        match done.result {
            Ok(()) => eprintln!("a22x-modemd: SIM{slot} service {name} confirmed"),
            Err(Trouble::Refused(code)) => {
                eprintln!("a22x-modemd: SIM{slot} service {name} refused {code:04x}");
            }
            Err(trouble) => eprintln!("a22x-modemd: SIM{slot} service {name}: {}", trouble.name()),
        }
        if let Err(trouble) = done.result {
            // Only what the network did, not a missing permission.
            let event = match trouble {
                Trouble::Refused(_) => Some("service-refused"),
                Trouble::NoAnswer => Some("service-no-answer"),
                Trouble::FellBack => Some("service-interrupted"),
                Trouble::Unconfirmed | Trouble::Different => Some("service-unconfirmed"),
                _ => None,
            };
            if let Some(event) = event {
                self.line_event(done.owner, event);
            }
        }
        let Some(open) = self.line_services.open.take() else {
            return Ok(());
        };
        self.send(match done.result {
            Ok(()) => open.message.method_return(),
            Err(trouble) => refusal(trouble).to_message(&open.message),
        })
    }

    /// Once per service turn, after the events of the modem.
    pub(super) fn line_services_turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "service clock")?.boot_ns;
        for slot in Slot::ALL {
            let owner = Some(self.backend.line(slot).owner);
            if let Some(gone) = self.line_services.session.follow(slot, owner) {
                self.service_done(gone)?;
            }
            self.service_shift(slot, now)?;
        }
        while let Some(row) = self.work.line_services.pop_front() {
            let turn = match (row.command, row.kind) {
                (0x8001, 2) => self
                    .line_services
                    .session
                    .verdict(row.owner, &row.data, now),
                (0x0c06, 3) => {
                    if let Some(kind) = notice::parse(&row.data) {
                        self.line_services.notices[row.owner.slot as usize] =
                            Some((row.owner, kind, now));
                        self.line_event(row.owner, kind.name());
                    }
                    continue;
                }
                (command, 2) => {
                    self.line_services
                        .session
                        .answer(row.owner, command as u8, &row.data, now)
                }
                _ => continue,
            };
            match turn {
                Turn::Wait => (),
                Turn::Send(request) => {
                    if let Some(open) = &mut self.line_services.open {
                        open.request = Some(request);
                        open.until_ns = now.saturating_add(PORT_NS);
                    }
                }
                Turn::Done(done) => self.service_done(done)?,
            }
        }
        if self.line_services.expired(now) {
            if let Some(done) = self.line_services.session.unsent() {
                self.service_done(done)?;
            }
        }
        if let Some(late) = self.line_services.session.tick(now) {
            self.service_done(late)?;
        }
        self.service_send(now)?;
        self.call_notices(now)?;
        let revision = self.line_services.session.revision();
        if std::mem::replace(&mut self.line_services.told, revision) != revision {
            for slot in Slot::ALL {
                self.service_signal(slot)?;
            }
        }
        Ok(())
    }

    fn service_send(&mut self, now: u64) -> Result<()> {
        let Some((owner, service)) = self.line_services.session.active() else {
            return Ok(());
        };
        let Some(request) = self.line_services.due(now) else {
            return Ok(());
        };
        let gate = self.service_gate(owner.slot);
        if gate.call || !gate.registered || gate.allowed == Allowed::Nothing {
            if let Some(done) = self.line_services.session.unsent() {
                self.service_done(done)?;
            }
            return Ok(());
        }
        match self.service_port(owner, &request, now) {
            // An unknown delivery may have reached the network. Its deadline
            // ends the request without a repetition.
            Ok(true) | Err(Error::Aborted) => {
                self.line_services.session.sent();
                eprintln!(
                    "a22x-modemd: SIM{} service {} asked ({})",
                    owner.slot.number(),
                    service.name(),
                    self.service_links()
                );
            }
            Ok(false)
            | Err(Error::InProgress | Error::Stale | Error::Timeout | Error::WrongState) => {
                if let Some(open) = &mut self.line_services.open {
                    open.request = Some(request);
                }
            }
            Err(_) => {
                if let Some(done) = self.line_services.session.unsent() {
                    self.service_done(done)?;
                }
            }
        }
        Ok(())
    }

    /// The mark of one call, told once. It ends with the call object.
    fn mark_forwarded(&mut self, id: Id) -> Result<()> {
        let Ok(object) = self.backend.object(id) else {
            return Ok(());
        };
        if self.line_services.forwarded.contains(&id) {
            return Ok(());
        }
        let path = super::child(id, object.state);
        self.line_services.forwarded.push(id);
        self.send(signal(&path, PROPS, "PropertiesChanged").append3(
            CALL,
            properties! {FORWARDED=>true},
            Vec::<String>::new(),
        ))
    }

    /// Bind a notice to the one call it can mean. With two candidates it is
    /// dropped: a wrong mark is worse than a missing one.
    fn call_notices(&mut self, now: u64) -> Result<()> {
        let backend = &self.backend;
        self.line_services
            .forwarded
            .retain(|&id| backend.object(id).is_ok());
        for id in std::mem::take(&mut self.work.forwarded) {
            self.mark_forwarded(id)?;
        }
        for slot in Slot::ALL {
            let i = slot as usize;
            let owner = self.backend.line(slot).owner;
            let Some((_, kind, since)) =
                self.line_services.notices[i].take_if(|(of, ..)| *of == owner)
            else {
                self.line_services.notices[i] = None;
                continue;
            };
            let (first, second) = {
                let mut calls = self.backend.objects().filter(|o| {
                    o.owner == owner
                        && live(o).is_some_and(|phase| {
                            !kind.forwarded()
                                || o.direction == Direction::Incoming
                                    && matches!(phase, CallState::Incoming | CallState::Waiting)
                                    && !self.line_services.forwarded.contains(&o.id)
                        })
                });
                let first = calls.next().map(|o| (o.id, o.state));
                (first, calls.next().is_some())
            };
            if first.is_none() && now.saturating_sub(since) < NOTICE_NS {
                self.line_services.notices[i] = Some((owner, kind, since));
                continue;
            }
            let Some((id, state)) = first.filter(|_| !second) else {
                continue;
            };
            let path = super::child(id, state);
            if kind.forwarded() {
                self.mark_forwarded(id)?;
            }
            if self.published_radio(slot).is_some() {
                self.send(
                    signal(&line_services(slot), LINE_SERVICES, "CallNotice")
                        .append2(path, kind.name()),
                )?;
            }
        }
        Ok(())
    }
}

fn wish(m: &Message) -> Checked<Change> {
    let bad = |_| crate::bus::invalid();
    let mut args = m.iter_init();
    let _: u64 = args.read().map_err(bad)?;
    let name: &str = args.read().map_err(bad)?;
    let on: bool = args.read().map_err(bad)?;
    let number: String = args.read().map_err(bad)?;
    let seconds: u32 = args.read().map_err(bad)?;
    let seen: u32 = args.read().map_err(bad)?;
    let cost_accepted: bool = args.read().map_err(bad)?;
    Ok(Change {
        service: Service::from_name(name).ok_or_else(|| refusal(Trouble::Invalid))?,
        on,
        number,
        seconds: u8::try_from(seconds).map_err(|_| refusal(Trouble::Invalid))?,
        cost_accepted,
        seen,
    })
}

#[cfg(test)]
#[path = "line_services_tests.rs"]
mod tests;
