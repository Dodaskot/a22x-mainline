// SPDX-License-Identifier: GPL-2.0-or-later
//! The real dispatch of the manager on a private bus. The modem port is a
//! list in memory: no node is opened and no network is asked.
use super::*;
use crate::{
    bus::{EXT, MM, ROOT},
    engine::ServiceRow,
    mm_wait, ownership,
    startup_tests::{ready, Fixture},
};
use a22x_telephony::backend::Reason;
use dbus::{channel::Sender, MessageType};
use std::{collections::HashMap, os::unix::fs::MetadataExt, time::Duration};

#[derive(Default)]
pub(super) struct Lab {
    pub allowed: Allowed,
    pub sent: Vec<(Binding, u8, bool, Vec<u8>)>,
    pub refuse: Option<Error>,
    pub links: [Link; 2],
}

impl Lab {
    pub(super) fn write(
        &mut self,
        owner: Binding,
        request: &Request,
    ) -> std::result::Result<bool, Error> {
        match self.refuse {
            Some(error) => Err(error),
            None => {
                let row = (owner, request.sub, request.set, request.body().to_vec());
                self.sent.push(row);
                Ok(true)
            }
        }
    }
}

type Table = (u32, bool, bool, Vec<Row>);

struct Bench<'a> {
    bus: &'a Fixture,
    m: Manager<'a>,
}

impl<'a> Bench<'a> {
    fn new(bus: &'a Fixture, allowed: Allowed) -> Result<Self> {
        let uid = std::fs::metadata(".")?.uid();
        let mut m = Manager::new(&bus.owner, uid, None, None, 41_333_789_012)?;
        m.update(ready(), false)?;
        ownership::claim(&bus.owner, &[MM], None)?;
        m.line_services.lab = Some(Lab {
            allowed,
            ..Lab::default()
        });
        m.line_services_turn()?;
        bus.observer.add_match_no_cb(&format!(
            "type='signal',sender='{}',interface='{LINE_SERVICES}'",
            bus.owner.unique_name()
        ))?;
        Ok(Self { bus, m })
    }

    fn lab(&mut self) -> &mut Lab {
        self.m.line_services.lab.as_mut().unwrap()
    }

    fn epoch(&self, slot: Slot) -> u64 {
        self.m.generations()[slot as usize]
    }

    fn call(&self, slot: Slot, member: &str) -> Message {
        Message::new_method_call(
            &*self.bus.owner.unique_name(),
            line_services(slot),
            LINE_SERVICES,
            member,
        )
        .unwrap()
        .append1(self.epoch(slot))
    }

    fn next(conn: &dbus::blocking::Connection) -> Result<Option<Message>> {
        let until = mm_wait::Deadline::after(|| Duration::from_millis(400))?;
        while !until.due()? {
            let (msg, _) = mm_wait::wait(conn.channel(), until, &[])?;
            let Some(msg) = msg else { return Ok(None) };
            if msg.msg_type() != MessageType::Signal {
                return Ok(Some(msg));
            }
        }
        Ok(None)
    }

    /// Hand one request to the manager. `None` keeps the client waiting.
    fn ask(&mut self, mut call: Message) -> Result<Option<Message>> {
        call.set_auto_start(false);
        self.bus.observer.send(call).map_err(|_| "observer")?;
        self.bus.observer.channel().flush();
        let request = Self::next(&self.bus.owner)?.ok_or("no request")?;
        self.m.accept(request)?;
        self.m.line_services_turn()?;
        self.answer()
    }

    fn answer(&mut self) -> Result<Option<Message>> {
        self.bus.owner.channel().flush();
        Self::next(&self.bus.observer)
    }

    fn row(&mut self, owner: Binding, command: u16, kind: u8, data: &[u8]) -> Result<()> {
        self.m.work.line_services.push_back(ServiceRow {
            owner,
            command,
            kind,
            data: data.to_vec(),
        });
        self.m.line_services_turn()
    }

