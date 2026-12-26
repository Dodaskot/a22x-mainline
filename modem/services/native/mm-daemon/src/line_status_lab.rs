// SPDX-License-Identifier: GPL-2.0-or-later
//! The real manager on a private bus with a scripted modem behind it: the
//! dispatch, the saved files, the queue of mode changes and the publication
//! are those of the service. Only what the modem and the IMS worker report
//! is made up.
use super::*;
use crate::service::ims_live::history::Entry;
use crate::{
    admission::Admission,
    bus::MM,
    mm_wait,
    nodes::Nodes,
    ownership,
    source::{Lines, Source, Witness},
};
use a22x_ims_access::{Kind, Note};
use a22x_n084_io::Networks;
use a22x_profile_native::Status;
use a22x_radio_core::modes::n086::{self as mode, Phase, Record};
use a22x_telephony::{
    backend::{Action, CallState, Id, Outcome, Reason, Start},
    Error,
};
use dbus::blocking::Connection;
use std::time::Duration;

#[derive(Default)]
pub(in crate::service) struct Lab {
    pub(in crate::service) ims: [Option<bool>; 2],
    pub(in crate::service) history: [Option<History>; 2],
    pub(in crate::service) speech: [Option<bool>; 2],
    pub(in crate::service) data: Option<Slot>,
    /// The IMS of the line is steady, so a change of its mode may begin.
    pub(in crate::service) free: [bool; 2],
    /// Whether the modem holds what it was given, None: it stays silent.
    pub(in crate::service) answer: Option<bool>,
    pub(in crate::service) refuse: bool,
    /// After so many answers no further one arrives, the modem still acts.
    pub(in crate::service) answers: usize,
    /// The data session of the phone is up.
    pub(in crate::service) linked: bool,
    /// A line is on its way to its first registration.
    pub(in crate::service) registers: bool,
    /// Commands which the driver drops before the modem sees them.
    pub(in crate::service) lose: usize,
    /// What the modem holds for each SIM, as an MM mask.
    pub(in crate::service) held: [u32; 2],
    /// The commands which change a mode, and how often it was read.
    pub(in crate::service) sent: Vec<(Slot, u32)>,
    pub(in crate::service) reads: [usize; 2],
    rows: [Option<Row>; 2],
    #[cfg(feature = "swu")]
    pub(in crate::service) wifi: wifi::Wifi,
}

#[derive(Clone, Copy)]
struct Row {
    id: u64,
    set: bool,
    requested: u8,
    value: Option<u16>,
}

impl Lab {
    /// The driver and the modem behind one command.
    pub(in crate::service) fn send(
        &mut self,
        slot: Slot,
        set: bool,
        networks: Networks,
    ) -> std::result::Result<bool, Error> {
        let i = slot as usize;
        if set {
            self.sent.push((slot, networks.mask()));
            if self.refuse {
                return Err(Error::Rejected);
            }
        } else {
            self.reads[i] += 1;
        }
        if self.lose > 0 {
            self.lose -= 1;
            return Ok(true);
        }
        if set && self.answer == Some(true) {
            self.held[i] = networks.mask();
        }
        let held = Networks::from_mask(self.held[i]).ok_or(Error::Protocol)?;
        let heard = self.answers > 0;
        self.answers = self.answers.saturating_sub(1);
        self.rows[i] = Some(Row {
            id: self.rows[i].map_or(0, |r| r.id) + 1,
            set,
            requested: if set { networks.code() } else { 0 },
            value: self
                .answer
                .filter(|_| heard)
                .map(|_| if set { 0x8000 } else { held.code().into() }),
        });
        Ok(true)
    }

    pub(in crate::service) fn take(
        &mut self,
        slot: Slot,
        networks: Networks,
    ) -> std::result::Result<bool, Error> {
        self.send(slot, true, networks)
    }

