//! Cross-crate test. Compile with rustc --test against the locked
//! voice-service library and its Cargo artifacts. This avoids a reverse
//! production dependency from the group driver to the voice service.
#![forbid(unsafe_code)]
use a22x_voice_service::ims::dispatch::group::{
    self, cp, voice, Binding, Completion, Driver, Error, Input, Output, PlanControl, Port, Ticket,
    Voice,
};
mod common;
#[path = "../../../voice-service/tests/support/mod.rs"]
mod support;

use a22x_ims_adapters::incoming as mt;
use a22x_telephony::{
    backend::Change,
    subscription::{Selection, Service as Preference},
};
use common::*;
use ims::client;
use support::{
    audio, ims, token, Automatic, Event, Id, LegState, Line, LineState, Outcome, Phase, Request,
    Rig, Update, E, N, ONE, R, TWO,
};

const RING: &[u8] = &[2, 2, 3];
const DOWN: &[u8] = &[2, 5, 3, 0, 0, 1, 4];
const ANNOUNCE: u64 = 700_000_000;
const EPOCH: u64 = 8;

fn other(owner: Binding) -> Binding {
    if owner == ONE {
        TWO
    } else {
        assert_eq!(owner, TWO);
        ONE
    }
}

fn prefer(r: &mut Rig, owner: Binding) {
    r.b.prefer(Preference::Voice, owner.slot);
    let preferred = r.b.choose(Preference::Voice, Selection::Preferred).unwrap();
    assert_eq!(preferred.owner, owner);
}

// The client and MM serials intentionally differ. Every dispatched line
// goes through the actual bound parser and every command through the actual
// synchronous admission path with an in-memory receipt.
struct LineClient {
    owner: Binding,
    client: client::State,
}

impl LineClient {
    fn new(r: &mut Rig, owner: Binding) -> Self {
        r.owner = owner;
        let mut client = client::State::new(owner, 0).unwrap();
        let prefix = format!("{} {}", owner.slot.number(), owner.generation);
        let ready = client
            .action(owner, r.now, &format!("{prefix} ready 1"))
            .unwrap()
            .unwrap();
        let automatic = r
            .notice(N::Publish(ready.kind), None)
            .unwrap()
            .automatic
            .unwrap();
        assert_eq!(automatic, Automatic::EnableMulti);
        client
            .action(
                owner,
                r.now,
                &format!("{prefix} exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -"),
            )
            .unwrap();
        let grant = client::Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        };
        for (serial, kind, result) in [
            (1, client::Kind::Initial, client::ResultOf::Granted(grant)),
            (2, client::Kind::Confirm, client::ResultOf::Confirmed),
        ] {
            if serial == 2 {
                for action in ["subscribe 1", "confirm 2 8000000000"] {
                    client
                        .action(owner, r.now, &format!("{prefix} {action}"))
                        .unwrap();
                }
            }
            let ticket = client::Ticket {
                owner,
                serial,
                kind,
            };
            client
                .observe(
                    owner,
                    serial,
                    r.now,
                    client::Observation::Complete { ticket, result },
                    |v| Ok(v.len()),
                )
                .unwrap();
        }
        client
            .action(owner, r.now, &format!("{prefix} registered 1"))
            .unwrap();
        let registered = client.legacy(owner, r.now, "registered").unwrap().unwrap();
        let _ = r.notice(N::Publish(registered.kind), None).unwrap();
        r.s.registration(owner, true, client.registered(), true)
            .unwrap();
        let mut line = Self { owner, client };
        line.command(r, Request::Automatic(automatic));
        let ready = line
            .client
            .legacy(owner, r.now, "multi ready")
            .unwrap()
            .unwrap();
        let _ = r
            .notice(N::Publish(ready.kind), ready.serial.map(|v| v - 100))
            .unwrap();
        line
    }
    fn command(&mut self, r: &mut Rig, req: Request<'_>) {
        r.owner = self.owner;
        let t = token(r.req(req).unwrap());
        let mut written = 0;
        let u =
            r.s.dispatch_ims(&mut r.b, t, r.now, |binding, serial, cmd| {
                assert_eq!(binding, self.owner);
                let key = ims::Key {
                    binding,
                    serial: serial + 100,
                };
                let delivery = self.client.send(binding, key.serial, r.now, cmd, |bytes| {
                    written += 1;
                    Ok(bytes.len())
                })?;
                Ok(ims::Receipt {
                    key,
                    serial: Some(serial),
                    delivery,
                })
            })
            .unwrap();
        assert_eq!(written, 1);
        assert!(u.reply.is_some_and(|reply| reply.result.is_ok()));
    }
    fn line(&mut self, r: &mut Rig, text: &str, ids: [Option<Id>; 2]) -> Update<'static> {
        r.owner = self.owner;
        let e = self
            .client
            .legacy(self.owner, r.now, text)
            .unwrap()
            .unwrap();
        let target = match e.kind {
            E::Leg {
                key,
                state: LegState::Ended,
                ..
            } => ids[(key.position - 1) as usize],
            E::Ended(_) => ids[0],
            _ => None,
        };
        r.worker(target, N::Voice(e.kind), e.serial.map(|v| v - 100))
            .unwrap()
    }
    fn group(
        &mut self,
        r: &mut Rig,
        batch: Vec<Output>,
        ids: [Option<Id>; 2],
    ) -> Vec<Update<'static>> {
        batch
            .into_iter()
            .map(|event| match event {
                Output::Line(text) => self.line(r, &text, ids),
                _ => panic!("expected a correlated group report"),
            })
            .collect()
    }
}

