//! One physical audio lease across both slots. Keep each slot's effect counter
//! for its whole generation, including intervals with no active call.
use crate::transport::{Attempt, Output, Transport};
use a22x_audio_core::{
    Binding, Command, Error, Event, Helper, Id, Outcome, Properties, Reply, Request, Session,
    Signal, State, Update,
};
use a22x_audio_io::{AudioIo, Notice};
use a22x_n084_io::{clock, Delivery};
use a22x_telephony::backend::Backend;
use a22x_voice_service::{self as voice, AudioSnapshot};
use std::time::Duration;

mod headsets;
mod media;
mod shutdown;
#[cfg(all(feature = "service", not(feature = "guest")))]
pub(crate) use shutdown::shutdown;

#[cfg(not(feature = "service"))]
#[path = "fixture_audio.rs"]
pub(crate) mod fixture;
type Result<T> = std::result::Result<T, Error>;
fn now() -> Result<u64> {
    Ok(clock()?.boot_ns)
}
fn count(serial: &mut u64) -> Result<u64> {
    *serial = serial.checked_add(1).ok_or(Error::TooMany)?;
    Ok(*serial)
}

pub struct Controller {
    io: AudioIo,
    auto: bool,
    discovery: headsets::Discovery<(Session, Id)>,
    state: [Option<(Binding, State)>; 2],
    focus: Option<Attempt>,
    last: AudioSnapshot,
    stopping: bool,
    retiring: bool,
    closing: bool,
    failed: bool,
}

impl Controller {
    #[cfg(not(feature = "guest"))]
    pub fn new(io: AudioIo) -> Self {
        Self {
            io,
            auto: std::env::var_os("A22X_BT_AUTO").is_none_or(|v| v == "1"),
            discovery: headsets::Discovery::new(),
            state: [None, None],
            focus: None,
            last: AudioSnapshot::default(),
            stopping: false,
            retiring: false,
            closing: false,
            failed: false,
        }
    }
    fn owner(&self) -> Option<Binding> {
        self.focus.map(|f| f.owner)
    }
    fn selected(&self) -> bool {
        cfg!(all(feature = "service", not(feature = "guest"))) && self.io.selected_runtime()
    }
    pub(crate) fn ims_path(&self) -> Option<(Binding, Id)> {
        Some((self.owner()?, self.last.calls().volte_path?))
    }
    pub(crate) fn cancel_tones(&mut self, call: Id) -> Result<()> {
        if let Some(owner) = self.owner() {
            self.current(owner)?.cancel_tones(call);
        }
        Ok(())
    }
    fn get(&self) -> Option<&State> {
        let owner = self.owner()?;
        self.state[owner.slot as usize]
            .as_ref()
            .filter(|(o, _)| *o == owner)
            .map(|(_, s)| s)
    }
    fn current(&mut self, owner: Binding) -> Result<&mut State> {
        if self.owner() != Some(owner) {
            return Err(Error::Stale);
        }
        self.state[owner.slot as usize]
            .as_mut()
            .filter(|(o, _)| *o == owner)
            .map(|(_, s)| s)
            .ok_or(Error::Stale)
    }
    pub fn properties(&self) -> Properties {
        let mut p = self.get().map(State::properties).unwrap_or_default();
        p.bluetooth_blocked |= self.io.pending_release().is_some();
        p
    }
    pub fn wait(&self) -> Option<Duration> {
        let time = now().ok()?;
        self.io
            .deadline_ns()
            .into_iter()
            .chain(self.get().and_then(State::deadline_ns))
            .min()
            .map(|limit| Duration::from_nanos(limit.saturating_sub(time)))
    }
    pub fn blocked(&self, owner: Binding) -> bool {
        self.closing
            || self.owner().is_some_and(|held| held != owner)
            || self.stopping
            || self.failed
            || self.retiring
            || self.io.pending_release().is_some()
            || self.io.uncertain().is_some()
            || self.get().is_some_and(State::uncertain)
    }
    #[cfg(not(feature = "guest"))]
    pub fn idle(&self) -> bool {
        !self.failed
            && !self.stopping
            && !self.retiring
            && self.io.pending_release().is_none()
            && self.io.uncertain().is_none()
            && self.get().is_none_or(State::quiescent)
    }
    pub fn local(&self) -> bool {
        // The core can already have cleared its public Bluetooth properties
        // while the actual helper still owes the exact reverted token.
        self.io.local_route_ready()
            && !self.closing
            && !self.stopping
            && !self.retiring
            && !self.failed
            && self.get().is_none_or(State::local_audio_ready)
    }
    pub fn tone_on(&self) -> bool {
        self.get().is_some_and(State::tone_on)
    }