    pub(in crate::service) fn record(&self, owner: Binding) -> Record {
        let row = self.rows[owner.slot as usize];
        let (phase, kind) = match row {
            None => (Phase::None, mode::Kind::None),
            Some(r) => (
                r.value.map_or(Phase::Wait, |_| Phase::Reply),
                if r.set {
                    mode::Kind::Set
                } else {
                    mode::Kind::Get
                },
            ),
        };
        Record {
            slot: owner.slot,
            run_ns: 1,
            card_epoch: owner.generation,
            card_event: owner.generation,
            id: row.map_or(0, |r| r.id),
            seq: 1,
            phase,
            kind,
            requested: row.map_or(0, |r| r.requested),
            value: row.and_then(|r| r.value),
            sent_ns: 1,
            active_ns: 2,
            received_ns: 3,
            faults: 0,
        }
    }
}

/// The real provider of Wi-Fi calling, with an ePDG and SIMs in memory. What
/// the service cannot do yet is a word of the script.
#[cfg(feature = "swu")]
pub(in crate::service) mod wifi {
    use super::super::super::{ims_live::WifiPhone, wifi_calling::Over};
    use super::*;
    use crate::wifi_sound::Health;
    use a22x_wifi_line::cards::Choice;

    pub(in crate::service) struct Wifi {
        pub(in crate::service) phone: WifiPhone,
        pub(in crate::service) over: [Over; 2],
        /// The card of this line is not read yet.
        pub(in crate::service) unread: [bool; 2],
        /// Its own time, four turns to a second, for the sound of a call.
        clock_ns: u64,
        health: Health,
        /// How many of 12 frames in a turn are lost.
        losing: u32,
        strength: u8,
        /// The next attempt, in the time of the provider and of the bus.
        next: [(Option<u64>, Option<u64>); 2],
    }

    impl Default for Wifi {
        fn default() -> Self {
            Self {
                phone: WifiPhone::bench(),
                over: Default::default(),
                unread: [false; 2],
                clock_ns: 1,
                health: Health::default(),
                losing: 0,
                strength: 80,
                next: Default::default(),
            }
        }
    }

    impl Wifi {
        pub(in crate::service) fn now(&self) -> u64 {
            self.clock_ns
        }

        pub(in crate::service) fn turn(
            &mut self,
            owners: [Option<Binding>; 2],
            calling: bool,
            boot_ns: u64,
        ) {
            self.phone.turn(owners, calling);
            self.clock_ns += 250_000_000;
            self.health.played += 12 - self.losing;
            self.health.lost += self.losing;
            for slot in Slot::ALL {
                let (now, at) = self.phone.next_try(slot);
                let known = &mut self.next[slot as usize];
                if known.0 != at {
                    *known = (at, at.map(|at| boot_ns + at.saturating_sub(now)));
                }
            }
        }

        pub(in crate::service) fn sound(&mut self, word: &str) -> bool {
            match word {
                "losing" => self.losing = 4,
                "weak" => self.strength = 15,
                "mute" => self.health.dead = 20,
                "fine" => {
                    (self.losing, self.strength) = (0, 80);
                    self.health.dead = 0;
                }
                _ => return false,
            }
            true
        }

        pub(in crate::service) fn choice(
            &self,
            owner: Binding,
        ) -> Option<(Choice, String, &'static str)> {
            if self.unread[owner.slot as usize] {
                return None;
            }
            self.phone.choice(owner)
        }

        pub(in crate::service) fn choose_wifi(&mut self, owner: Binding, choice: Choice) -> bool {
            self.phone.ask(owner, choice)
        }

        pub(in crate::service) fn wifi_roaming(&self, owner: Binding) -> bool {
            self.phone.roaming(owner)
        }

        pub(in crate::service) fn wifi_first(&self, owner: Binding) -> bool {
            self.phone.first(owner)
        }

        pub(in crate::service) fn choose_wifi_first(&mut self, owner: Binding, on: bool) -> bool {
            self.phone.ask_first(owner, on)
        }

        pub(in crate::service) fn choose_wifi_roaming(&mut self, owner: Binding, on: bool) -> bool {
            self.phone.ask_roaming(owner, on)
        }