    fn table(&mut self, slot: Slot) -> Result<HashMap<String, Row>> {
        let reply = self
            .ask(self.call(slot, "GetServices"))?
            .ok_or("no table")?;
        let (_, _, _, rows): Table = {
            let mut args = reply.iter_init();
            (args.read()?, args.read()?, args.read()?, args.read()?)
        };
        Ok(rows.into_iter().map(|r| (r.0.clone(), r)).collect())
    }

    fn shown(&mut self, slot: Slot, name: &str) -> Result<(String, String)> {
        let row = self.table(slot)?.remove(name).ok_or("row")?;
        Ok((row.1, row.4))
    }
}

fn error(reply: Option<Message>, name: &str) {
    let mut reply = reply.expect("a refusal");
    assert_eq!(reply.msg_type(), MessageType::Error);
    let full = format!("{LINE_SERVICES}.Error.{name}");
    let error = reply.as_result().unwrap_err();
    assert_eq!(error.name(), Some(full.as_str()));
}

fn pair(state: &str, trouble: &str) -> (String, String) {
    (state.into(), trouble.into())
}

#[test]
fn nothing_is_asked_unless_the_administrator_allows_it() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Nothing)?;
    let reply = b.ask(b.call(Slot::One, "GetServices"))?.unwrap();
    let mut args = reply.iter_init();
    let (_, read, change, rows): Table = (args.read()?, args.read()?, args.read()?, args.read()?);
    assert!(!read && !change);
    assert_eq!(rows.len(), Service::ALL.len());
    // Unknown is a word of its own, with no age.
    assert!(rows
        .iter()
        .all(|r| r.1 == "unknown" && r.4.is_empty() && r.5 == u32::MAX));
    let call = b.call(Slot::One, "Read").append1("waiting");
    error(b.ask(call)?, "Disabled");
    let change = ("waiting", true, "", 0u32, 0u32, true);
    let call = b
        .call(Slot::One, "Change")
        .append3(change.0, change.1, change.2)
        .append3(change.3, change.4, change.5);
    error(b.ask(call)?, "Disabled");
    assert!(b.lab().sent.is_empty());

    // Reading alone does not open the change.
    b.lab().allowed = Allowed::Read;
    let call = b
        .call(Slot::One, "Change")
        .append3("waiting", true, "")
        .append3(0u32, 0u32, true);
    error(b.ask(call)?, "Disabled");
    let call = b.call(Slot::One, "Read").append1("barring");
    error(b.ask(call)?, "Invalid");
    assert!(b.lab().sent.is_empty());
    Ok(())
}

#[test]
fn each_line_has_its_own_answer_and_a_refusal_makes_it_unknown() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Read)?;
    let owners = Slot::ALL.map(|s| b.m.backend.line(s).owner);
    let call = b.call(Slot::Two, "Read").append1("forward-busy");
    assert!(b.ask(call)?.is_none(), "answered before its network");
    assert_eq!(b.lab().sent, [(owners[1], 5, false, vec![2, 0x11])]);
    // A second client, also of the other line, is told at once.
    let call = b.call(Slot::One, "Read").append1("waiting");
    error(b.ask(call)?, "Busy");
    let mut data = vec![2, 1, 0x11, 2, 0, 6, 0x11];
    data.extend(b"000123");
    data.resize(89, 0);
    // The same bytes on the port of the other card mean nothing here.
    b.row(owners[0], 0x0c05, 2, &data)?;
    assert!(b.answer()?.is_none());
    b.row(owners[1], 0x0c05, 2, &data)?;
    assert_eq!(b.answer()?.unwrap().msg_type(), MessageType::MethodReturn);
    let row = b.table(Slot::Two)?.remove("forward-busy").unwrap();
    assert_eq!(
        (row.1.as_str(), row.3.as_str(), row.5),
        ("on", "+000123", 0)
    );
    assert_eq!(b.shown(Slot::One, "forward-busy")?, pair("unknown", ""));

    let call = b.call(Slot::Two, "Read").append1("forward-busy");
    assert!(b.ask(call)?.is_none());
    b.row(owners[1], 0x8001, 2, &[0x0c, 5, 2, 0x24, 0x81])?;
    error(b.answer()?, "Refused");
    // One attempt: the refusal is final and nothing else goes out.
    for _ in 0..3 {
        b.m.line_services_turn()?;
    }
    assert_eq!(
        b.shown(Slot::Two, "forward-busy")?,
        pair("unknown", "refused")
    );
    assert_eq!(b.lab().sent.len(), 2);
    Ok(())
}