    // Every local process or file effect is covered by the same durable
    // session marker until helper reaping, route return, and file cleanup.
    // Tone submissions additionally need unique n084 I/O serials.
    // The start authorization ages even while the journal is flushed.
    // The matching stop is a distinct, already required cleanup operation.
    // Give that operation its own I/O window only once the mark is durable.
    fn tone_deadline(signal: Signal, requested: u64, reserved: u64) -> u64 {
        let start = if signal == Signal::CsStop {
            reserved
        } else {
            requested
        };
        start.saturating_add(500_000_000)
    }
    fn tone(t: &mut Transport, owner: Binding, serial: u64, signal: Signal) -> Result<Outcome> {
        let requested = now()?;
        let a = t.reserve(owner, serial, 0)?;
        let deadline = Self::tone_deadline(signal, requested, now()?);
        let result = match t.write(a, Output::Tone(signal), deadline) {
            Ok(Delivery::Unknown) => return Ok(Outcome::Unknown),
            Ok(Delivery::Written) => Outcome::Confirmed,
            // Even a refused stop leaves the actual tone unresolved. Keep
            // the journal and require independent reconciliation. No retry.
            Err(_) if signal == Signal::CsStop => {
                t.unknown();
                return Ok(Outcome::Unknown);
            }
            Err(_) => Outcome::Rejected,
        };
        t.settle(a)?;
        Ok(result)
    }
    fn drain(&mut self, t: &mut Transport, owner: Binding, mut u: Update) -> Result<Option<Reply>> {
        let mut reply = None;
        loop {
            if let Some(answer) = u.reply {
                if answer.binding != owner || reply.replace(answer).is_some() {
                    return Err(Error::Protocol);
                }
            }
            if u.fault.is_some() && self.get().is_some_and(State::uncertain) {
                self.failed = true;
            }
            let Some(effect) = u.effect else {
                return Ok(reply);
            };
            if effect.ticket.binding() != owner || self.stopping {
                return Err(Error::Stale);
            }
            if self.retiring && !shutdown::cleanup(effect.command) {
                return Err(Error::Aborted);
            }
            let ticket = effect.ticket;
            let completion;
            let event = if let Command::Dtmf { signal, call } = effect.command {
                let serial = effect.serial.ok_or(Error::Protocol)?;
                let result = if (signal != Signal::CsStop && self.blocked(owner))
                    || media::check_signal(self.last, owner, call, signal, self.selected()).is_err()
                {
                    Outcome::Rejected
                } else {
                    Self::tone(t, owner, serial, signal)?
                };
                Event::Completed {
                    ticket,
                    outcome: result,
                    status: None,
                }
            } else {
                match self.io.execute(&effect, now()?) {
                    Ok(Some(done)) => {
                        if matches!(effect.command, Command::Start(_))
                            && done.outcome != Outcome::Confirmed
                        {
                            self.failed = true;
                        }
                        completion = done;
                        completion.event()
                    }
                    Ok(None) => {
                        self.stopping = true;
                        return Ok(reply);
                    }
                    Err(_) => {
                        if matches!(effect.command, Command::Start(_)) {
                            self.failed = true;
                        }
                        Event::Completed {
                            ticket,
                            outcome: Outcome::Rejected,
                            status: None,
                        }
                    }
                }
            };
            u = self.current(owner)?.observe(owner, now()?, event)?;
        }
    }

    fn observe(&mut self, t: &mut Transport, owner: Binding, event: Event<'_>) -> Result<()> {
        let u = self.current(owner)?.observe(owner, now()?, event)?;
        if self.drain(t, owner, u)?.is_some() {
            return Err(Error::Protocol);
        }
        Ok(())
    }

