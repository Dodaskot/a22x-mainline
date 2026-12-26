//! The only scheduler for both subscriptions. A client reply retains the
//! original generation and operation number even when a slot is withdrawn.
pub use crate::api::Completion;
use crate::{
    api::{Action as Op, Command, Response},
    transport::{Attempt, Event, Output, Transport},
};
use a22x_n084_io::Delivery;
use a22x_sms_core as sms;
use a22x_telephony::{
    backend::{Action, Backend, Id, Outcome, Ticket},
    subscription::Binding,
    Error,
};
use a22x_ussd_service as ussd;
use a22x_voice_service::{self as calls, cs as voice};
// A lease, trusted worker and journal are prerequisites for any IMS
// execution. Keep the receipt and registration path available independently.
#[path = "dialogue.rs"]
mod dialogue;
#[cfg(test)]
#[path = "dialogue_startup_tests.rs"]
mod dialogue_startup_tests;
#[allow(dead_code)]
#[path = "ims_adapter.rs"]
pub(crate) mod ims_adapter;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_ingress.rs"]
pub(crate) mod ims_ingress;
#[allow(dead_code)]
#[path = "ims_journal.rs"]
pub(crate) mod ims_journal;
#[allow(dead_code)]
#[path = "ims_owner.rs"]
pub(crate) mod ims_owner;
#[allow(dead_code)]
#[path = "ims_pump.rs"]
pub(crate) mod ims_pump;
#[allow(dead_code)]
#[path = "ims_scheduler.rs"]
pub(crate) mod ims_scheduler;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_signaling.rs"]
pub(crate) mod ims_signaling;
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
#[path = "ims_sms.rs"]
pub(crate) mod ims_sms;
#[path = "ims_ussd.rs"]
pub(crate) mod ims_ussd;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "ims_work.rs"]
pub(crate) mod ims_work;
#[cfg(not(feature = "service"))]
#[path = "adapter_lab.rs"]
mod lab;
#[path = "management.rs"]
mod management;
pub(crate) use management::WaitingOffer;
#[cfg(not(feature = "guest"))]
#[path = "profile_readiness.rs"]
pub(crate) mod profile_readiness;
// Authority to prepare or dispatch a power operation is not part of 0.1.7.
#[allow(dead_code)]
#[path = "radio_adapter.rs"]
pub(crate) mod radio_adapter;
#[path = "sms_dispatch.rs"]
mod sms_dispatch;
#[cfg(test)]
#[path = "sms_withdraw_tests.rs"]
mod sms_withdraw_tests;
#[path = "speech.rs"]
mod speech;
#[cfg(all(feature = "service", not(feature = "guest")))]
#[path = "srvcc_probe.rs"]
mod srvcc_probe;
#[path = "worker_gate.rs"]
mod worker_gate;
#[cfg(all(feature = "service", not(feature = "guest")))]
fn srvcc_line(_text: Option<String>) {
    #[cfg(not(test))]
    if let Some(text) = _text {
        eprintln!("a22x-modemd: {text}");
    }
}
#[cfg(all(feature = "service", not(feature = "guest")))]
impl Work {
    pub(crate) fn srvcc_access(&mut self, slot: a22x_ims_runtime::Slot, access: u32, now: u64) {
        let ims = self.voice.owns_ims() || self.ims.voice_busy();
        srvcc_line(self.srvcc.access(slot, access, ims, now));
    }
}
fn clocks() -> Result<ussd::Clock> {
    let time = a22x_n084_io::clock()?;
    Ok(ussd::Clock {
        boot_ns: time.boot_ns,
        monotonic_ns: time.monotonic_ns,
    })
}
pub(crate) fn boottime() -> Result<u64> {
    Ok(a22x_n084_io::clock()?.boot_ns)
}

#[cfg(not(feature = "service"))]
#[path = "fixture_voice.rs"]
mod fixture;
type Result<T> = std::result::Result<T, Error>;
pub enum Admission {
    Done(Response),
    Await(u64),
}
/// The service starts anew, but not into a call of the SIM which has no part
/// in it. Nothing can be sent to the modem meanwhile, so the first thing
/// anyone asks of a call ends the wait: also a hangup, or an emergency call.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) enum WriterDoubt {
    #[default]
    None,
    AfterCall,
    Now,
}