        pub(in crate::service) fn over(&self, slot: Slot) -> Over {
            let said = self.over[slot as usize];
            let (registered, call) = self.phone.over(slot);
            Over {
                registered: registered || said.registered,
                call: call || said.call,
                next_ns: self.next[slot as usize].1,
                health: Some(self.health),
                strength: Some(self.strength),
                ..said
            }
        }
    }
}

pub(in crate::service) struct Bench<'a> {
    pub(in crate::service) m: Manager<'a>,
    source: Source,
    calls: Vec<Id>,
    sequence: u64,
}

impl<'a> Bench<'a> {
    pub(in crate::service) fn new(bus: &'a Connection, policy: &'a Admission) -> Result<Self> {
        let mut m = Manager::new(bus, 0, None, None, 41_333_789_012)?;
        m.policy = Some(policy);
        m.work.bench = std::env::var_os("A22X_BENCH_VOICE").is_some();
        let saved = policy.profile.saved_networks().ok_or("saved modes")?;
        m.modes = Some(crate::modes::Controller::startup(saved));
        m.line_status.lab = Some(Lab {
            ims: [Some(true); 2],
            history: [Some(History::default()); 2],
            speech: [Some(true); 2],
            data: Some(Slot::One),
            free: [true; 2],
            answer: Some(true),
            answers: usize::MAX,
            held: [30, 14],
            ..Lab::default()
        });
        m.data_seen = Some(Slot::One);
        m.update(crate::startup_tests::ready(), false)?;
        ownership::claim(bus, &[MM], None)?;
        Ok(Self {
            m,
            source: Source::new(Nodes::none(), 1, None).map_err(|_| "source")?,
            calls: vec![],
            sequence: 0,
        })
    }

    pub(in crate::service) fn lab(&mut self) -> &mut Lab {
        self.m.line_status.lab.as_mut().unwrap()
    }

    /// One turn of the service without the modem port.
    pub(in crate::service) fn turn(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        if self.m.sim_locks.lab.is_some() {
            self.m.sim_locks_turn(now)?;
        }
        self.m.modes_turn(&self.source, now)?;
        self.m.line_services_turn()?;
        self.m.mobile_data_turn()?;
        self.m.announce_modes([false; 2])?;
        #[cfg(feature = "swu")]
        self.wifi_turn();
        self.m.publish()
    }

    /// The provider follows the cards and the calls of this bench.
    #[cfg(feature = "swu")]
    fn wifi_turn(&mut self) {
        let owners = Slot::ALL.map(|slot| self.m.authority_binding(slot));
        let calling = self.m.work.ims_voice_pending(&self.m.backend);
        let now = a22x_n084_io::clock().map_or(0, |c| c.boot_ns);
        self.lab().wifi.turn(owners, calling, now);
    }

    /// away: this line has no mobile IMS, as in flight mode.
    #[cfg(feature = "swu")]
    pub(in crate::service) fn wifi(&mut self, slot: Slot, word: &str) -> Result<()> {
        let i = slot as usize;
        self.wifi_turn();
        let wifi = &mut self.lab().wifi;
        match word {
            "voice" => wifi.over.iter_mut().for_each(|o| o.voice = true),
            "registered" => wifi.over[i].registered = true,
            "call" => wifi.over[i].call = true,
            "call-ends" => wifi.over[i].call = false,
            "lost" => {
                wifi.over[i].registered = false;
                wifi.over[i].call = false;
            }
            "unread" => wifi.unread[i] = true,
            "read" => wifi.unread[i] = false,
            _ if wifi.sound(word) => {}
            "sound" => {
                wifi.over.iter_mut().for_each(|o| o.voice = true);
                wifi.phone.word(slot, word);
            }
            _ if wifi.phone.word(slot, word) => {}
            _ => return Err("wifi word".into()),
        }
        self.turn()
    }