    fn notices(&mut self, t: &mut Transport) -> Result<()> {
        while let Some(notice) = self.io.poll(now()?).map_err(|_| Error::Protocol)? {
            let owner = notice.binding();
            match notice {
                Notice::Completed(_) if self.stopping => self.stopping = false,
                Notice::Exited { .. } => self.failed = true,
                _ => return Err(Error::Protocol),
            }
            self.observe(t, owner, notice.event())?;
        }
        if let Some(release) = self.io.pending_release() {
            // No other session can use the channel until this exact token
            // has a final reverted acknowledgement. Never re-send it.
            let _ = self.io.reconcile_release(release);
        }
        Ok(())
    }
    fn headset_candidate(&mut self, time: u64) -> Option<(Session, Id)> {
        if !self.auto || self.blocked(self.owner()?) {
            return None;
        }
        let candidate = self.get()?.should_probe(time, true)?;
        self.io.headset_ready(candidate.0).then_some(candidate)
    }

    pub fn headset_poll(&mut self, bus: &impl dbus::channel::Sender) {
        if let Ok(time) = now() {
            let current = self.headset_candidate(time);
            self.discovery.poll(bus, time, current);
        }
    }

    pub fn headset_reply(&mut self, bus: &impl dbus::channel::Sender, reply: &dbus::Message) {
        if let Ok(time) = now() {
            self.discovery.reply(bus, time, reply);
        }
    }

    fn auto_route(&mut self, t: &mut Transport, owner: Binding) -> Result<()> {
        // A D-Bus reply cannot operate the mixer. Consume it only after
        // roster, helper exit, release status and transport have been checked.
        let Ok(time) = now() else { return Ok(()) };
        let current = self.headset_candidate(time);
        let Some((session, call)) = self.discovery.confirmed(time, current) else {
            return Ok(());
        };
        if session.start.binding() != owner || t.ready().is_err() {
            return Ok(());
        }
        let Ok(sample) = clock() else { return Ok(()) };
        self.observe(
            t,
            owner,
            Event::Headset {
                session,
                call,
                connected: true,
                monotonic_ns: sample.monotonic_ns,
            },
        )
    }

    fn tick(&mut self, t: &mut Transport, owner: Binding) -> Result<()> {
        if self.retiring || self.stopping {
            return Ok(());
        }
        if !self.get().is_some_and(State::uncertain) {
            if let Some(session) = self.io.session(Helper::Voice) {
                let status = self.io.bluetooth_status(session).unwrap_or_default();
                self.observe(
                    t,
                    owner,
                    Event::BluetoothPoll {
                        session,
                        status: status.as_deref(),
                    },
                )?;
            }
        }
        if !self.stopping
            && self
                .get()
                .and_then(State::deadline_ns)
                .is_some_and(|ns| now().is_ok_and(|t| t >= ns))
        {
            self.observe(t, owner, Event::Tick)?;
        }
        self.auto_route(t, owner)
    }
    fn release(&mut self, t: &mut Transport) -> Result<()> {
        let Some(focus) = self.focus else {
            return Ok(());
        };
        let owner = focus.owner;
        if self.stopping || self.io.pending_release().is_some() || !self.current(owner)?.quiescent()
        {
            return Ok(());
        }
        if self.io.owner().is_some() {
            self.io.release(owner).map_err(|_| Error::InProgress)?;
        }
        t.settle(focus)?;
        self.discovery.cancel();
        self.focus = None;
        if self.retiring {
            self.state[owner.slot as usize] = None;
        }
        self.last = AudioSnapshot::default();
        self.retiring = false;
        self.failed = false;
        Ok(())
    }
    fn apply_roster(
        &mut self,
        t: &mut Transport,
        owner: Binding,
        rows: AudioSnapshot,
    ) -> Result<()> {
        self.discovery.cancel();
        let update = rows.apply(self.current(owner)?, owner, now()?)?;
        if self.drain(t, owner, update)?.is_some() {
            return Err(Error::Protocol);
        }
        self.last = rows;
        Ok(())
    }