pub struct Work {
    io: Option<Transport>,
    serial: u64,
    pub voice: calls::Service,
    peer_notes: speech::PeerNotes,
    pub cs_multi: bool,
    pub audio: Option<crate::audio::Controller>,
    #[cfg(not(feature = "service"))]
    pub voice_fixture: Option<crate::audio::fixture::Fixture>,
    switch: Option<management::Switch>,
    pair_lease: Option<Attempt>,
    survivor: Option<(u64, Ticket, u32)>,
    pub incoming: Option<crate::incoming::Receiver>,
    #[cfg(not(feature = "guest"))]
    pub cb: Option<crate::service::cb_adapter::Controller>,
    ims: ims_adapter::Controller,
    messages: ims_sms::Messages,
    ims_voice: speech::ImsJournal,
    ims_journal: ims_journal::Journal,
    ims_ussd: ims_ussd::Gate,
    #[cfg(not(feature = "guest"))]
    profile_owner: profile_readiness::Observation,
    #[cfg(not(feature = "service"))]
    lab: Option<crate::engine::lab::Adapters>,
    pub voice_ready: bool,
    /// A bench without a modem port still publishes its calls.
    #[cfg(test)]
    pub(crate) bench: bool,
    /// The check at which the last Start of a draft stood, for the journal.
    pub(crate) start_stage: &'static str,
    pub sms: sms::State,
    pub ussd: ussd::State,
    call: Option<(Attempt, Ticket)>,
    inventory: Option<voice::Read>,
    active: Option<(Attempt, Id)>,
    session: Option<Attempt>,
    message: Option<(Attempt, sms::Issued)>,
    previous_part: Option<(Attempt, u64)>,
    dialogue: Option<(Attempt, ussd::Attempt)>,
    sms_floor: sms::Cursors,
    // Both lines read the same SEC ring, but may have joined at different heads.
    sec_floor: [u32; 2],
    pub ussd_changed: [ussd::Changed; 2],
    pub authority_changed: bool,
    pub announce: Vec<Id>,
    /// The network announced a callback of the emergency services.
    pub emergency_callback: bool,
    missed: Vec<calls::Missed>,
    yielding: Option<calls::Yielding>,
    pub completed: Vec<Completion>,
    /// Rows of the supplementary services, in the order of the ring.
    pub(crate) line_services: std::collections::VecDeque<ServiceRow>,
    /// The radio is off because of flight mode.
    pub(crate) flight: bool,
    /// Somebody calls for help, or did so a moment ago. See `help_line`.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) help_rest: bool,
    /// Lines between two networks, see `Manager::watch_networks`.
    pub(crate) moving: [bool; 2],
    /// A card has lost or left its network a moment ago, or it was unlocked
    /// just now, and may still find one.
    pub(crate) arriving: bool,
    /// The sound of a former call without a client, since when, and whether
    /// calls have stopped waiting for it. See `watch_sound`.
    pub(super) sound_left: [(Option<u64>, bool, bool); 2],
    /// The last row of the modem, and the first and last time that it was
    /// asked for a sign of life. See `watch_sound`.
    pub(crate) heard_ns: u64,
    pub(crate) asked_ns: Option<(u64, u64)>,
    pub(super) silent: [bool; 2],
    /// A model of `Service::owed`.
    #[cfg(test)]
    pub(crate) sound_model: [Option<bool>; 2],
    /// What the step of the workers ends with.
    #[cfg(test)]
    pub(crate) step_model: Option<Error>,
    /// A call which starts again over the circuit, see `volte_unanswered`.
    pub(crate) redial: Option<(Binding, Id)>,
    #[cfg(all(feature = "service", not(feature = "guest")))]
    srvcc: srvcc_probe::Probe,
    /// The line which the user lets use its data during its own call.
    pub(crate) call_data: Option<Binding>,
    /// New calls whose own INVITE says that they were forwarded.
    pub(crate) forwarded: Vec<Id>,
    /// Calls of the server of a conference, known with their first ring.
    pub(crate) conferences: Vec<Id>,
    /// Unanswered calls which had to end for a caller on the other SIM.
    pub(crate) yielded: Vec<Id>,
    /// The conference server of each card's operator.
    pub(crate) servers: [Option<(Binding, String)>; 2],
    /// A write to the modem has no known result. Both SIMs share that writer.
    pub(super) writer_doubt: WriterDoubt,
}

/// One complete row. It can hold a number and never enters the journal.
#[cfg_attr(any(feature = "guest", not(feature = "service")), allow(dead_code))]
pub(crate) struct ServiceRow {
    pub owner: Binding,
    pub command: u16,
    pub kind: u8,
    pub data: Vec<u8>,
}