    /// Answer clients for a while, with a turn at least every 20 ms.
    pub(in crate::service) fn serve(&mut self, span: Duration) -> Result<()> {
        let end = std::time::Instant::now() + span;
        while std::time::Instant::now() < end {
            let step = mm_wait::Deadline::after(|| Duration::from_millis(20))?;
            let bus = self.m.connection;
            let (message, _) = mm_wait::wait(bus.channel(), step, &[])?;
            if let Some(message) = message {
                self.m.accept(message)?;
            }
            self.turn()?;
            bus.channel().flush();
        }
        Ok(())
    }

    pub(in crate::service) fn lines(&mut self, change: impl FnOnce(&mut Lines)) -> Result<()> {
        let mut lines = self.m.radios;
        change(&mut lines);
        self.m.update(lines, true)
    }

    /// Take the card out and put another one into the same holder.
    pub(in crate::service) fn swap(&mut self, slot: Slot) -> Result<()> {
        let i = slot as usize;
        let mut next = self.m.radios[i].ok_or("card")?;
        next.owner = match next.owner {
            Witness::Primary(event) => Witness::Primary(event + 1),
            Witness::Secondary(mut generation) => {
                generation.serial += 1;
                generation.card.epoch += 1;
                generation.card.card_event += 3;
                Witness::Secondary(generation)
            }
        };
        self.lines(|l| l[i] = None)?;
        #[cfg(feature = "swu")]
        self.lab().wifi.phone.replace_card(slot);
        self.serve(Duration::from_millis(60))?;
        self.lines(|l| l[i] = Some(next))
    }

    pub(in crate::service) fn call(&mut self, slot: Slot, on: bool) -> Result<()> {
        if on {
            self.sequence += 1;
            let owner = self.m.backend.line(slot).owner;
            let id = self
                .m
                .backend
                .incoming(owner, self.sequence, "0000".into(), None)
                .map_err(|_| "call")?;
            self.calls.push(id);
            // The voice service would say so once it knows the caller.
            self.m.work.announce.push(id);
        } else {
            for id in std::mem::take(&mut self.calls) {
                let owner = self.m.backend.object(id).map_err(|_| "call")?.owner;
                self.m
                    .backend
                    .call_progress(owner, id, CallState::Ended)
                    .map_err(|_| "end")?;
            }
        }
        Ok(())
    }

    /// The user dials here without a modem: whatever would go to it fails.
    /// The journal of the writer is there, for this line.
    pub(super) fn dialer(&mut self, slot: Slot) -> Result<()> {
        let owner = self.m.backend.line(slot).owner;
        let (io, _) = crate::transport::Transport::interface_fixture(owner);
        self.m.work = crate::engine::Work::new(Some(io));
        self.m.work.bench = true;
        for slot in Slot::ALL {
            let owner = self.m.backend.line(slot).owner;
            let voice = &mut self.m.work.voice;
            let _ = voice.seed(owner, 0);
            voice
                .registration(owner, false, true, false)
                .map_err(|_| "voice")?;
        }
        Ok(())
    }

    /// These cards without a network, and the user dials here on one of them
    /// without a modem. The writer of the bench belongs to this one line.
    pub(super) fn cards(&mut self, cards: [Option<Status>; 2], way: Slot) -> Result<()> {
        let mut lines = crate::startup_tests::ready();
        for (line, card) in lines.iter_mut().zip(cards) {
            let Some(state) = card else {
                *line = None;
                continue;
            };
            let r = line.as_mut().unwrap();
            (r.registration, r.access, r.packet) = (2, 0, 0);
            (r.packet_code, r.circuit) = (None, false);
            (r.status, r.card, r.unlock) = match state {
                Status::Pin => (LineState::Pin, state, 2),
                Status::Puk => (LineState::Puk, state, 4),
                // No code opens it any more.
                Status::Blocked => (LineState::Pin, state, 0),
                _ => (LineState::Searching, Status::Ready, 1),
            };
            match &mut r.owner {
                Witness::Primary(event) => *event += 1,
                Witness::Secondary(g) => {
                    g.serial += 1;
                    g.card.card_event += 1;
                }
            }
        }
        if cards == [None; 2] {
            let none = crate::source::Publication::empty(41_333_789_012);
            self.m.update(none, true)?;
        } else {
            self.m.update(lines, true)?;
        }
        let owner = Binding {
            slot: way,
            generation: self.m.backend.line(way).owner.generation.max(1),
        };
        let (io, _) = crate::transport::Transport::interface_fixture(owner);
        self.m.work = crate::engine::Work::new(Some(io));
        self.m.work.bench = true;
        for slot in Slot::ALL {
            let line = self.m.backend.line(slot);
            if line.state.unlocked() {
                let voice = &mut self.m.work.voice;
                let _ = voice.seed(line.owner, 0);
                voice
                    .registration(line.owner, false, true, false)
                    .map_err(|_| "voice")?;
            }
        }
        self.m.help_turn()?;
        self.m.help_aged();
        self.m.help_turn()
    }