#[test]
fn a_line_which_leaves_lte_ends_its_reading_and_is_not_asked_again() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Read)?;
    let owner = b.m.backend.line(Slot::One).owner;
    let good = Link {
        packet: true,
        ims: true,
    };
    b.lab().links = [good; 2];
    let call = b.call(Slot::One, "Read").append1("waiting");
    assert!(b.ask(call)?.is_none());
    b.lab().links[0] = Link::default();
    b.m.line_services_turn()?;
    error(b.answer()?, "FellBack");
    b.row(owner, 0x0c01, 2, &[1, 0x11, 2])?;
    assert_eq!(b.shown(Slot::One, "waiting")?, pair("unknown", "fell-back"));
    let call = b.call(Slot::One, "Read").append1("waiting");
    error(b.ask(call)?, "FellBack");
    assert_eq!(b.lab().sent.len(), 1);
    // Coming back asks nothing by itself either.
    b.lab().links[0] = good;
    b.m.line_services_turn()?;
    assert_eq!(b.lab().sent.len(), 1);
    assert_eq!(b.shown(Slot::One, "waiting")?, pair("unknown", "fell-back"));
    Ok(())
}

#[test]
fn the_forwarding_indicator_needs_a_confirmed_voice_rule_of_this_card() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Read)?;
    let owner = b.m.backend.line(Slot::One).owner;
    let shown = |b: &Bench<'_>| {
        Slot::ALL.map(|s| {
            let object = b.m.line_services_object(s).unwrap();
            object[LINE_SERVICES]["ForwardAlways"]
                .0
                .as_str()
                .unwrap()
                .to_owned()
        })
    };
    assert_eq!(shown(&b), ["unknown", "unknown"]);
    for (reason, class, status, state) in [
        // Forwarding when busy, then for video only.
        (2, 0x11, 2, "unknown"),
        (1, 0x25, 2, "absent"),
        (1, 0x11, 2, "on"),
        (1, 0x11, 4, "off"),
        (1, 0x11, 2, "on"),
    ] {
        let name = ["", "forward-always", "forward-busy"][usize::from(reason)];
        let call = b.call(Slot::One, "Read").append1(name);
        assert!(b.ask(call)?.is_none());
        let mut data = vec![reason, 1, class, status];
        data.resize(89, 0);
        b.row(owner, 0x0c05, 2, &data)?;
        b.answer()?.unwrap();
        assert_eq!(shown(&b), [state, "unknown"]);
    }
    let mut lines = ready();
    if let Some(radio) = &mut lines[0] {
        radio.owner = crate::source::Witness::Primary(3);
    }
    b.m.update(lines, true)?;
    b.m.line_services_turn()?;
    assert_eq!(shown(&b), ["unknown", "unknown"]);
    Ok(())
}

#[test]
fn a_change_returns_only_after_the_second_reading() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Change)?;
    let owner = b.m.backend.line(Slot::One).owner;
    let call = b.call(Slot::One, "Read").append1("waiting");
    assert!(b.ask(call)?.is_none());
    b.row(owner, 0x0c01, 2, &[1, 0x11, 1])?;
    b.answer()?.unwrap();
    let revision = b.table(Slot::One)?["waiting"].6;
    let wish = |b: &Bench<'_>, seen: u32, paid: bool| {
        b.call(Slot::One, "Change")
            .append3("waiting", true, "")
            .append3(0u32, seen, paid)
    };
    let call = wish(&b, revision.wrapping_add(1), true);
    error(b.ask(call)?, "Unseen");
    let call = wish(&b, revision, false);
    error(b.ask(call)?, "Cost");
    let call = wish(&b, revision, true);
    assert!(b.ask(call)?.is_none());
    b.row(owner, 0x8001, 2, &[0x0c, 1, 3, 0, 0x80])?;
    assert!(b.answer()?.is_none(), "an accepted write is no result");
    assert_eq!(b.shown(Slot::One, "waiting")?.0, "off");
    b.row(owner, 0x0c01, 2, &[1, 0x11, 2])?;
    assert_eq!(b.answer()?.unwrap().msg_type(), MessageType::MethodReturn);
    assert_eq!(b.shown(Slot::One, "waiting")?, pair("on", ""));
    let sent: Vec<_> = b.lab().sent.iter().map(|s| (s.2, s.3.clone())).collect();
    let read = (false, vec![0x11]);
    assert_eq!(sent, [read.clone(), (true, vec![0x11, 3]), read]);
    Ok(())
}