/// More unread rows than the ring itself keeps are of no use to anybody.
const SERVICE_ROWS: usize = 16;

impl Work {
    pub fn new(io: Option<Transport>) -> Self {
        Self {
            io,
            serial: 0,
            voice: calls::Service::new(false, false),
            peer_notes: Default::default(),
            cs_multi: false,
            audio: None,
            #[cfg(not(feature = "service"))]
            voice_fixture: None,
            switch: None,
            pair_lease: None,
            survivor: None,
            incoming: None,
            #[cfg(not(feature = "guest"))]
            cb: None,
            ims: ims_adapter::Controller::new(0),
            messages: Default::default(),
            ims_voice: Default::default(),
            flight: false,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            help_rest: false,
            moving: [false; 2],
            arriving: false,
            sound_left: Default::default(),
            heard_ns: 0,
            asked_ns: None,
            silent: [false; 2],
            #[cfg(test)]
            sound_model: [None; 2],
            #[cfg(test)]
            step_model: None,
            redial: None,
            #[cfg(all(feature = "service", not(feature = "guest")))]
            srvcc: Default::default(),
            ims_journal: Default::default(),
            ims_ussd: ims_ussd::Gate::default(),
            #[cfg(not(feature = "guest"))]
            profile_owner: Default::default(),
            #[cfg(not(feature = "service"))]
            lab: None,
            voice_ready: true,
            #[cfg(test)]
            bench: false,
            start_stage: "",
            sms: sms::State::default(),
            ussd: ussd::State::default(),
            call: None,
            inventory: None,
            active: None,
            session: None,
            message: None,
            previous_part: None,
            dialogue: None,
            sms_floor: sms::Cursors::default(),
            sec_floor: [0; 2],
            ussd_changed: Default::default(),
            authority_changed: false,
            announce: vec![],
            emergency_callback: false,
            missed: vec![],
            yielding: None,
            completed: vec![],
            line_services: Default::default(),
            call_data: None,
            forwarded: vec![],
            conferences: vec![],
            yielded: vec![],
            servers: [None, None],
            writer_doubt: WriterDoubt::None,
        }
    }
    pub fn enabled(&self) -> bool {
        #[cfg(test)]
        if self.bench {
            return true;
        }
        self.io.is_some()
    }