    pub fn sync(
        &mut self,
        t: &mut Transport,
        b: &Backend,
        v: &voice::Service,
        serial: &mut u64,
    ) -> Result<()> {
        if self.closing {
            return Err(Error::Aborted);
        }
        // Retire the existing lease even if the new roster fails generation
        // checks. Cancel old plans before a queued stop receipt can advance
        // them. No replacement can run until the old helpers are reaped.
        if let Some(owner) = self.owner() {
            let line = b.line(owner.slot);
            if line.owner != owner || !line.state.unlocked() {
                self.retire(t, owner)?;
            }
            self.notices(t)?;
            if self.stopping {
                return Ok(());
            }
            if self.retiring {
                return self.release(t);
            }
        }
        let rows = media::roster(b, v, self.selected())?;
        let desired = rows.owner;
        if let Some(owner) = self.owner() {
            // A due gap timer must see the just-committed active leg. A
            // hold, swap or pending handoff cancels the unsent digits.
            // Audio-core retains the one stop for a tone already started.
            if desired != Some(owner) {
                if !self.last.calls().list.is_empty() {
                    self.apply_roster(t, owner, AudioSnapshot::default())?;
                }
            } else if self.last != rows && !self.current(owner)?.uncertain() {
                self.apply_roster(t, owner, rows)?;
            }
            self.tick(t, owner)?;
            self.release(t)?;
        }
        let Some(owner) = desired else { return Ok(()) };
        if self.stopping || self.retiring {
            return Ok(());
        }
        if self.focus.is_none() {
            let cell = &mut self.state[owner.slot as usize];
            if cell.as_ref().is_none_or(|(o, _)| o != &owner) {
                *cell = Some((owner, State::new(owner)))
            }
            self.focus = Some(t.reserve(owner, count(serial)?, 0)?);
            if self.last != rows && !self.current(owner)?.uncertain() {
                self.apply_roster(t, owner, rows)?;
            }
        }
        Ok(())
    }
    pub fn tones(
        &mut self,
        t: &mut Transport,
        b: &Backend,
        voice: &mut voice::Service,
        intent: voice::Intent<'_>,
    ) -> Result<()> {
        let voice::Intent::Tone {
            binding: owner,
            serial,
            call,
            ..
        } = intent
        else {
            return Err(Error::Protocol);
        };
        if self.owner() != Some(owner) {
            return Err(Error::WrongState);
        }
        if self.blocked(owner) {
            return Err(Error::InProgress);
        }
        // Never start from a stale mixer snapshot. The service and the
        // active media controller must agree on this exact object and SIM.
        if voice.voice_lane(b, call)? != owner
            || self.last != media::roster(b, voice, self.selected())?
        {
            return Err(Error::Stale);
        }
        t.ready()?;
        let u = voice.send_tone(b, self.current(owner)?, now()?, intent)?;
        let reply = self.drain(t, owner, u)?.ok_or(Error::Protocol)?;
        if reply.serial != serial || reply.binding != owner {
            return Err(Error::Protocol);
        }
        if !reply.accepted {
            return Err(Error::Rejected);
        }
        Ok(())
    }
    pub fn request(
        &mut self,
        t: &mut Transport,
        serial: u64,
        expected: Option<Binding>,
        request: Request<'_>,
    ) -> Result<bool> {
        let Some(owner) = self.owner() else {
            // A reset from a session client is idempotent while idle.
            return Ok(matches!(
                request,
                Request::SetSpeaker(false)
                    | Request::SetMute(false)
                    | Request::SetBluetooth { on: false, .. }
            ));
        };
        if expected.is_some_and(|o| o != owner) {
            return Err(Error::WrongState);
        }
        if self.blocked(owner) {
            return Err(Error::InProgress);
        }
        t.ready()?;
        if matches!(
            request,
            Request::SetBluetooth { .. } | Request::SetSpeaker(_)
        ) {
            self.discovery.cancel();
        }
        let u = self
            .current(owner)?
            .prepare(owner, serial, now()?, request)?;
        let reply = self.drain(t, owner, u)?.ok_or(Error::Protocol)?;
        if reply.serial != serial {
            return Err(Error::Protocol);
        }
        Ok(reply.accepted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::subscription::{Line, LineState, Slot};
    use std::num::NonZeroU32;
    use voice::cs;

    fn roster(b: &Backend, voice: &voice::Service) -> Result<AudioSnapshot> {
        media::roster(b, voice, false)
    }

    fn lines() -> (Backend, voice::Service) {
        let mut b = Backend::new(NonZeroU32::new(1).unwrap());
        let mut v = voice::Service::new(true, false);
        v.set_gate(voice::Gate {
            present: true,
            owns_bus_name: true,
            local_audio_ready: true,
            sec_floor: Some(1),
            ..Default::default()
        });
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
            v.seed(owner, 0).unwrap();
            v.registration(owner, true, false, false).unwrap();
        }
        b.drain().for_each(drop);
        (b, v)
    }

    #[test]
    fn exact_owner_and_a_complete_handoff_guard_reach_the_mixer() {
        for slot in Slot::ALL {
            let (mut b, mut v) = lines();
            let owner = b.line(slot).owner;
            let peer = b
                .line(if slot == Slot::One {
                    Slot::Two
                } else {
                    Slot::One
                })
                .owner;
            assert_eq!(roster(&b, &v).unwrap(), AudioSnapshot::default());
            let id = v
                .prepare(&mut b, owner, 1, 1, cs::Request::Create("00000001"))
                .unwrap()
                .created
                .unwrap();
            let draft = roster(&b, &v).unwrap();
            assert!(!draft.calls().cs_action);
            let u = v
                .prepare(&mut b, owner, 2, 1, cs::Request::Start(id))
                .unwrap();
            let Some(voice::Intent::Cs(cs::Intent::Submit { ticket, .. })) = u.intent else {
                panic!("missing synthetic handoff")
            };
            // The unaugmented view cannot see the unresolved backend ticket.
            assert!(!v.audio_snapshot(&b).unwrap().calls().cs_action);
            let claimed = roster(&b, &v).unwrap();
            assert!(claimed.calls().cs_action);
            assert_eq!(claimed, v.audio_roster(&b).unwrap());
            assert_eq!(claimed.calls().list[0].id, id);
            for wrong in [
                peer,
                Binding {
                    generation: 2,
                    ..owner
                },
            ] {
                let mut other = State::new(wrong);
                assert_eq!(
                    claimed.apply(&mut other, wrong, 1).err(),
                    Some(Error::Stale)
                );
                assert!(other.quiescent());
            }
            let _ = v
                .observe(
                    &mut b,
                    owner,
                    2,
                    voice::Event::Cs(cs::Event::Receipt {
                        ticket,
                        outcome: Outcome::Confirmed,
                    }),
                )
                .unwrap();
            let live = cs::wire::Frame::new(1, &[2, 6, 2, 1, 0, 0, 1, 1, 1, 0, 0, 0]).unwrap();
            let _ = v
                .observe(&mut b, owner, 3, voice::Event::Cs(cs::Event::Frame(live)))
                .unwrap();
            let active = roster(&b, &v).unwrap();
            assert_eq!(active.owner, Some(owner));
            assert_ne!(active, claimed);
            assert!(!active.calls().cs_action && v.pending(id));
            let mut mixer = State::new(owner);
            let update = active.apply(&mut mixer, owner, 3).unwrap();
            assert!(update.fault.is_none() && update.reply.is_none());
            assert_eq!(update.effect.unwrap().ticket.binding(), owner);
            assert_eq!(active, roster(&b, &v).unwrap());
        }
    }

    #[test]
    fn a_disputed_handoff_stays_bound_and_cannot_be_submitted_again() {
        for slot in Slot::ALL {
            let (mut b, mut v) = lines();
            let owner = b.line(slot).owner;
            let id = v
                .prepare(&mut b, owner, 1, 1, cs::Request::Create("00000002"))
                .unwrap()
                .created
                .unwrap();
            let u = v
                .prepare(&mut b, owner, 2, 1, cs::Request::Start(id))
                .unwrap();
            let Some(voice::Intent::Cs(cs::Intent::Submit { ticket, .. })) = u.intent else {
                panic!("missing synthetic handoff")
            };
            let _ = v
                .observe(
                    &mut b,
                    owner,
                    2,
                    voice::Event::Cs(cs::Event::Receipt {
                        ticket,
                        outcome: Outcome::Unknown,
                    }),
                )
                .unwrap();
            let uncertain = roster(&b, &v).unwrap();
            assert_eq!(uncertain.owner, Some(owner));
            assert!(uncertain.calls().cs_action && v.action_pending(id));
            assert!(v
                .prepare(&mut b, owner, 3, 3, cs::Request::Start(id))
                .is_err());
            assert_eq!(roster(&b, &v).unwrap(), uncertain);
        }
    }
    #[test]
    fn slow_reservation_ages_a_start_but_cannot_consume_the_release_window() {
        let start = 1_000_000_000;
        let reserved = start + 650_000_000;
        assert!(
            Controller::tone_deadline(Signal::CsStart { ascii: b'2' }, start, reserved) < reserved
        );
        assert!(Controller::tone_deadline(Signal::Ims { event: 2 }, start, reserved) < reserved);
        assert_eq!(
            Controller::tone_deadline(Signal::CsStop, start, reserved),
            reserved + 500_000_000
        );
        assert_eq!(
            Controller::tone_deadline(Signal::CsStop, start, start),
            start + 500_000_000
        );
    }
}