#[test]
fn a_replaced_card_ends_the_request_and_forgets_the_state() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Read)?;
    let old = b.m.backend.line(Slot::One).owner;
    let call = b.call(Slot::One, "Read").append1("waiting");
    b.ask(call)?;
    b.row(old, 0x0c01, 2, &[1, 0x11, 2])?;
    b.answer()?.unwrap();
    let call = b.call(Slot::One, "Read").append1("forward-always");
    let stale = b.call(Slot::One, "GetServices");
    assert!(b.ask(call)?.is_none());
    let mut lines = ready();
    if let Some(radio) = &mut lines[0] {
        radio.owner = crate::source::Witness::Primary(3);
    }
    b.m.update(lines, true)?;
    b.m.line_services_turn()?;
    error(b.answer()?, "Withdrawn");
    let fresh = b.m.backend.line(Slot::One).owner;
    assert_ne!(old, fresh);
    // The late row of the old card, then a client with the old epoch.
    b.row(old, 0x0c05, 2, &[1, 0])?;
    assert_eq!(b.shown(Slot::One, "waiting")?, pair("unknown", ""));
    assert_eq!(b.shown(Slot::One, "forward-always")?, pair("unknown", ""));
    error(b.ask(stale)?, "Withdrawn");
    Ok(())
}

#[test]
fn a_call_or_a_busy_port_sends_nothing() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Change)?;
    let two = b.m.backend.line(Slot::Two).owner;
    let id = b.m.backend.incoming(two, 1, "000".into(), None).unwrap();
    let call = b.call(Slot::One, "Read").append1("waiting");
    error(b.ask(call)?, "Call");
    b.m.backend
        .call_progress(two, id, CallState::Ended)
        .unwrap();
    // A port which refuses for a moment is tried again, then given up.
    b.lab().refuse = Some(Error::InProgress);
    let call = b.call(Slot::One, "Read").append1("waiting");
    assert!(b.ask(call)?.is_none());
    assert!(b.m.line_services.open.as_ref().unwrap().request.is_some());
    b.m.line_services.open.as_mut().unwrap().until_ns = 1;
    b.m.line_services_turn()?;
    error(b.answer()?, "Busy");
    assert!(b.lab().sent.is_empty());
    assert_eq!(b.shown(Slot::One, "waiting")?, pair("unknown", "busy"));
    Ok(())
}