    /// The same as `flight_seen`, with any cards.
    pub(super) fn flight_read(&mut self) {
        let off = self.m.flight_mode();
        self.m.work.flight = off;
        self.m.authority.observe_blocked(Some(off));
        self.m.refresh_authority().unwrap();
        self.m.help_turn().unwrap();
    }

    /// What the service reads of flight mode in each of its turns.
    pub(super) fn flight_seen(&mut self) {
        let off = self.m.flight_mode();
        self.m.work.flight = off;
        self.m.authority.observe_blocked(Some(off));
        self.m.refresh_authority().unwrap();
        assert_eq!(self.m.authority_binding(Slot::One).is_none(), off);
    }

    /// Whether a call of this line waits for its one start without a client.
    pub(super) fn starts_later(&mut self, slot: Slot) -> bool {
        self.m.outgoing_turn().unwrap();
        self.m.work.redial.is_some_and(|(o, _)| o.slot == slot)
    }

    /// That call ends, as it does without a network after a minute.
    pub(super) fn forget_call(&mut self) -> Result<()> {
        if let Some((owner, id)) = self.m.work.redial.take() {
            self.m.backend.refuse_draft(owner, id).map_err(|_| "end")?;
        }
        Ok(())
    }

    /// The calls of the bench are answered.
    pub(in crate::service) fn answer(&mut self) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        for id in self.calls.clone() {
            let backend = &mut self.m.backend;
            let asked = backend.begin(id, Action::Answer, now).map_err(|_| "ask")?;
            if let Start::Submit(ticket) = asked {
                backend
                    .finish(ticket, Outcome::Confirmed, now)
                    .map_err(|_| "answer")?;
            }
        }
        Ok(())
    }

    /// A call which is being spoken.
    pub(in crate::service) fn answered(&mut self, slot: Slot) -> Result<()> {
        self.call(slot, true)?;
        let id = *self.calls.last().ok_or("call")?;
        let owner = self.m.backend.object(id).map_err(|_| "call")?.owner;
        self.m
            .backend
            .call_observed(owner, id, CallState::Active, Reason::Accepted)
            .map_err(|_| "answer".into())
    }

    /// The registration owner of one line as its worker would drive it.
    pub(in crate::service) fn ims(&mut self, slot: Slot, word: &str) -> Result<()> {
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        let i = slot as usize;
        let owner = self.m.backend.line(slot).owner;
        let lab = self.lab();
        let history = lab.history[i].get_or_insert_default();
        history.follow(Some(owner));
        history.connected = Some(word != "no-connection");
        let mut entries = |list: &[Entry]| {
            for entry in list {
                history.entry(*entry, now);
            }
        };
        let state = match word {
            "up" => {
                entries(&[Entry::Note(Note::Registered(3600))]);
                Some(true)
            }
            "refused" => {
                entries(&[Entry::Try(Kind::Initial), Entry::Note(Note::Status(403))]);
                Some(false)
            }
            "silent" => {
                entries(&[Entry::Try(Kind::Initial), Entry::Note(Note::Timeout)]);
                Some(false)
            }
            "no-connection" => None,
            _ => return Err("ims word".into()),
        };
        history.state(state, now);
        lab.ims[i] = state;
        lab.speech[i] = (state == Some(true)).then_some(true);
        self.turn()
    }
}