// One shared local helper state. A foreign snapshot or binding is rejected
// by AudioSnapshot::apply or State::observe before any local effect.
struct Audio {
    owner: Binding,
    state: audio::State,
    starts: usize,
    stops: usize,
}
impl Audio {
    fn new(owner: Binding) -> Self {
        Self {
            owner,
            state: audio::State::new(owner),
            starts: 0,
            stops: 0,
        }
    }
    fn drain(&mut self, now: u64, mut u: audio::Update) {
        for _ in 0..16 {
            assert!(u.fault.is_none() && u.reply.is_none());
            let Some(effect) = u.effect else { return };
            assert_eq!(effect.ticket.binding(), self.owner);
            match effect.command {
                audio::Command::Start(s) if s.helper == audio::Helper::Voice => {
                    self.starts += 1;
                    assert_eq!(self.starts, 1);
                }
                audio::Command::Stop { session, .. } if session.helper == audio::Helper::Voice => {
                    self.stops += 1;
                    assert_eq!(self.stops, 1);
                }
                _ => (),
            }
            u = self
                .state
                .observe(
                    self.owner,
                    now,
                    audio::Event::Completed {
                        ticket: effect.ticket,
                        outcome: Outcome::Confirmed,
                        status: None,
                    },
                )
                .unwrap();
        }
        panic!("unbounded local effects")
    }
    fn apply(&mut self, r: &Rig, expected: &[Id]) {
        let snapshot = r.s.audio_roster(&r.b).unwrap();
        if !expected.is_empty() {
            assert_eq!(snapshot.owner, Some(self.owner));
            assert_eq!(
                snapshot
                    .apply(&mut self.state, other(self.owner), r.now)
                    .err(),
                Some(Error::Stale)
            );
        }
        assert_eq!(
            snapshot
                .calls()
                .list
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            expected
        );
        let current = snapshot.apply(&mut self.state, self.owner, r.now).unwrap();
        self.drain(r.now, current);
        assert_eq!(self.state.quiescent(), expected.is_empty());
    }
}

fn rig(owner: Binding) -> Rig {
    let mut r = Rig::new(owner, true);
    r.epoch = Some(EPOCH);
    prefer(&mut r, owner);
    r
}
fn no_public_change(u: &Update<'_>) {
    assert_eq!(u.announce, [None, None]);
    assert!(u.created.is_none() && u.hidden.is_none() && u.remote_finish.is_none());
    assert!(u.cancel_tones.is_none() && u.mm_finish.is_none());
}
fn assert_kept(r: &Rig, owner: Binding, id: Id, phase: Phase) {
    assert_eq!(r.s.view(&r.b, owner, id).unwrap().state, phase);
    assert!(r.s.visible(&r.b, owner, id));
    assert!(!r.s.visible(&r.b, other(owner), id));
}
fn no_foreign_removal(r: &mut Rig, protected: Binding) {
    for change in r.b.drain() {
        match change {
            Change::Removed { owner, .. }
            | Change::State {
                owner,
                new: support::State::Call(Phase::Ended, _),
                ..
            } => assert_ne!(owner, protected),
            _ => (),
        }
    }
}