#[test]
fn a_forwarded_call_is_marked_once_and_never_by_guess() -> Result<()> {
    let bus = Fixture::new()?;
    let mut b = Bench::new(&bus, Allowed::Nothing)?;
    let owners = Slot::ALL.map(|s| b.m.backend.line(s).owner);
    let mark = |b: &Bench<'_>, id: Id| {
        let view = b.m.object_view(b.m.backend.object(id).unwrap());
        view[CALL][FORWARDED].0.as_u64()
    };
    // The notice first, then its call. The other line rings with the same
    // number in between and takes nothing over.
    b.row(owners[0], 0x0c06, 3, &[0x33, 0, 0, 0, 0, 0])?;
    let backend = &mut b.m.backend;
    let other = backend.incoming(owners[1], 1, "000".into(), None).unwrap();
    b.m.line_services_turn()?;
    let backend = &mut b.m.backend;
    backend
        .call_progress(owners[1], other, CallState::Ended)
        .unwrap();
    let own = backend.incoming(owners[0], 1, "000".into(), None).unwrap();
    b.m.line_services_turn()?;
    b.m.line_services_turn()?;
    assert_eq!((mark(&b, own), mark(&b, other)), (Some(1), Some(0)));
    assert_eq!(b.m.line_services.forwarded, [own]);
    // During this call a second one waits. Only the waiting one can be meant.
    let backend = &mut b.m.backend;
    backend
        .call_observed(owners[0], own, CallState::Active, Reason::Accepted)
        .unwrap();
    let waiting = backend
        .incoming_waiting(owners[0], 2, "001".into())
        .unwrap();
    b.row(owners[0], 0x0c06, 3, &[0x33, 0, 0, 0, 0, 0])?;
    assert_eq!(mark(&b, waiting), Some(1));
    // Held or resumed by the peer: with two calls it names neither.
    b.row(owners[0], 0x0c06, 3, &[0x61, 0, 0, 0, 0, 0])?;
    assert!(b.m.line_services.notices.iter().all(Option::is_none));
    // An event without a call soon stops waiting for one.
    b.row(owners[1], 0x0c06, 3, &[0x33, 0, 0, 0, 0, 0])?;
    b.m.line_services.notices[1].as_mut().unwrap().2 = 0;
    b.m.line_services_turn()?;
    assert!(b.m.line_services.notices[1].is_none());
    // The finished call keeps its mark for the history, a deleted one is gone.
    let backend = &mut b.m.backend;
    backend
        .call_progress(owners[0], own, CallState::Ended)
        .unwrap();
    assert_eq!(mark(&b, own), Some(1));
    b.m.backend.delete(owners[0], own).unwrap();
    b.m.line_services_turn()?;
    assert_eq!(b.m.line_services.forwarded, [waiting]);
    // The INVITE of a VoLTE call names its own call, no guess is needed.
    b.m.work.forwarded.extend([waiting, waiting]);
    b.m.line_services_turn()?;
    assert_eq!(b.m.line_services.forwarded, [waiting]);
    b.m.work.forwarded.push(own);
    b.m.line_services_turn()?;
    assert_eq!(b.m.line_services.forwarded, [waiting]);
    Ok(())
}

#[test]
fn volte_keeps_its_choice_and_names_what_stops_it() {
    const LTE: u32 = 1 << 14;
    const NR: u32 = 1 << 15;
    for (flight, modes, registered, access, limit) in [
        (false, Some(30), true, LTE, ""),
        (false, Some(14), true, LTE, ""),
        // LTE with an additional NR carrier.
        (false, Some(30), true, LTE | NR, ""),
        (false, None, true, LTE, ""),
        (false, Some(30), true, NR, "no-lte"),
        (false, Some(30), true, 1 << 5, "no-lte"),
        (false, Some(30), false, 0, "no-service"),
        (false, Some(6), true, 1 << 5, "network-mode"),
        (false, Some(2), false, 0, "network-mode"),
        (true, Some(6), false, 0, "flight"),
    ] {
        assert_eq!(volte_limit(flight, modes, registered, access), limit);
    }
    assert_eq!(
        [None, Some(false), Some(true)].map(availability),
        ["unknown", "unavailable", "available"]
    );
}

#[test]
fn the_object_and_its_errors_have_valid_names() {
    for slot in Slot::ALL {
        assert_eq!(line_services_slot(&line_services(slot)), Some(slot));
        assert_eq!(line_services_slot(&modem(slot)), None);
    }
    assert!(!crate::bus::mm_interface(LINE_SERVICES));
    assert_ne!(ROOT, &*line_services(Slot::One));
    assert_ne!(EXT, LINE_SERVICES);
    for trouble in [
        Trouble::Disabled,
        Trouble::NotRegistered,
        Trouble::Refused(1),
        Trouble::NoAnswer,
    ] {
        let name = error_name(trouble);
        assert!(
            dbus::strings::ErrorName::new(name.clone()).is_ok(),
            "{name}"
        );
    }
    assert!(error_name(Trouble::NotRegistered).ends_with(".Error.NotRegistered"));
}