    /// Whether the registered IMS client of this line can carry a call now.
    /// None without a registration: then nothing is known about voice.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn ims_voice_usable(&self, owner: Binding) -> Option<bool> {
        let ready = self.ims.readiness(owner);
        ready.registered.then_some(ready.voice)
    }

    /// Absolute BOOTTIME. A queued SMS can expire between parts or with
    /// no radio event. Wake the same scheduler that owns its completion.
    pub(crate) fn operation_deadline(&self) -> Option<u64> {
        self.ussd
            .deadline_ns()
            .into_iter()
            .chain(self.sms.deadline_ns())
            .chain(self.voice.deadline_ns())
            .chain(self.switch_deadline())
            .min()
    }

    #[cfg(all(test, not(feature = "service")))]
    pub(crate) fn call_attempt(&self) -> Option<(Attempt, Ticket)> {
        self.call
    }

    pub fn next_serial(&mut self) -> Result<u64> {
        self.serial = self
            .serial
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(Error::TooMany)?;
        Ok(self.serial)
    }
    pub fn io(&mut self) -> Result<&mut Transport> {
        self.io.as_mut().ok_or(Error::Unsupported)
    }
    #[cfg(not(feature = "guest"))]
    pub fn attach_inbox(
        &mut self,
        b: &mut Backend,
        profile: &crate::admission::service::Profile,
    ) -> crate::Result<()> {
        if self.incoming.is_some()
            || !self
                .io
                .as_ref()
                .ok_or("no transport")?
                .inbox()
                .map_err(|_| "inbox snapshot")?
                .is_empty()
        {
            eprintln!("a22x-modemd: inbox has no empty generation boundary");
            return Err("unconfirmed inbox generation".into());
        }
        let (root, journal) = profile.inbox_files()?;
        self.incoming = Some(
            crate::incoming::Receiver::attach(b, root, journal).map_err(|_| "inbox unavailable")?,
        );
        Ok(())
    }

    pub fn receive(
        &mut self,
        b: &mut Backend,
        mut verify: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(rx) = &mut self.incoming {
            let io = self.io.as_mut().ok_or(Error::Unsupported)?;
            self.authority_changed |= rx.advance(b, io, &mut self.completed, &mut verify)?;
        }
        Ok(())
    }
    fn bind_ussd(&mut self, owner: Binding, sec: u32, now: ussd::Clock) -> Result<()> {
        // A new card cannot inherit old indications. Its sibling may still
        // have unread rows, even when there is no outgoing dialogue.
        let head = sec.max(self.sec_high_water());
        self.ussd.bind_at(owner, head, now)?;
        self.sec_floor[owner.slot as usize] = head;
        Ok(())
    }

    pub fn bind(&mut self, owner: Binding, witness: crate::source::Witness) -> Result<()> {
        #[cfg(not(feature = "guest"))]
        self.profile_owner.invalidate();
        if !self.enabled() {
            return Ok(());
        }
        #[cfg(test)]
        if self.bench {
            return self.voice.seed(owner, 0);
        }
        if let Some(rx) = &mut self.incoming {
            rx.bind(self.io.as_ref().ok_or(Error::Unsupported)?, owner)?;
        }
        let (calls, sec) = self.io()?.bind(owner, witness)?;
        #[cfg(not(feature = "service"))]
        if let Some(lab) = &mut self.lab {
            lab.bind(owner)?;
        }
        #[cfg(not(feature = "guest"))]
        if let Some(cb) = &mut self.cb {
            cb.bind(owner, witness)?;
        }
        self.voice.seed(owner, u64::from(calls))?;
        self.bind_ussd(owner, sec, clocks()?)?;
        self.sms_floor.bind(owner, calls);
        Ok(())
    }
    /// The calls of a slot without a usable card, and nothing else of it.
    pub(crate) fn open_help(&mut self, b: &mut Backend, owner: Binding) -> Result<()> {
        if b.helps(owner) {
            return Ok(());
        }
        let floor = self.io()?.bind_help(owner)?;
        self.voice.seed(owner, u64::from(floor))?;
        b.open_help(owner)
    }
    pub(crate) fn close_help(&mut self, owner: Binding) -> Result<()> {
        if let Some(reply) = self.voice.interrupt(owner) {
            self.voice_reply(reply);
        }
        if self.inventory.as_ref().is_some_and(|q| q.binding == owner) {
            self.inventory = None;
        }
        if self.call.is_some_and(|(a, _)| a.owner == owner) {
            self.io()?.unknown();
            self.call = None;
        }
        self.io()?.interrupt(owner)
    }
    pub fn scan(&mut self) -> Result<()> {
        self.ussd_timer(true)?;
        let result = self.io()?.scan();
        if result.is_err() {
            self.ussd_timer(false)?;
        }
        result
    }
    pub fn interrupt(&mut self, b: &mut Backend, owner: Binding) -> Result<()> {
        self.sms_floor.interrupt(owner);
        self.ims_sms_interrupt(owner);
        self.sms.retire_reader(owner);
        self.line_services.retain(|row| row.owner != owner);
        #[cfg(not(feature = "guest"))]
        self.profile_owner.invalidate();
        if !self.enabled() {
            return Ok(());
        }
        if let Some(rx) = &mut self.incoming {
            rx.interrupt(b, owner)?;
        }
        #[cfg(not(feature = "service"))]
        if let Some(lab) = &mut self.lab {
            lab.interrupt(owner)?;
        }
        #[cfg(not(feature = "guest"))]
        if let Some(cb) = &mut self.cb {
            cb.interrupt(owner)?;
        }
        #[allow(unused_mut)]
        let mut client = false;
        if self.ims.binding(owner.slot) == Some(owner) {
            self.ims.interrupt(owner)?;
            // Its commands went to its own client, which ends with the card.
            // What was open there is settled when that process is gone.
            #[cfg(all(feature = "service", not(feature = "guest")))]
            if self.ims.uncertain(owner.slot).is_some() || self.ims_voice.holds(owner) {
                self.ims_fence(owner.slot)?;
                client = true;
            }
            #[cfg(any(not(feature = "service"), feature = "guest"))]
            if self.ims.uncertain(owner.slot).is_some() {
                self.io()?.unknown();
                return Err(Error::Aborted);
            }
        }
        let now = boottime()?;
        if self
            .inventory
            .as_ref()
            .is_some_and(|query| query.binding == owner)
        {
            self.inventory = None;
        }
        if let Some(reply) = self.voice.interrupt(owner) {
            self.voice_reply(reply);
        }
        self.retire_switch(owner)?;
        if self
            .active
            .is_some_and(|(attempt, _)| attempt.owner == owner)
            || self.ims_voice.holds(owner) && !client
            || self.ims_journal.holds(owner)
            || self.session.is_some_and(|attempt| attempt.owner == owner)
        {
            self.io()?.unknown();
        }
        if self.call.is_some_and(|(a, _)| a.owner == owner) {
            self.io()?.unknown();
            self.call = None;
        }
        if self.sms.head().is_some_and(|h| h.owner == owner) {
            let ready = self.io()?.ready().is_ok();
            self.withdraw_sms(b, owner, now, ready)?;
        }
        self.io()?.interrupt(owner)?;
        let update = self.ussd.interrupt_at(owner, clocks()?)?;
        self.ims_ussd.withdraw_owner(owner);
        if self.dialogue.is_some_and(|(a, _)| a.owner == owner) {
            self.io()?.unknown();
            self.dialogue = None;
        }
        self.ussd_update(owner, update);
        Ok(())
    }

    #[cfg(not(feature = "guest"))]
    pub fn adapter_fixture(&self) -> bool {
        #[cfg(not(feature = "service"))]
        {
            self.lab.is_some()
        }
        #[cfg(feature = "service")]
        {
            false
        }
    }

    #[cfg(not(feature = "guest"))]
    pub fn mms_idle(&self) -> bool {
        self.incoming.as_ref().is_none_or(|rx| rx.mms_idle())
    }

    #[cfg(not(feature = "guest"))]
    pub fn profile_idle(&self, core: &Backend) -> bool {
        self.ims_drained() && self.profile_retirable(core)
    }

    pub fn flags(&self, owner: Binding) -> u32 {
        if !self.enabled() {
            return 0;
        }
        (if self.voice_ready { 0x47 } else { 0x06 })
            | u32::from(self.ussd.bound(owner)) << 3
            | u32::from(self.sms.busy(owner.slot)) << 4
            | u32::from(self.sms.uncertain(owner.slot)) << 5
    }
    pub fn audio_sync(&mut self, b: &Backend) -> Result<()> {
        #[cfg(not(feature = "service"))]
        if let Some(audio) = self
            .voice_fixture
            .as_mut()
            .filter(|_| !self.voice.owns_ims() || self.voice.call_management(false))
        {
            audio.sync(self.io.as_mut().ok_or(Error::Protocol)?, b, &self.voice)?;
        }
        self.fence_ims_tones(b)?;
        if let Some(audio) = self.audio.as_mut() {
            audio.sync(
                self.io.as_mut().ok_or(Error::Protocol)?,
                b,
                &self.voice,
                &mut self.serial,
            )?;
        }
        Ok(())
    }
    pub fn mix(&mut self, request: a22x_audio_core::Request<'_>) -> Result<bool> {
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.audio.as_mut().ok_or(Error::Unsupported)?.request(
            self.io.as_mut().ok_or(Error::Unsupported)?,
            self.serial,
            None,
            request,
        )
    }
    pub fn select_headset(
        &mut self,
        address: a22x_audio_core::Address,
        monotonic_ns: u64,
    ) -> Result<bool> {
        self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
        self.audio
            .as_mut()
            .ok_or(Error::Unsupported)?
            .select_headset(
                self.io.as_mut().ok_or(Error::Unsupported)?,
                self.serial,
                address,
                monotonic_ns,
            )
    }
    fn gate(&mut self, b: &Backend, owner: Binding) {
        self.gate_at(b, owner, None)
    }
    fn gate_at(&mut self, b: &Backend, owner: Binding, cut: Option<crate::transport::VoiceCut>) {
        self.voice.set_gate(self.voice_gate(b, owner, cut));
    }
    fn voice_gate(
        &self,
        b: &Backend,
        owner: Binding,
        cut: Option<crate::transport::VoiceCut>,
    ) -> voice::Gate {
        let sec_floor = cut.map(|c| u64::from(c.sec));
        #[cfg(not(feature = "service"))]
        if let Some(audio) = self.voice_fixture.as_ref() {
            return voice::Gate {
                owns_bus_name: true,
                present: b.speaks(b.line(owner.slot).owner),
                local_audio_ready: audio.local(),
                tone_on: audio.busy(),
                sec_floor,
                ..Default::default()
            };
        }
        voice::Gate {
            owns_bus_name: true,
            present: b.speaks(b.line(owner.slot).owner),
            local_audio_ready: self.audio.as_ref().is_some_and(|a| a.local()),
            tone_on: self.audio.as_ref().is_some_and(|a| a.tone_on()),
            sec_floor,
            flight: self.flight,
            moving: self.moving[owner.slot as usize],
            limited: self.unserved(b, owner),
            ..Default::default()
        }
    }

    /// No card has a network. This line is that of a ready card, or it is
    /// open for a call for help. Wi-Fi is no network here: no call for help
    /// goes over it.
    pub(crate) fn unserved(&self, b: &Backend, owner: Binding) -> bool {
        use a22x_telephony::subscription::{LineState, Slot};
        !self.flight
            && b.line(owner.slot).owner == owner
            && (b.line(owner.slot).state == LineState::Searching || b.helps(owner))
            && Slot::ALL.iter().all(|&s| !b.line(s).state.registered())
    }

    /// And none is about to get one: only then the modem is asked for a call
    /// in the cells of any network.
    pub(crate) fn limited(&self, b: &Backend, owner: Binding) -> bool {
        !self.arriving && self.unserved(b, owner)
    }

    pub fn perform(
        &mut self,
        b: &mut Backend,
        cmd: Command,
        wrapped: bool,
        cs: bool,
    ) -> Result<Admission> {
        let owner = cmd.owner;
        if b.line(owner.slot).owner != owner {
            return Err(Error::Stale);
        }
        // An unresolved Submit fences its own lane; with a stopped transport
        // it fences both. Report this specific refusal before the generic
        // transport busy check or serial allocation.
        if matches!(cmd.action, Op::Send(_)) {
            if self.io().is_ok_and(|io| io.ready().is_ok()) {
                self.sms.require_lane(owner.slot)?;
            } else {
                self.sms.require_resolved()?;
            }
        }
        if self.writer_doubt == WriterDoubt::AfterCall
            && matches!(
                cmd.action,
                Op::Start(_) | Op::Answer(_) | Op::Hangup(_) | Op::HangupAll | Op::DeleteCall(_)
            )
        {
            self.writer_doubt = WriterDoubt::Now;
        }
        let now = boottime()?;
        let serial = self.next_serial()?;
        if !matches!(cmd.action, Op::Delete(..)) {
            self.io()?.ready()?
        }
        match cmd.action {
            Op::Create(n, text, options) => {
                let id = b.draft_sms(owner, n, text, options)?;
                Ok(Admission::Done(Response::Path(crate::api::child(
                    id,
                    b.object(id)?.state,
                ))))
            }
            Op::Delete(id) => {
                if let Some(rx) = self.incoming.as_mut().filter(|rx| rx.inbox.owns(id)) {
                    rx.delete(owner, id, serial)?;
                    self.authority_changed = true;
                    return Ok(Admission::Await(serial));
                }
                self.sms.delete(b, owner, id)?;
                Ok(Admission::Done(Response::Empty))
            }
            Op::Send(id) => {
                self.sms.prepare(b, owner, serial, now, id)?;
                self.authority_changed = true;
                Ok(Admission::Await(serial))
            }
            ref action @ (Op::Initiate(_) | Op::Respond(_) | Op::Cancel) => {
                self.request_ussd(b, owner, serial, wrapped, action)
            }
            #[cfg(not(feature = "service"))]
            Op::Switch {
                active,
                waiting,
                release,
            } if wrapped => {
                self.exact_calls(b, owner, active, Some(waiting))?;
                self.request_call(b, owner, serial, &Op::Manage { release }, cs, true)
            }
            #[cfg(not(feature = "service"))]
            Op::SendDtmf(call, tones) if wrapped => {
                self.fixture_tones(b, owner, serial, call, &tones)
            }
            Op::SendDtmf(call, tones) => self.send_tones(b, owner, serial, call, &tones, false),
            ref action => self.request_call(b, owner, serial, action, cs, wrapped),
        }
    }

    fn voice_reply(&mut self, reply: voice::Reply) {
        self.completed.push(Completion {
            owner: reply.binding,
            serial: reply.serial,
            result: reply.result.map(|_| Response::Empty),
        });
    }
    fn call_receipt(
        &mut self,
        b: &mut Backend,
        attempt: Attempt,
        ticket: Ticket,
        outcome: Outcome,
    ) -> Result<()> {
        self.gate(b, attempt.owner);
        let u = self.voice.observe(
            b,
            attempt.owner,
            boottime()?,
            calls::Event::Cs(voice::Event::Receipt { ticket, outcome }),
        )?;
        if self.voice.cs().uncertain() == Some(ticket) {
            self.io()?.unknown()
        } else if outcome == Outcome::Confirmed
            && matches!(ticket.action(), Action::Start | Action::Answer)
        {
            // A successful submission is not a terminal call. A restart
            // without a known end needs independent inventory reconciliation.
            if self.active.replace((attempt, ticket.object())).is_some() {
                return Err(Error::Protocol);
            }
        } else {
            self.io()?.settle(attempt)?;
            // DeleteCall may have already removed the object. Only this
            // confirmed hangup of the exact call retires its live marker.
            if outcome == Outcome::Confirmed && ticket.action() == Action::Hangup {
                if let Some((prior, _)) = self
                    .active
                    .filter(|(a, id)| a.owner == attempt.owner && *id == ticket.object())
                {
                    self.io()?.settle(prior)?;
                    self.active = None;
                }
            }
        }
        self.call = None;
        self.voice_update(u)?;
        self.survivor_result(ticket, outcome)?;
        self.authority_changed = true;
        Ok(())
    }

    // update() still holds the old line while retiring its binding.
    // Never skip over a transport fence or an earlier accepted part.
    fn withdraw_sms(
        &mut self,
        b: &mut Backend,
        owner: Binding,
        now: u64,
        ready: bool,
    ) -> Result<()> {
        if ready && self.message.is_none() && self.previous_part.is_none() {
            self.sms.withdraw(b, owner, now)?;
        } else {
            self.sms.interrupt(b, owner, now)?;
        }
        self.sms_completed()
    }

    pub fn event(&mut self, b: &mut Backend, event: Event) -> Result<()> {
        #[cfg(not(feature = "service"))]
        if self.voice_fixture.is_some() && event.kind == ims_adapter::fixture::KIND {
            return self.fixture_worker(b, event);
        }
        if event.command == 0 && event.sec.is_none() {
            self.check_outgoing_generation(b)?;
        }
        let owner = event.owner;
        // A slot which is open for a call for help has nothing else to tell.
        if !b.speaks(owner) || b.helps(owner) && event.sec.is_some() {
            return Ok(());
        }
        let now = boottime()?;
        if event.command == 0 && event.sec.is_none() {
            let outcome = match event.kind {
                1 => Outcome::Confirmed,
                2 => Outcome::Rejected,
                3 => Outcome::Unknown,
                _ => return Err(Error::Protocol),
            };
            if self.accept_switch(b, &event, outcome)? {
                return Ok(());
            }
            if let Some((a, t)) = self
                .call
                .filter(|(a, _)| a.tag == event.tag && a.owner == owner)
            {
                return self.call_receipt(b, a, t, outcome);
            }
            if let Some((a, ticket)) = self
                .dialogue
                .filter(|(a, _)| a.tag == event.tag && a.owner == owner)
            {
                return self.dispatch_ussd(a, ticket, outcome);
            }
            if let Some((_, issued)) = self
                .message
                .filter(|(a, _)| a.tag == event.tag && a.owner == owner)
            {
                if outcome == Outcome::Unknown {
                    self.sms.write_failed(b, issued, now)?;
                    self.sms_completed()?;
                }
            }
            return Ok(());
        }
        if let Some((a, issued)) = self
            .message
            .filter(|(a, _)| a.tag == event.tag && a.owner == owner)
        {
            if !self.sms_floor.advance(owner, event.sequence) {
                return Ok(());
            }
            let step = self.sms.observe(
                b,
                owner,
                now,
                sms::Event {
                    slot: owner.slot,
                    sequence: Some(u64::from(event.sequence)),
                    command: event.command,
                    kind: event.kind,
                    data: &event.data,
                },
            )?;
            if step == sms::Step::Ready {
                self.message = None;
                if self.previous_part.replace((a, issued.serial)).is_some() {
                    return Err(Error::Protocol);
                }
            }
            return self.sms_completed();
        }
        if event.tag != 0 {
            return Ok(());
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        if event.sec.is_none() {
            let ims = self.voice.owns_ims() || self.ims.voice_busy();
            let frame = (event.command, event.kind, &event.data[..]);
            srvcc_line(self.srvcc.frame(owner.slot, frame, ims, now));
        }
        if let Some(frame) = event.sec {
            match frame {
                crate::transport::SecFrame::Management(code) => {
                    self.management_verdict(b, &event, code)?;
                }
                crate::transport::SecFrame::LineService => {
                    if self.line_services.len() == SERVICE_ROWS {
                        self.line_services.pop_front();
                    }
                    self.line_services.push_back(ServiceRow {
                        owner,
                        command: event.command,
                        kind: event.kind,
                        data: event.data.clone(),
                    });
                }
                _ => (),
            }
            return self.ussd_event(&event, frame);
        }
        if event.command == 0x8001 {
            if let [0x0c, 7, 3, lo, hi, ..] = event.data.as_slice() {
                return self.management_verdict(b, &event, u16::from_le_bytes([*lo, *hi]));
            }
        }
        match (event.command, event.kind) {
            (0x0200..=0x02ff, _) | (0x8001, _)
                if event.command != 0x8001 || event.data.first() == Some(&2) =>
            {
                if !self.voice_ready {
                    return Ok(());
                }
                self.gate(b, owner);
                let frame = voice::wire::Frame {
                    sequence: u64::from(event.sequence),
                    command: event.command,
                    kind: event.kind,
                    data: &event.data,
                };
                match self.voice.observe(
                    b,
                    owner,
                    now,
                    calls::Event::Cs(voice::Event::Frame(frame)),
                ) {
                    Ok(u) => self.voice_result(
                        u,
                        (event.command == 0x0206 && event.kind == 2).then_some(event.sequence),
                    )?,
                    Err(Error::Stale | Error::WrongState) => (),
                    // One report that does not fit says nothing about the
                    // call. Ending the service here dropped every incoming
                    // call together with the network.
                    Err(Error::Protocol) => crate::note("call report ignored"),
                    Err(e) => return Err(e),
                }
            }
            _ => (),
        }
        Ok(())
    }

    pub fn next_event(&mut self) -> Result<Option<Event>> {
        let event = self.io()?.poll()?;
        if event.as_ref().is_some_and(|e| e.sec.is_some()) {
            self.heard_ns = boottime()?;
        }
        Ok(event)
    }

    fn voice_timer(&mut self, b: &mut Backend, now: u64) -> Result<()> {
        // A worker operation can have a deadline before any call path
        // exists, or when the only visible path is another SIM's draft.
        let Some((_, owner)) = self.voice.deadline().filter(|(at, _)| now >= *at) else {
            return Ok(());
        };
        self.gate(b, owner);
        let update = self.voice.observe(b, owner, now, calls::Event::Tick)?;
        if self.voice.uncertain().is_some() || self.voice.cs().uncertain().is_some() {
            self.io()?.unknown();
            self.call = None;
        }
        self.voice_update(update)
    }

    pub fn advance(&mut self, b: &mut Backend) -> Result<()> {
        if !self.enabled() {
            return Ok(());
        }
        let now = boottime()?;
        self.voice_timer(b, now)?;
        if !self.io()?.queued_sec() {
            self.ussd_timer(false)?;
        }
        self.finish_switch(b)?;
        if let Some((a, id)) = self.active {
            if b.line(a.owner.slot).owner == a.owner
                && self.voice.cs().uncertain().is_none()
                && b.object(id).is_ok_and(|o| {
                    matches!(
                        o.state,
                        a22x_telephony::backend::State::Call(
                            a22x_telephony::backend::CallState::Ended,
                            _
                        )
                    )
                })
            {
                self.io()?.settle(a)?;
                self.active = None;
            }
        }
        if let Some(a) = self.session {
            if b.line(a.owner.slot).owner == a.owner
                && !self.ussd.bound(a.owner)
                && self.ussd.uncertain().is_none()
            {
                self.io()?.settle(a)?;
                self.session = None;
            }
        }
        if let Some(read) = self.inventory.take() {
            let owner = read.binding;
            let token = read.token;
            if b.speaks(owner) && self.io()?.ready().is_ok() {
                self.serial = self.serial.checked_add(1).ok_or(Error::TooMany)?;
                let serial = self.serial;
                let query = self.io()?.reserve_op(
                    owner,
                    serial,
                    0,
                    crate::transport::OpKind::VoiceInventory,
                )?;
                self.gate(b, owner);
                let posted = self
                    .voice
                    .check_cs(b, boottime()?, &voice::Intent::Read(read))
                    .and_then(|_| {
                        self.io()?.write(
                            query,
                            Output::Inventory,
                            now.saturating_add(1_200_000_000),
                        )
                    });
                if !matches!(posted, Ok(Delivery::Written)) {
                    let u = self.voice.observe(
                        b,
                        owner,
                        boottime()?,
                        calls::Event::Cs(voice::Event::ReadFailed { token }),
                    )?;
                    self.voice_update(u)?;
                }
                if !matches!(posted, Ok(Delivery::Unknown)) {
                    // Read-only inventory never authorizes a call action.
                    self.io()?.settle(query)?;
                }
            }
        }
        self.next_sms(b)
    }
}