struct Incoming {
    owner: Binding,
    call: mt::Incoming,
    executor: Executor,
    profile: cp::Profile,
    clear: usize,
}
impl Incoming {
    fn new(owner: Binding, now: u64) -> Self {
        let (call, actions) = offer(owner, now);
        let mut s = Self {
            owner,
            call,
            executor: Executor::new(owner),
            profile: profile(owner),
            clear: 0,
        };
        assert!(s.consume(actions).is_empty());
        s
    }
    fn consume(&mut self, items: Vec<mt::Intent>) -> Vec<String> {
        let mut reports = Vec::new();
        for action in items {
            if let Some(plan) = voice::incoming_plan(&action, &self.profile, LOCAL).unwrap() {
                let ticket = Ticket {
                    binding: self.owner,
                    dialog: DIALOG,
                    serial: self.executor.reserve().unwrap(),
                };
                let Completion::Complete {
                    ticket: actual,
                    report,
                } = self.executor.submit(ticket, plan)
                else {
                    panic!("plan failed")
                };
                assert_eq!(actual, ticket);
                assert!(report.failure.is_none());
                if matches!(action, mt::Intent::Clear) {
                    self.clear += 1;
                }
            }
            if let mt::Intent::Report(report) = action {
                reports.push(report.to_string());
            }
        }
        reports
    }
    fn ring(&mut self, r: &mut Rig, client: &mut LineClient) -> Update<'static> {
        let events = self
            .call
            .observe(self.owner, r.now, mt::Event::Prepared(true))
            .unwrap();
        let reports = self.consume(events);
        assert_eq!(reports.len(), 1);
        assert!(reports[0].starts_with("incoming "));
        client.line(r, &reports[0], [None, None])
    }
    fn accept<'a>(
        &'a mut self,
        r: &mut Rig,
        client: &mut LineClient,
        id: Id,
        audio: &mut Audio,
    ) -> (Driver, PlanControl<'a>) {
        client.command(r, Request::Voice(R::Answer(id)));
        let (handoff, events) = answer(&mut self.call, self.owner, r.now);
        let active = self.consume(events);
        assert_eq!(active, ["active"]);
        no_public_change(&client.line(r, &active[0], [Some(id), None]));
        audio.apply(r, &[id]);
        let mut io =
            PlanControl::new(self.owner, DIALOG, LOCAL, &self.profile, &mut self.executor).unwrap();
        let (driver, output) =
            Driver::new_planned(self.owner, DIALOG, r.now, config(), handoff, &mut io).unwrap();
        assert_eq!(output.len(), 1);
        no_public_change(&client.group(r, output, [Some(id), None])[0]);
        assert!(self
            .call
            .observe(self.owner, r.now, mt::Event::Handoff(true))
            .unwrap()
            .is_empty());
        assert!(self.call.is_done());
        (driver, io)
    }

    fn busy(&mut self, r: &mut Rig, client: &mut LineClient, refusal: &Update<'_>) {
        assert_eq!(refusal.automatic, Some(Automatic::Busy));
        no_public_change(refusal);
        client.command(r, Request::Automatic(Automatic::Busy));
        let events = self
            .call
            .observe(self.owner, r.now, mt::Event::Busy)
            .unwrap();
        let reports = self.consume(events);
        assert_eq!(reports, ["ended busy"]);
        let end = client.line(r, &reports[0], [None, None]);
        no_public_change(&end);
        assert_eq!(self.clear, 1);
        assert!(self.call.is_done());
        let trace = self.executor.trace.borrow();
        assert!(trace.steps.iter().all(|(t, _)| t.binding == self.owner));
        assert_eq!(
            trace
                .steps
                .iter()
                .filter(|(_, c)| *c == cp::Command::CallList)
                .count(),
            2
        );
    }
}

// The CS indication becomes an object immediately. Announcement is deferred
// until the number arrives or the 700 ms deadline. A losing SIP INVITE has
// its own CP list cleanup but no MM call to remove.
#[test]
fn cs_first_and_cs_between_invite_and_ready_keep_the_original_announcement() {
    let mut cases = 0;
    for owner in [ONE, TWO] {
        let peer = other(owner);
        for pending in [false, true] {
            for elapsed in [0, ANNOUNCE - 1, ANNOUNCE, ANNOUNCE + 1] {
                for announce_first in [false, true] {
                    let mut r = rig(owner);
                    let mut incoming = LineClient::new(&mut r, peer);
                    let mut offer = pending.then(|| Incoming::new(peer, r.now));
                    r.owner = owner;
                    let first = r.frame(1, RING).unwrap();
                    assert_eq!(first.announce, [None, None]);
                    let id = r.s.current_call(&r.b, owner).unwrap().unwrap();
                    assert_kept(&r, owner, id, Phase::Incoming);
                    let mut audio = Audio::new(owner);
                    audio.apply(&r, &[id]);
                    let start = r.now;
                    r.now += elapsed;
                    prefer(&mut r, peer);
                    let early = if announce_first {
                        let tick = r.event(Event::Tick).unwrap();
                        let due = elapsed >= ANNOUNCE;
                        assert_eq!(tick.announce, [due.then_some(id), None]);
                        due
                    } else {
                        false
                    };
                    let mut mt = offer.take().unwrap_or_else(|| Incoming::new(peer, r.now));
                    let refusal = mt.ring(&mut r, &mut incoming);
                    mt.busy(&mut r, &mut incoming, &refusal);
                    assert_kept(&r, owner, id, Phase::Incoming);
                    no_foreign_removal(&mut r, owner);
                    audio.apply(&r, &[id]);
                    assert_eq!(audio.starts, 0);
                    r.owner = owner;
                    r.now = r.now.max(start + ANNOUNCE);
                    let tick = r.event(Event::Tick).unwrap();
                    assert_eq!(tick.announce, [(!early).then_some(id), None]);
                    no_public_change(&r.event(Event::Tick).unwrap());
                    let _ = r.frame(2, DOWN).unwrap();
                    assert_eq!(r.state(id), Phase::Ended);
                    audio.apply(&r, &[]);
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 32);
    println!("cs_first cases={cases} one_announcement={cases} foreign_removal=0");
}

fn peer_cleanup(r: &mut Rig, client: &mut LineClient, protected: Binding) {
    let mut competing = Incoming::new(client.owner, r.now);
    let response = competing.ring(r, client);
    competing.busy(r, client, &response);
    no_foreign_removal(r, protected);
}

// A change of preferred voice line affects the next outgoing selection. It
// does not transfer an existing incoming announcement, its waiting leg,
// the generation, the worker epoch, or the shared local helper.
#[test]
fn invite_first_glare_and_preference_changes_leave_the_correct_two_legs_visible() {
    let mut cases = 0;
    for owner in [ONE, TWO] {
        let peer = other(owner);
        for swap in 0..4 {
            for paging in [owner, peer] {
                for competing_stage in 0..3 {
                    let mut r = rig(owner);
                    let mut primary = LineClient::new(&mut r, owner);
                    let mut secondary = LineClient::new(&mut r, peer);
                    let mut mt = Incoming::new(owner, r.now);
                    if swap == 0 {
                        prefer(&mut r, peer)
                    }
                    let ringing = mt.ring(&mut r, &mut primary);
                    let id = ringing.announce[0].unwrap();
                    assert_eq!(ringing.announce, [Some(id), None]);
                    assert_kept(&r, owner, id, Phase::Incoming);
                    if swap == 1 {
                        prefer(&mut r, peer)
                    }
                    let mut audio = Audio::new(owner);
                    audio.apply(&r, &[id]);
                    r.owner = paging;
                    no_public_change(&r.frame(1, RING).unwrap());
                    if competing_stage == 0 {
                        peer_cleanup(&mut r, &mut secondary, owner)
                    }
                    assert_kept(&r, owner, id, Phase::Incoming);
                    audio.apply(&r, &[id]);
                    let trace = mt.executor.trace.clone();
                    let (mut driver, mut io) = mt.accept(&mut r, &mut primary, id, &mut audio);
                    let session = audio.state.session(audio::Helper::Voice).unwrap();
                    assert_eq!(session.start.binding(), owner);
                    if swap == 2 {
                        prefer(&mut r, peer)
                    }
                    if competing_stage == 1 {
                        peer_cleanup(&mut r, &mut secondary, owner)
                    }
                    audio.apply(&r, &[id]);
                    assert_eq!(r.s.active(&r.b), Some((owner, id)));
                    let invite = request(9, "INVITE", 1, "");
                    let waiting = driver
                        .step_planned(owner, DIALOG, r.now, Input::Packet(&invite), &mut io)
                        .unwrap();
                    let reports = primary.group(&mut r, waiting, [Some(id), None]);
                    assert_eq!(reports.len(), 1);
                    let second = reports[0].announce[0].unwrap();
                    assert_ne!(id, second);
                    let ids = [Some(id), Some(second)];
                    let replay = driver
                        .step_planned(owner, DIALOG, r.now, Input::Packet(&invite), &mut io)
                        .unwrap();
                    assert!(replay.is_empty());
                    if swap == 3 {
                        prefer(&mut r, peer)
                    }
                    if competing_stage == 2 {
                        peer_cleanup(&mut r, &mut secondary, owner)
                    }
                    r.owner = paging;
                    no_public_change(&r.frame(2, RING).unwrap());
                    no_public_change(&r.frame(3, DOWN).unwrap());
                    // The other line may send an uncorrelated Done or an
                    // old callback. Neither is authority over this group.
                    r.owner = peer;
                    no_public_change(&r.send(E::MultiDone));
                    assert_eq!(
                        r.worker(Some(second), N::Voice(E::Ended("remote".into())), None)
                            .err(),
                        Some(Error::Stale)
                    );
                    assert!(matches!(
                        driver.step_planned(peer, DIALOG, r.now, control(&Voice::Quit), &mut io),
                        Err(Error::Stale)
                    ));
                    assert_kept(&r, owner, id, Phase::Active);
                    assert_kept(&r, owner, second, Phase::Waiting);
                    assert!(r.s.list(&r.b, peer).unwrap().is_empty());
                    no_foreign_removal(&mut r, owner);
                    audio.apply(&r, &[id, second]);
                    assert_eq!(audio.state.session(audio::Helper::Voice), Some(session));
                    assert_eq!((audio.starts, audio.stops), (1, 0));
                    let done = driver
                        .step_planned(owner, DIALOG, r.now, control(&Voice::Quit), &mut io)
                        .unwrap();
                    let done = primary.group(&mut r, done, ids);
                    let ended = done.iter().filter_map(|u| u.mm_finish).collect::<Vec<_>>();
                    assert_eq!(ended.len(), 2);
                    for (finish, expected) in ended.iter().zip([id, second]) {
                        assert_eq!(
                            (finish.binding, finish.worker_epoch, finish.id),
                            (owner, EPOCH, expected)
                        );
                        assert_eq!(r.state(expected), Phase::Ended);
                    }
                    assert!(driver.done() && !io.blocked());
                    audio.apply(&r, &[]);
                    assert_eq!((audio.starts, audio.stops), (1, 1));
                    assert!(trace.borrow().steps.iter().all(|(t, _)| t.binding == owner));
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 48);
    println!("invite_first cases={cases} alerts=96 shared_starts={cases} shared_stops={cases} foreign_removal=0");
}

#[test]
fn replacing_the_other_sim_does_not_unpublish_a_ringing_call() {
    for owner in [ONE, TWO] {
        let peer = other(owner);
        let mut r = rig(owner);
        let mut primary = LineClient::new(&mut r, owner);
        let _foreign = LineClient::new(&mut r, peer);
        let mut call = Incoming::new(owner, r.now);
        let id = call.ring(&mut r, &mut primary).announce[0].unwrap();
        let mut audio = Audio::new(owner);
        audio.apply(&r, &[id]);
        let old = audio.state.session(audio::Helper::Inhibit).unwrap();
        prefer(&mut r, peer);
        let fresh = Binding {
            slot: peer.slot,
            generation: peer.generation + 1,
        };
        assert!(r.s.interrupt(peer).is_none());
        r.b.update_line(Line {
            owner: fresh,
            state: LineState::Home,
        })
        .unwrap();
        r.s.seed(fresh, 0).unwrap();
        r.owner = peer;
        assert_eq!(r.frame(1, RING).err(), Some(Error::Stale));
        assert_eq!(
            r.worker(None, N::Voice(E::MultiDone), None).err(),
            Some(Error::Stale)
        );
        assert_eq!(audio.state.interrupt(peer).err(), Some(Error::Stale));
        r.owner = fresh;
        no_public_change(&r.frame(1, RING).unwrap());
        no_foreign_removal(&mut r, owner);
        assert_kept(&r, owner, id, Phase::Incoming);
        audio.apply(&r, &[id]);
        assert_eq!(audio.state.session(audio::Helper::Inhibit), Some(old));
        let stop = audio.state.interrupt(owner).unwrap();
        audio.drain(r.now, stop);
        assert!(audio.state.released());
    }
    println!("other_replacement cases=2 foreign_removal=0");
}

// Replacement retires exactly the old generation. An unconfirmed cleanup
// blocks reuse of the helper until separately reconciled. Its late final
// report cannot delete a new announcement, even if the dialog number repeats.
#[test]
fn active_generation_replacement_waits_for_release_and_fences_old_reports() {
    let mut cases = 0;
    for owner in [ONE, TWO] {
        let peer = other(owner);
        for unknown in [false, true] {
            let mut r = rig(owner);
            let mut primary = LineClient::new(&mut r, owner);
            let mut secondary = LineClient::new(&mut r, peer);
            let mut first = Incoming::new(owner, r.now);
            let id = first.ring(&mut r, &mut primary).announce[0].unwrap();
            let current = first.executor.current.clone();
            let trace = first.executor.trace.clone();
            let mut audio = Audio::new(owner);
            let (mut driver, mut io) = first.accept(&mut r, &mut primary, id, &mut audio);
            assert_eq!(audio.starts, 1);
            let fresh = Binding {
                slot: owner.slot,
                generation: owner.generation + 1,
            };
            let before = trace.borrow().reservations;
            prefer(&mut r, peer);
            assert!(r.s.interrupt(owner).is_none());
            r.b.update_line(Line {
                owner: fresh,
                state: LineState::Home,
            })
            .unwrap();
            r.s.seed(fresh, 0).unwrap();
            current.set((fresh, DIALOG));
            assert!(r.b.object(id).is_err());
            let removed = r.b.drain().filter(|change| {
                matches!(change,Change::Removed{owner:line,id:key,..} if *line==owner && *key==id)
            }).count();
            assert_eq!(removed, 1);
            let release = audio.state.interrupt(owner).unwrap();
            assert!(!audio.state.released());
            if unknown {
                let first = release.effect.unwrap();
                assert!(matches!(first.command, audio::Command::Control(None)));
                let disputed = audio
                    .state
                    .observe(
                        owner,
                        r.now,
                        audio::Event::Completed {
                            ticket: first.ticket,
                            outcome: Outcome::Unknown,
                            status: None,
                        },
                    )
                    .unwrap();
                // Local shutdown can continue, but the disputed command
                // remains single-use and the helper cannot be reassigned.
                assert_eq!(disputed.fault, Some(Error::Aborted));
                audio.drain(
                    r.now,
                    audio::Update {
                        fault: None,
                        ..disputed
                    },
                );
                assert!(audio.state.uncertain() && !audio.state.released());
                assert_eq!(audio.state.interrupt(owner).err(), Some(Error::Stale));
                let reconciled = audio
                    .state
                    .observe(
                        owner,
                        r.now,
                        audio::Event::Reconciled {
                            ticket: first.ticket,
                            applied: true,
                        },
                    )
                    .unwrap();
                audio.drain(r.now, reconciled);
            } else {
                audio.drain(r.now, release);
            }
            assert!(audio.state.released());
            assert_eq!(audio.stops, 1);
            let mut next = Incoming::new(peer, r.now);
            let new_id = next.ring(&mut r, &mut secondary).announce[0].unwrap();
            assert_ne!(id, new_id);
            let mut local = Audio::new(peer);
            local.apply(&r, &[new_id]);
            r.owner = owner;
            assert_eq!(
                r.worker(None, N::Voice(E::MultiDone), None).err(),
                Some(Error::Stale)
            );
            assert_eq!(r.frame(1, DOWN).err(), Some(Error::Stale));
            assert!(matches!(
                driver.step_planned(owner, DIALOG, r.now, control(&Voice::Quit), &mut io),
                Err(Error::Stale)
            ));
            assert_eq!(trace.borrow().reservations, before);
            assert_kept(&r, peer, new_id, Phase::Incoming);
            no_foreign_removal(&mut r, peer);
            local.apply(&r, &[new_id]);
            assert!(!local.state.quiescent());
            cases += 1;
        }
    }
    assert_eq!(cases, 4);
    println!("active_replacement cases={cases} uncertain=2 stale_clear=0 foreign_removal=0");
}
