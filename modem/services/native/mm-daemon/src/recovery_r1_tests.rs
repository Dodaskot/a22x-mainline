//! Synthetic R1 recovery. No system or session connection and no network
//! method is submitted. The only possible calls on our test bus are reads.
use super::super::{bearer, nm, Outcome};
use super::*;
use crate::source::{Radio, Witness};
use a22x_data_service::Update;
use a22x_network_core as net;
use a22x_profile_native::{Generation, Status};
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState},
};
use dbus::{
    arg::{PropMap, RefArg, Variant},
    channel::Sender,
    Path,
};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    num::NonZeroU32,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

const SECOND: u64 = 1_000_000_000;
const NOW: u64 = 10 * SECOND;
const CARD: &str = "SIM1 READY events=7 latest=READY query=READY\n";
const B: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const PEER: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
const WATCH: Operation = Operation {
    binding: B,
    serial: 17,
};
const UP: Operation = Operation {
    binding: B,
    serial: 18,
};

thread_local! {
    /// No card is in the slot of SIM2.
    static ALONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn paired() -> bool {
    !ALONE.get()
}

fn files(now_ns: u64, pdn: bool) -> files::Snapshot {
    files::Snapshot {
        now_ns,
        monotonic_ms: now_ns / 1_000_000,
        explicit: Some(Slot::One),
        selected: Some(Slot::One),
        owner: Some(Slot::One),
        mobile_enabled: true,
        radio_on: true,
        lane: Some(net::Lane {
            slot: Slot::One,
            phase: 5,
            want: 0,
            step: 0,
            fail: 0,
            switches: 1,
        }),
        status: net::Status {
            stamps_ms: [Some(1000); 5],
            pdn: Some(if pdn { 5 } else { 0 }),
            registered: Some(8),
            state: Some(2),
            faults: [Some(0); 4],
        },
        session: pdn.then(|| files::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap()),
        ..Default::default()
    }
}

fn views(connected: bool) -> Views {
    let f = files(NOW, true);
    let primary = View {
        owner: B,
        state: if connected { 11 } else { 8 },
        config: if connected {
            bearer::bearer_config(f.session.unwrap(), f.dns64, bearer::Family::Dual).unwrap()
        } else {
            Default::default()
        },
    };
    [
        Some(primary),
        paired().then(|| View {
            owner: PEER,
            state: 8,
            config: Default::default(),
        }),
    ]
}

fn observed(now: u64, connected: bool, revision: u64) -> Evidence<'static> {
    let mut core = Backend::new(NonZeroU32::new(1).unwrap());
    let card = a22x_profile_service::Observation::parse(b"version=2 run_ns=1000000000 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap().key();
    let lines = [B, PEER].map(|owner| {
        if owner == PEER && !paired() {
            return None;
        }
        core.update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
        Some(Radio {
            owner: if owner == B {
                Witness::Primary(7)
            } else {
                Witness::Secondary(Generation { card, serial: 1 })
            },
            card: Status::Ready,
            status: LineState::Home,
            unlock: 1,
            registration: 1,
            access: 1 << 14,
            packet: 2,
            packet_code: Some(2),
            packet_act: None,
            circuit: true,
            quality: (0, false),
            modem_state: None,
        })
    });
    let gates = Gates {
        cards: CARD,
        run_ns: SECOND,
        revision,
        owns_name: true,
        allowed: true,
        session: true,
        internet_held: false,
        mms_busy: false,
        idle: true,
    };
    evidence(files(now, true), lines, &core, views(connected), gates).unwrap()
}

fn seal(e: &Evidence<'_>) -> Seal {
    Seal {
        scope: e.cut.scope,
        switches: 1,
        home: Home::new("00101").unwrap(),
        template: 2,
    }
}

fn start() -> Controller {
    let mut c = Controller::default();
    c.bind(B).unwrap();
    if paired() {
        c.bind(PEER).unwrap();
    }
    let up = views(true)[0].unwrap();
    assert_eq!(c.publication(Some(up)).unwrap(), 1);
    assert!(matches!(c.next_mode(up, NOW), Ok(Some(Mode::Watch))));
    assert!(c
        .r1
        .start_watch((B, 1), files(NOW, true), NOW)
        .unwrap()
        .is_none());
    let e = observed(NOW, true, 1);
    c.r1.seal = Some(seal(&e));
    c.automatic(WATCH, NOW, Mode::Watch, e).unwrap();
    c
}

// Exercise the scheduling and spending boundaries directly. The inactive
// proof is never a grant and this fixture cannot issue an NM call.
fn reading_inactive(c: &mut Controller, now: u64) -> bool {
    let flight = c.flight.as_mut().unwrap();
    flight.stage = Stage::Reading;
    if flight.proof.is_none() {
        assert_eq!(flight.op, WATCH);
        flight.proof = Some(super::super::ProfileProof {
            owner: ":1.19".into(),
            path: "/test/profile".into(),
            version: 3,
        });
    }
    let op = flight.op;
    let deferred = c.r1.defer_watch(flight, now);
    c.failed(
        op,
        if deferred {
            Error::InProgress
        } else {
            Error::Rejected
        },
    )
    .unwrap();
    assert!(c.grant.is_none() && c.pending().is_none() && !c.resumable(now));
    deferred
}

#[test]
fn owner_loss_can_only_reobserve_a_surviving_publication_from_scratch() {
    let up = views(true)[0].unwrap();
    for manager in [nm::Manager::Network, nm::Manager::Modem] {
        let mut c = start();
        assert!(reading_inactive(&mut c, NOW));
        c.r1.frame = Some(views(true));
        let next = NOW + 1;
        c.local_event(
            &Update {
                owner_changed: Some(manager),
                ..Default::default()
            },
            Some(files(next, true)),
        );
        assert!(c.r1.inactive.is_none() && c.r1.seal.is_none() && c.r1.frame.is_none());
        assert!(c.pending().is_none() && c.grant.is_none() && !c.resumable(next));
        assert_eq!(c.publication(Some(up)).unwrap(), 1);
        assert!(c.next_mode(views(false)[0].unwrap(), next).is_err());
        if manager == nm::Manager::Modem {
            assert!(c.next_mode(up, next).unwrap().is_none());
            continue;
        }
        assert!(matches!(c.next_mode(up, next), Ok(Some(Mode::Watch))));
        assert!(c
            .r1
            .start_watch((B, 1), files(next, true), next)
            .unwrap()
            .is_none());
        assert_eq!(c.r1.reads, 1);
        let op = Operation {
            serial: WATCH.serial + 1,
            ..WATCH
        };
        let e = observed(next, true, 1);
        c.r1.seal = Some(seal(&e));
        c.automatic(op, next, Mode::Watch, e).unwrap();
        let f = c.flight.as_ref().unwrap();
        assert!(matches!(f.stage, Stage::Inspect) && f.proof.is_none());
        c.failed(op, Error::Stale).unwrap();
        assert!(c.next_mode(up, next + WATCH_INTERVAL).unwrap().is_none());
    }
}

// Supply a synthetic, typed prior observation only at the boundary
// under test. No policy lease or directed command is created.
fn prior_observation() -> Controller {
    let mut c = start();
    c.failed(WATCH, Error::Stale).unwrap();
    c.grant = Some(super::super::Grant {
        proof: super::super::ProfileProof {
            owner: ":1.19".into(),
            path: "/test/profile".into(),
            version: 3,
        },
        revision: 1,
        cards: CARD.into(),
        expires: NOW + LOST_WINDOW,
        lost: false,
    });
    c
}

#[test]
fn owner_loss_during_down_or_after_ack_never_reissues_the_previous_activation() {
    for phase in 0..3 {
        let mut c = prior_observation();
        lost(&mut c, NOW + 1);
        if phase != 0 {
            restore(&mut c, NOW + 2);
        }
        if phase == 2 {
            c.r1.loss.as_mut().unwrap().proof = None;
            c.update = Some(net::RecoveryUpdate {
                op: UP,
                outcome: Outcome::Confirmed,
                poll_after_ns: None,
            });
        }
        c.local_event(
            &Update {
                owner_changed: Some(nm::Manager::Network),
                ..Default::default()
            },
            Some(files(NOW + 3, true)),
        );
        if phase == 2 {
            let ack = c.take_update().unwrap();
            assert!(ack.op == UP && ack.outcome == Outcome::Confirmed);
            assert!(c.take_update().is_none());
        }
        for now in [NOW + 4, NOW + WATCH_INTERVAL, NOW + LOST_WINDOW] {
            c.local_event(
                &Update {
                    wwan_enabled: Some(true),
                    ..Default::default()
                },
                Some(files(now, true)),
            );
            assert!(!c.resumable(now) && c.pending().is_none() && c.r1.loss.is_none());
            assert!(c.next_mode(views(false)[0].unwrap(), now).is_err());
            assert!(c
                .automatic(UP, now, Mode::Up, observed(now, false, 2))
                .is_err());
            assert!(c.published.is_some_and(|v| !v.config.connected()));
        }
        // A later normal client publication can be watched, never revived
        // solely by the return of NM or a late result of the old request.
        assert_eq!(c.publication(views(true)[0]).unwrap(), 3);
        assert!(matches!(
            c.next_mode(views(true)[0].unwrap(), NOW + LOST_WINDOW),
            Ok(Some(Mode::Watch))
        ));
    }
}

#[test]
fn wwan_invalidation_or_an_independent_close_cannot_turn_into_a_new_up() {
    for phase in 0..3 {
        let mut c = prior_observation();
        if phase != 0 {
            lost(&mut c, NOW + 1);
        }
        if phase == 2 {
            restore(&mut c, NOW + 2);
        }
        // The same cancellation is used for an explicit WWAN invalidation
        // and for a close outside recovery. It wins even over simultaneous
        // evidence of an involuntary withdrawal.
        c.local_event(
            &Update {
                forget_primary: true,
                resample: true,
                primary_down: phase == 0,
                ..Default::default()
            },
            Some(files(NOW + 3, phase == 2)),
        );
        assert!(c.grant.is_none() && c.r1.loss.is_none() && c.r1.seal.is_none());
        if phase == 0 {
            assert!(c
                .next_mode(views(true)[0].unwrap(), NOW + 4)
                .unwrap()
                .is_none());
            assert_eq!(c.publication(views(false)[0]).unwrap(), 2);
        }
        let now = NOW + 5;
        c.local_event(
            &Update {
                wwan_enabled: Some(true),
                ..Default::default()
            },
            Some(files(now, true)),
        );
        assert!(c.next_mode(views(false)[0].unwrap(), now).is_err());
        let mut down = observed(now, false, 2);
        down.cut.files = files(now, false);
        down.gates.session = false;
        assert_eq!(
            c.automatic(UP, now, Mode::Down, down),
            Err(Error::WrongState)
        );
        assert_eq!(
            c.automatic(UP, now, Mode::Up, observed(now, false, 2)),
            Err(Error::WrongState)
        );
        assert!(c.pending().is_none() && c.attempt.is_none() && !c.resumable(now));
        assert_eq!(c.publication(views(true)[0]).unwrap(), 3);
        assert!(matches!(
            c.next_mode(views(true)[0].unwrap(), now),
            Ok(Some(Mode::Watch))
        ));
    }
}

#[test]
fn inactive_profile_allows_at_most_three_observations_and_no_activation() {
    let mut c = start();
    let mut now = NOW;
    let view = views(true)[0].unwrap();
    for read in 1..=3 {
        assert_eq!(reading_inactive(&mut c, now), read < 3);
        assert!(c
            .next_mode(view, now + WATCH_INTERVAL - 1)
            .unwrap()
            .is_none());
        now += WATCH_INTERVAL;
        if read == 3 {
            assert!(c.next_mode(view, now).unwrap().is_none());
            assert!(c.r1.start_watch((B, 1), files(now, true), now).is_err());
            break;
        }
        assert!(matches!(c.next_mode(view, now), Ok(Some(Mode::Watch))));
        let prior =
            c.r1.start_watch((B, 1), files(now, true), now)
                .unwrap()
                .unwrap();
        assert_eq!(
            (&*prior.owner, &*prior.path, prior.version),
            (":1.19", "/test/profile", 3)
        );
        let op = Operation {
            serial: WATCH.serial + read,
            ..WATCH
        };
        c.automatic(op, now, Mode::Watch, observed(now, true, 1))
            .unwrap();
        c.flight.as_mut().unwrap().proof = Some(prior);
    }
    c.local_event(
        &Update {
            primary_down: true,
            ..Default::default()
        },
        Some(files(now, false)),
    );
    assert!(c.r1.loss.is_none() && !c.resumable(now));
}

#[test]
fn inactive_observation_does_not_survive_withdrawal_or_context_change() {
    let now = NOW + WATCH_INTERVAL;
    let view = views(true)[0].unwrap();
    for stop in 0..7 {
        let mut c = start();
        assert!(reading_inactive(&mut c, NOW));
        let mut changed = files(now, true);
        match stop {
            0 => c.foreground(),
            1 => c.interrupt(PEER),
            2 => changed.status.stamps_ms[4] = Some(1001),
            3 => changed.selected = Some(Slot::Two),
            4 => changed.explicit = None,
            5 => changed.mobile_enabled = false,
            _ => changed.radio_on = false,
        }
        assert!(c.r1.start_watch((B, 1), changed, now).is_err());
        assert!(c.next_mode(view, now).unwrap().is_none());
        assert!(c.grant.is_none() && c.r1.loss.is_none());
    }
    for error in [Error::Rejected, Error::Timeout, Error::Aborted] {
        let mut c = start();
        c.failed(WATCH, error).unwrap();
        assert!(c.next_mode(view, now).unwrap().is_none());
    }
}

#[test]
fn observe_context_drift_even_if_the_next_poll_has_the_previous_values() {
    let mut c = start();
    assert!(reading_inactive(&mut c, NOW));
    let mut temporary = files(NOW + 1, true);
    temporary.status.stamps_ms[4] = Some(1001);
    c.local_event(&Update::default(), Some(temporary));
    c.local_event(&Update::default(), Some(files(NOW + 2, true)));
    assert!(c.r1.inactive.is_none() && c.r1.seal.is_none());
    assert!(c
        .next_mode(views(true)[0].unwrap(), NOW + WATCH_INTERVAL)
        .unwrap()
        .is_none());
    let s = seal(&observed(NOW, true, 1));
    let mut loss = Loss {
        proof: None,
        release: None,
        cards: CARD.into(),
        last: files(NOW, false),
        revision: 2,
        until: NOW + LOST_WINDOW,
    };
    assert!(s.current(loss.last));
    for phase in 1..=4 {
        let mut next = files(NOW + phase, false);
        next.status.pdn = Some(phase);
        assert!(loss.advance(next));
    }
    let mut replacement = files(NOW + 5, true);
    replacement.status.stamps_ms[0] = Some(1001);
    assert!(!s.current(replacement) && !loss.advance(replacement));
    let mut fresh = files(NOW + 5, true);
    fresh.status.stamps_ms[4] = Some(1001);
    assert!(s.current(fresh) && loss.advance(fresh));
    // Even a valid fresh session cannot create a missing NM lease.
    c.r1.loss = Some(loss);
    assert!(!c.r1.restored(2, NOW + 6));
}

fn lost(c: &mut Controller, now: u64) {
    c.local_event(
        &Update {
            primary_down: true,
            ..Default::default()
        },
        Some(files(now, false)),
    );
    assert_eq!(c.publication(views(false)[0]).unwrap(), 2);
    assert!(c.grant.is_none() && c.r1.loss.is_some() && !c.resumable(now));
}

fn restore(c: &mut Controller, now: u64) {
    c.local_event(&Update::default(), Some(files(now, true)));
    assert!(c.resumable(now));
    assert!(matches!(
        c.next_mode(views(false)[0].unwrap(), now),
        Ok(Some(Mode::Up))
    ));
}

// Exercise the real network-core decision against two in-memory walks.
// No private bus or client transport participates in these tests.
use crate::data::network_fixture as model;

const DROP: Operation = Operation {
    binding: B,
    serial: 18,
};

fn offline_cut(now: u64) -> Evidence<'static> {
    let mut cut = observed(now, false, 2);
    cut.cut.files = files(now, false);
    cut.gates.session = false;
    cut
}

fn survey(
    c: &mut Controller,
    fresh: Evidence<'_>,
    first: model::Fixture,
    second: model::Fixture,
) -> Result<Mode> {
    let op = c.pending().unwrap();
    first.read(|a| {
        second.read(|b| {
            fresh.project(|e| {
                let pair = second.survey(a, b, e);
                let checked = c.policy.checked(op, fresh.cut.files.now_ns, pair)?;
                assert_eq!(checked.op, op);
                Ok(match checked.action {
                    net::Action::Remembered => Mode::Watch,
                    net::Action::Deactivate { owner, active } => {
                        assert_eq!((owner, active), (model::OWNER, ACTIVE));
                        Mode::Down
                    }
                    net::Action::Activate {
                        owner,
                        path,
                        device,
                    } => {
                        assert_eq!((owner, path, device), (model::OWNER, PATH, DEV));
                        Mode::Up
                    }
                })
            })
        })
    })
}

fn watched_loss() -> Controller {
    let mut c = start();
    let active = model::Fixture::new(Slot::One);
    let cut = observed(NOW + 1, true, 1);
    let scope = cut.cut.scope;
    assert!(matches!(
        survey(&mut c, cut, active, active),
        Ok(Mode::Watch)
    ));
    // Supply the private reader's matching profile proof. The actual
    // policy lease above cannot be established by this proof alone.
    c.flight = None;
    c.saved = Some((scope, PATH.into()));
    c.grant = Some(super::super::Grant {
        proof: super::super::ProfileProof {
            owner: model::OWNER.into(),
            path: PATH.into(),
            version: active.version,
        },
        revision: 1,
        cards: CARD.into(),
        expires: NOW + LOST_WINDOW,
        lost: false,
    });
    lost(&mut c, NOW + 2);
    assert!(matches!(
        c.next_mode(views(false)[0].unwrap(), NOW + 3),
        Ok(Some(Mode::Down))
    ));
    c
}

#[test]
fn release_spends_only_the_watched_activation_and_requires_a_new_session() {
    let active = model::Fixture::new(Slot::One);
    for outcome in [Outcome::Confirmed, Outcome::Unknown, Outcome::Rejected] {
        let mut c = watched_loss();
        c.automatic(DROP, NOW + 3, Mode::Down, offline_cut(NOW + 3))
            .unwrap();
        assert!(matches!(
            survey(&mut c, offline_cut(NOW + 4), active, active),
            Ok(Mode::Down)
        ));
        c.flight.as_mut().unwrap().stage = Stage::Applying;
        // Even a granted release is not a dispatched release.
        assert!(!c.own_close(
            B,
            bearer::Request::SimpleDisconnect(bearer::Target::All),
            model::OWNER,
            NOW + 4
        ));
        c.clock(NOW + 5).unwrap();
        c.complete(nm::Completion::Applied { op: DROP, outcome })
            .unwrap();
        assert_eq!(c.take_update().unwrap().outcome, outcome);
        assert!(!c.r1.may_release(2, NOW + 6));
        assert!(!c.resumable(NOW + 6));
        let next = Operation { serial: 19, ..DROP };
        assert!(c
            .automatic(next, NOW + 6, Mode::Down, offline_cut(NOW + 6))
            .is_err());
        c.local_event(&Update::default(), Some(files(NOW + 7, true)));
        assert_eq!(c.resumable(NOW + 7), outcome == Outcome::Confirmed);
        assert_eq!(c.uncertain().is_some(), outcome == Outcome::Unknown);
        let up = c.automatic(next, NOW + 8, Mode::Up, observed(NOW + 8, false, 2));
        if outcome != Outcome::Confirmed {
            assert!(up.is_err() && c.pending().is_none());
            continue;
        }
        up.unwrap();
        let inactive = model::Fixture {
            state: 30,
            reason: 39,
            ..active
        };
        assert!(matches!(
            survey(&mut c, observed(NOW + 9, false, 2), inactive, inactive),
            Ok(Mode::Up)
        ));
    }
}

#[test]
fn release_is_lost_on_foreign_owner_profile_wwan_or_registration_change() {
    let active = model::Fixture::new(Slot::One);
    for other in [
        model::Fixture {
            owner: ":1.31",
            ..active
        },
        model::Fixture {
            version: 3,
            rechecked: 3,
            ..active
        },
        model::Fixture {
            online: false,
            ..active
        },
        model::Fixture {
            state: 30,
            ..active
        },
    ] {
        let mut c = watched_loss();
        c.automatic(DROP, NOW + 3, Mode::Down, offline_cut(NOW + 3))
            .unwrap();
        assert!(survey(&mut c, offline_cut(NOW + 4), active, other).is_err());
        assert!(!c.r1.may_release(2, NOW + 5));
    }
    for which in 0..4 {
        let mut c = watched_loss();
        let mut f = files(NOW + 3, false);
        match which {
            0 => f.mobile_enabled = false,
            1 => f.status.registered = None,
            2 => f.selected = Some(Slot::Two),
            _ => f.lane.as_mut().unwrap().phase = 4,
        }
        c.local_event(&Update::default(), Some(f));
        assert!(c.r1.loss.is_none() && c.pending().is_none());
        assert!(c
            .automatic(DROP, NOW + 4, Mode::Down, offline_cut(NOW + 4))
            .is_err());
    }
}

#[test]
fn release_reader_is_cancelled_as_soon_as_n086_restarts() {
    let mut c = watched_loss();
    c.automatic(DROP, NOW + 3, Mode::Down, offline_cut(NOW + 3))
        .unwrap();
    for pdn in 1..=4 {
        let mut f = files(NOW + 3 + pdn, false);
        f.status.pdn = Some(pdn);
        c.local_event(&Update::default(), Some(f));
        assert!(c.pending().is_none() && c.uncertain().is_none());
        assert!(!c.r1.may_release(2, f.now_ns) && !c.resumable(f.now_ns));
    }
    restore(&mut c, NOW + 8);
}

// The MM controller uses the dbus crate's own, explicitly supplied private
// connection. No address or D-Bus service is discovered from the environment.
const DEV: &str = "/org/freedesktop/NetworkManager/Devices/3";
const ACTIVE: &str = "/org/freedesktop/NetworkManager/ActiveConnection/4";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/7";
const UUID: &str = "00000000-0000-0000-0000-000000000033";
static N: AtomicU64 = AtomicU64::new(1);

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Bus {
    address: String,
    mm: Connection,
    peer: Connection,
    _daemon: Daemon,
}

fn path(p: &str) -> Path<'static> {
    Path::new(p).unwrap()
}
fn arg(v: impl RefArg + 'static) -> Variant<Box<dyn RefArg>> {
    Variant(Box::new(v))
}

impl Bus {
    fn new() -> Self {
        let socket = format!(
            "unix:abstract=/a22x-mm-recovery-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let cfg = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../nm-client/tests/private-bus.conf"
        );
        let mut daemon = Daemon(
            Command::new("/usr/bin/dbus-daemon")
                .env_clear()
                .args([
                    &format!("--config-file={cfg}"),
                    &format!("--address={socket}"),
                    "--nofork",
                    "--print-address=1",
                    "--nopidfile",
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let address = BufReader::new(daemon.0.stdout.take().unwrap())
            .lines()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(address.split(',').next(), Some(socket.as_str()));
        let mm = Connection::new_address(&address).unwrap();
        let peer = Connection::new_address(&address).unwrap();
        mm.request_name(nm::MM, false, false, true).unwrap();
        peer.request_name(nm::NM, false, false, true).unwrap();
        for rule in nm::MATCH_RULES {
            mm.add_match_no_cb(rule).unwrap();
        }
        Self {
            address,
            mm,
            peer,
            _daemon: daemon,
        }
    }

    fn read(m: &Message, active: bool, version: u64) -> Message {
        let reply = m.method_return();
        let mut props = PropMap::new();
        match &*m.member().unwrap() {
            "ListConnections" => return reply.append1(vec![path(PATH)]),
            "GetSettings" => {
                let connection = PropMap::from([
                    ("type".into(), arg("gsm".to_owned())),
                    ("uuid".into(), arg(UUID.to_owned())),
                    ("autoconnect".into(), arg(true)),
                    ("interface-name".into(), arg(net::PORTS[0].to_owned())),
                ]);
                let gsm = PropMap::from([("device-id".into(), arg(net::DEVICE_IDS[0].to_owned()))]);
                let ipv4 = PropMap::from([
                    ("method".into(), arg("auto".to_string())),
                    ("route-metric".into(), arg(1040i64)),
                ]);
                return reply.append1(HashMap::from([
                    ("connection", connection),
                    ("gsm", gsm),
                    ("ipv4", ipv4),
                ]));
            }
            "GetAll" => {}
            _ => panic!("only read-only NM queries are permitted"),
        }
        let name: &str = m.read1().unwrap();
        let state = if active { 100u32 } else { 30u32 };
        match (&*m.path().unwrap(), name) {
            (net::nm::ROOT, nm::NM) => {
                props.insert("NetworkingEnabled".into(), arg(true));
                props.insert("WwanEnabled".into(), arg(true));
                props.insert("WwanHardwareEnabled".into(), arg(true));
                props.insert("Devices".into(), arg(vec![path(DEV)]));
                props.insert(
                    "ActiveConnections".into(),
                    arg(if active { vec![path(ACTIVE)] } else { vec![] }),
                );
            }
            (DEV, "org.freedesktop.NetworkManager.Device") => {
                props.insert("Managed".into(), arg(true));
                props.insert("Autoconnect".into(), arg(true));
                props.insert("DeviceType".into(), arg(8u32));
                props.insert("State".into(), arg(state));
                props.insert("StateReason".into(), arg((state, 0u32)));
                props.insert("Udi".into(), arg(net::MODEMS[0].to_owned()));
                props.insert("Interface".into(), arg(net::PORTS[0].to_owned()));
                props.insert("IpInterface".into(), arg(net::IFACE.to_owned()));
                props.insert(
                    "ActiveConnection".into(),
                    arg(path(if active { ACTIVE } else { "/" })),
                );
                props.insert("AvailableConnections".into(), arg(vec![path(PATH)]));
            }
            (DEV, "org.freedesktop.NetworkManager.Device.Modem") => {
                props.insert("DeviceId".into(), arg(net::DEVICE_IDS[0].to_owned()));
            }
            (ACTIVE, "org.freedesktop.NetworkManager.Connection.Active") => {
                props.insert("Type".into(), arg("gsm".to_owned()));
                props.insert("Uuid".into(), arg(UUID.to_owned()));
                props.insert("Devices".into(), arg(vec![path(DEV)]));
                props.insert("Connection".into(), arg(path(PATH)));
                props.insert("State".into(), arg(2u32));
            }
            (PATH, "org.freedesktop.NetworkManager.Settings.Connection") => {
                props.insert("VersionId".into(), arg(version));
            }
            _ => panic!("unexpected property read"),
        }
        reply.append1(props)
    }

    fn survey(
        &self,
        c: &mut Controller,
        t: &mut u64,
        connected: bool,
        active: bool,
        version: u64,
    ) -> usize {
        let limit = Instant::now() + Duration::from_secs(8);
        let mut reads = 0;
        while c.pending().is_some() && c.ready().is_none() {
            assert!(Instant::now() < limit);
            *t += 1;
            if c.needs_files() {
                c.refresh_files(files(*t, true), views(connected)).unwrap();
            }
            c.step(&self.mm, &self.mm.unique_name(), *t).unwrap();
            self.mm.channel().flush();
            self.peer
                .channel()
                .read_write(Some(Duration::ZERO))
                .unwrap();
            while let Some(m) = self.peer.channel().pop_message() {
                if m.msg_type() == MessageType::MethodCall {
                    if m.member().is_some_and(|s| &*s == "GetSettings") {
                        reads += 1;
                    }
                    self.peer.send(Self::read(&m, active, version)).unwrap();
                    self.peer.channel().flush();
                }
            }
            self.mm
                .channel()
                .read_write(Some(Duration::from_millis(1)))
                .unwrap();
            while let Some(m) = self.mm.channel().pop_message() {
                *t += 1;
                c.dispatch(&self.mm, *t, &m).unwrap();
            }
        }
        *t += 1;
        reads
    }

    fn watched(&self) -> (Controller, u64) {
        let mut c = start();
        let mut t = NOW;
        let reads = self.survey(&mut c, &mut t, true, true, 4);
        assert!(
            reads >= 3,
            "expected choice plus two complete settings reads, got {reads}"
        );
        assert!(c.ready() == Some(WATCH));
        assert!(c.confirm(t, observed(t, true, 1)).unwrap().is_none());
        assert!(c.grant.is_some());
        assert!(!c.resumable(t));
        (c, t)
    }

    fn offered(&self) -> (Controller, u64, nm::Intent) {
        let (mut c, mut t) = self.watched();
        t += 90 * SECOND;
        lost(&mut c, t);
        restore(&mut c, t + 1);
        t += 2;
        c.automatic(UP, t, Mode::Up, observed(t, false, 2)).unwrap();
        assert!(!c.resumable(t));
        let reads = self.survey(&mut c, &mut t, false, false, 4);
        assert!(reads >= 3);
        assert!(c.ready() == Some(UP));
        let intent = c.confirm(t, observed(t, false, 2)).unwrap().unwrap();
        assert!(intent.operation() == UP);
        (c, t, intent)
    }

    fn owner_reply(&self, c: &Controller) -> Message {
        let limit = Instant::now() + Duration::from_secs(5);
        self.mm.channel().flush();
        loop {
            assert!(Instant::now() < limit);
            self.mm
                .channel()
                .read_write(Some(Duration::from_millis(2)))
                .unwrap();
            while let Some(m) = self.mm.channel().pop_message() {
                if c.awaiting(&m) {
                    assert_eq!(m.sender().as_deref(), Some("org.freedesktop.DBus"));
                    return m;
                }
            }
        }
    }

    fn no_write(&self) {
        self.mm.channel().flush();
        assert!(same_nm(&self.mm, &self.peer.unique_name()));
        self.peer
            .channel()
            .read_write(Some(Duration::ZERO))
            .unwrap();
        while let Some(m) = self.peer.channel().pop_message() {
            assert_ne!(m.msg_type(), MessageType::MethodCall);
        }
    }
}

#[test]
fn two_stable_surveys_propose_one_up_and_never_treat_submission_as_connected() {
    let bus = Bus::new();
    let (mut c, t, intent) = bus.offered();
    assert!(c.confirm(t + 1, observed(t + 1, false, 2)).is_err());
    assert!(!c.resumable(t + 1));
    assert!(c
        .published
        .is_some_and(|v| !v.config.connected() && v.state == 8));
    drop(intent);
    c.foreground();
    assert!(c.uncertain().is_none());
    assert!(c
        .automatic(UP, t + 2, Mode::Up, observed(t + 2, false, 2))
        .is_err());
    bus.no_write();
}

#[test]
fn active_again_or_changed_profile_never_permits_an_activation_or_disconnect() {
    let bus = Bus::new();
    for (active, version) in [(true, 4), (false, 5)] {
        let (mut c, mut t) = bus.watched();
        t += 1;
        lost(&mut c, t);
        restore(&mut c, t + 1);
        t += 2;
        c.automatic(UP, t, Mode::Up, observed(t, false, 2)).unwrap();
        bus.survey(&mut c, &mut t, false, active, version);
        assert!(c.pending().is_none() && c.ready().is_none() && !c.resumable(t));
        bus.no_write();
    }
}

#[test]
fn name_replacement_after_owner_query_before_delivery_rejects_even_a_valid_old_reply() {
    let bus = Bus::new();
    let (mut c, mut t, intent) = bus.offered();
    t += 1;
    c.apply(
        &bus.mm,
        &bus.mm.unique_name(),
        t,
        observed(t, false, 2),
        intent,
    )
    .unwrap();
    let first = bus.owner_reply(&c);
    assert_eq!(
        first.read1::<String>().unwrap(),
        bus.mm.unique_name().to_string()
    );
    t += 1;
    c.dispatch(&bus.mm, t, &first).unwrap();
    // Read a genuine answer, but never pass this second answer to the
    // issuing state machine. It would be the send boundary.
    let answer = bus.owner_reply(&c);
    let held = answer.duplicate().unwrap();
    assert!(c.awaiting(&held));
    assert!(c.apply_owner(&bus.mm, UP));
    assert_eq!(
        held.read1::<String>().unwrap(),
        bus.peer.unique_name().to_string()
    );
    let replacement = Connection::new_address(&bus.address).unwrap();
    bus.peer.release_name(nm::NM).unwrap();
    replacement
        .request_name(nm::NM, false, false, true)
        .unwrap();
    assert!(!c.apply_owner(&bus.mm, UP));
    c.foreground();
    assert!(matches!(c.take_update(),Some(u) if u.op==UP && u.outcome==Outcome::Rejected));
    assert!(c.uncertain().is_none() && !c.resumable(t));
    assert!(same_nm(&bus.mm, &replacement.unique_name()));
    bus.peer.channel().read_write(Some(Duration::ZERO)).unwrap();
    while let Some(m) = bus.peer.channel().pop_message() {
        assert_ne!(m.msg_type(), MessageType::MethodCall);
    }
}

#[test]
fn loss_requires_strict_pdn_failure_and_a_fixed_window_from_that_event() {
    let bus = Bus::new();
    for variant in 0..15 {
        let (mut c, t) = bus.watched();
        let mut sample = files(t + 1, false);
        let mut event = Update {
            primary_down: true,
            ..Default::default()
        };
        match variant {
            0 => sample.status.pdn = Some(5), // missing alias only
            1 => sample.status.pdn = None,
            2 => sample.session = files(t, true).session, // stale alias
            3 => sample.lane.as_mut().unwrap().switches += 1,
            4 => sample.lane.as_mut().unwrap().want = 1,
            5 => sample.status.registered = Some(0),
            6 => sample.status.state = Some(6),
            7 => event.forget_primary = true,
            8 => event.settings_changed = true,
            9 => event.wwan_enabled = Some(false),
            10..=13 => sample.status.pdn = Some(variant - 9),
            _ => sample.status.pdn = Some(u64::MAX),
        }
        c.local_event(&event, Some(sample));
        c.publication(views(false)[0]).unwrap();
        assert!(
            c.grant.is_none() && c.r1.loss.is_none() && !c.resumable(t + 2),
            "{variant}"
        );
        assert!(c
            .automatic(UP, t + 2, Mode::Up, observed(t + 2, false, 2))
            .is_err());
    }
    let (mut c, t) = bus.watched();
    let when = t + 90 * SECOND;
    lost(&mut c, when);
    restore(&mut c, when + 1);
    assert!(c.resumable(when + LOST_WINDOW - 1));
    assert!(!c.resumable(when + LOST_WINDOW));
    c.lost(Some(files(when + LOST_WINDOW, false)));
    assert!(!c.resumable(when + LOST_WINDOW + 1));
    bus.no_write();
}

#[test]
fn user_off_and_slot_replacement_revoke_all_intermediate_stages() {
    let bus = Bus::new();
    for slot_change in [false, true] {
        // Inspect, choosing, second read queued, reading, watched, lost,
        // new survey, ready, offered and applying before the actual send.
        for stage in 0..10 {
            let (mut c, mut t) = if stage < 4 {
                (start(), NOW)
            } else {
                bus.watched()
            };
            if stage == 1 {
                c.step(&bus.mm, &bus.mm.unique_name(), t + 1).unwrap();
            } else if (2..4).contains(&stage) {
                // No I/O is needed to exercise cancellation between phases.
                c.flight.as_mut().unwrap().stage = if stage == 2 {
                    Stage::Queue
                } else {
                    Stage::Reading
                };
            } else if stage >= 5 {
                t += 1;
                lost(&mut c, t);
                if stage >= 6 {
                    restore(&mut c, t + 1);
                    t += 2;
                    c.automatic(UP, t, Mode::Up, observed(t, false, 2)).unwrap();
                }
                if stage >= 7 {
                    bus.survey(&mut c, &mut t, false, false, 4);
                    assert!(c.ready() == Some(UP));
                    if stage >= 8 {
                        let proposed = c.confirm(t, observed(t, false, 2)).unwrap().unwrap();
                        if stage == 9 {
                            t += 1;
                            c.apply(
                                &bus.mm,
                                &bus.mm.unique_name(),
                                t,
                                observed(t, false, 2),
                                proposed,
                            )
                            .unwrap();
                        }
                    }
                }
            }
            let mut changed = files(t + 2, stage != 5);
            if slot_change {
                changed.explicit = Some(Slot::Two);
                changed.selected = Some(Slot::Two);
            } else {
                changed.mobile_enabled = false;
            }
            assert!(!primary(changed, stage != 5));
            let prior = files(t, stage != 5);
            assert!(!same_files(prior, changed));
            c.local_event(&Update::default(), Some(changed));
            assert!(c.pending().is_none() && c.grant.is_none() && c.saved.is_none());
            assert!(c.r1.seal.is_none() && !c.resumable(t + 3));
            assert!(c.uncertain().is_none(), "{slot_change} {stage}");
            if stage == 9 {
                assert!(
                    matches!(c.take_update(),Some(u) if u.outcome==Outcome::Rejected && u.op==UP)
                );
            }
            assert!(c
                .automatic(UP, t + 3, Mode::Up, observed(t + 3, false, 2))
                .is_err());
            bus.no_write();
        }
    }
}

#[test]
fn foreign_scope_apn_or_home_cannot_borrow_a_previous_observation() {
    let flow = start().r1;
    let current = flow.seal.unwrap();
    assert!(flow.accepts(current));
    for variant in 0..6 {
        let mut changed = current;
        match variant {
            0 => changed.scope.run_ns += 1,
            1 => changed.scope.bindings[0].as_mut().unwrap().generation += 1,
            2 => changed.scope.bindings[1].as_mut().unwrap().generation += 1,
            3 => changed.scope.cards[0] = Some(Witness::Primary(8)),
            4 => changed.home = Home::new("00102").unwrap(),
            _ => changed.template += 1,
        }
        assert!(!flow.accepts(changed));
    }
    let mut stale = files(NOW + 1, true);
    stale.session = Some(files::Session::parse("test 2001:db8::2 v4=192.0.2.2").unwrap());
    assert!(!same_files(files(NOW, true), stale));
    let mut c = start();
    assert!(c
        .flight
        .as_mut()
        .unwrap()
        .recheck_files(stale, NOW)
        .is_err());
    c.interrupt(PEER);
    assert!(c.pending().is_none() && c.r1.seal.is_none());
    assert_eq!(c.bind(PEER), Err(Error::Stale));
}

#[test]
fn idle_matching_template_and_revision_required_on_both_readbacks() {
    use crate::transport::Template;
    let read = |revision: u32, pending: u8, reopen: u8| {
        Template::parse(B,SECOND,
        format!("type=0x06 apn=example.test auth=0x00 user_len=0 pass_len=0 pending={pending} set={revision} reopen={reopen}\n").as_bytes())
    };
    let selected = net::Apn::new(6, "example.test", "", "").unwrap();
    let other = net::Apn::new(6, "changed.test", "", "").unwrap();
    for (pending, reopen) in [(0, 1), (1, 0), (1, 1)] {
        assert!(read(2, pending, reopen).is_err());
    }
    let first = read(2, 0, 0).unwrap();
    assert!(first.confirm(read(3, 0, 0).unwrap()).is_err());
    let pair = read(2, 0, 0)
        .unwrap()
        .confirm(read(2, 0, 0).unwrap())
        .unwrap();
    assert!(pair.control.matches_apn(&selected));
    assert!(!pair.control.matches_apn(&other));
}

#[test]
fn simulated_ack_does_not_publish_success_and_unknown_survives_cancellation() {
    let bus = Bus::new();
    for outcome in [Outcome::Confirmed, Outcome::Rejected, Outcome::Unknown] {
        let (mut c, t, _intent) = bus.offered();
        // Inject a decoded result at the policy boundary, never send a
        // synthetic activation. Only the normal bearer can publish success.
        c.flight.as_mut().unwrap().stage = Stage::Applying;
        c.complete(nm::Completion::Applied { op: UP, outcome })
            .unwrap();
        let u = c.take_update().unwrap();
        assert!(u.op == UP && u.outcome == outcome && u.poll_after_ns.is_none());
        assert!(c
            .published
            .is_some_and(|v| !v.config.connected() && v.state == 8));
        c.foreground();
        assert!(c.uncertain() == (outcome == Outcome::Unknown).then_some(UP));
        let later = Operation {
            serial: UP.serial + 1,
            ..UP
        };
        assert!(c
            .automatic(later, t + 1, Mode::Up, observed(t + 1, false, 2))
            .is_err());
        if outcome == Outcome::Unknown {
            c.interrupt(PEER);
            assert!(c.uncertain() == Some(UP));
        }
        bus.no_write();
    }
}

fn data_cut(now: u64, pdn: bool) -> a22x_data_service::Snapshot {
    use a22x_data_service as data;
    let f = files(now, pdn);
    data::Snapshot {
        files: data::Files {
            lane: f.lane,
            selected: f.selected,
            explicit: f.explicit,
            stand_in: f.stand_in,
            owner: f.owner,
            radio_on: f.radio_on,
            mobile_enabled: f.mobile_enabled,
            session: f.session,
            dns64: f.dns64,
            status: f.status,
            monotonic_ms: f.monotonic_ms,
            now_ns: f.now_ns,
        },
        lines: [B, PEER].map(|binding| {
            if binding == PEER && !paired() {
                return None;
            }
            let mut l = data::Line::new(binding);
            l.ready = true;
            l.present = true;
            l.visible = true;
            l.state = 8;
            l.unlock_required = 1;
            l.profile = net::ProfileWork::Resolved(binding);
            l.registration = Some(bearer::Registration {
                binding,
                packet: 2,
                advertised: 1,
            });
            l.modem.device_id = net::DEVICE_IDS[binding.slot as usize].into();
            Some(l)
        }),
    }
}

#[test]
fn genuine_bearer_withdrawal_then_independent_session_yields_only_a_directed_intent() {
    withdrawn_and_resumed();
}

/// SIM1 without a second card: every step of the watch, of the loss and of
/// the one activation is the same.
#[test]
fn the_only_card_gets_its_connection_back_in_the_same_way() {
    ALONE.set(true);
    withdrawn_and_resumed();
}

fn withdrawn_and_resumed() {
    use a22x_data_service::{Effect, Service};
    let bus = Bus::new();
    let mut service = Service::default();
    let _ = service.bind(B).unwrap();
    if paired() {
        let _ = service.bind(PEER).unwrap();
    }
    let mut t = NOW - SECOND;
    let u = service.observe(B, t, data_cut(t, true)).unwrap();
    assert!(u.effects.is_empty() && !u.primary_down);
    let u = service
        .prepare(
            B,
            2,
            t,
            bearer::Request::SimpleConnect(bearer::Options {
                family: Some(bearer::Family::Dual),
                ..Default::default()
            }),
            &bus.peer.unique_name(),
        )
        .unwrap();
    assert!(u.effects.is_empty() && !service.recovery_idle(B, true));
    let limit = Instant::now() + Duration::from_secs(8);
    let mut setup = false;
    loop {
        assert!(Instant::now() < limit);
        t += 1;
        let mut u = service.step(&bus.mm, &bus.mm.unique_name(), t).unwrap();
        if u.effects.is_empty() && service.reply_serial().is_some() {
            bus.mm.channel().flush();
            bus.peer.channel().read_write(Some(Duration::ZERO)).unwrap();
            while let Some(m) = bus.peer.channel().pop_message() {
                if m.msg_type() == MessageType::MethodCall {
                    bus.peer.send(Bus::read(&m, true, 4)).unwrap();
                    bus.peer.channel().flush();
                }
            }
            if let Some(m) = bus
                .mm
                .channel()
                .blocking_pop_message(Duration::from_millis(1))
                .unwrap()
            {
                u = service.dispatch(&bus.mm, t, &m).unwrap();
            }
        }
        if let Some(effect) = u.effects.pop() {
            let Effect::Setup(s) = effect else {
                panic!("unexpected data effect")
            };
            assert!(!setup && u.effects.is_empty() && s.op.binding == B);
            setup = true;
            t += 1;
            // Typed receipt only. Never hand a Setup to link-io.
            let result = service
                .complete(s.op, t, Outcome::Confirmed, data_cut(t, true))
                .unwrap();
            assert!(
                result.effects.is_empty()
                    && result.replies.len() == 1
                    && result.replies[0].result.is_ok()
            );
        } else if setup && service.recovery_idle(B, true) {
            break;
        } else {
            assert!(u.replies.is_empty());
        }
    }
    assert_eq!(service.primary_state(), 11);
    assert!(service.bearer().config(B.slot) == views(true)[0].unwrap().config);
    let (mut c, mut t) = bus.watched();
    t += SECOND;
    let removal = service.observe(B, t, data_cut(t, false)).unwrap();
    assert!(removal.primary_down && !removal.forget_primary && removal.effects.is_empty());
    assert!(service.recovery_idle(B, false));
    assert_eq!(service.primary_state(), 8);
    c.local_event(&removal, Some(files(t, false)));
    c.publication(views(false)[0]).unwrap();
    assert!(c.r1.loss.is_some() && !c.resumable(t));
    t += SECOND;
    let fresh = service.observe(B, t, data_cut(t, true)).unwrap();
    c.local_event(&fresh, Some(files(t, true)));
    assert!(service.recovery_idle(B, true) && !service.bearer().connected(B.slot));
    assert!(c.resumable(t));
    t += 1;
    c.automatic(UP, t, Mode::Up, observed(t, false, 2)).unwrap();
    assert!(bus.survey(&mut c, &mut t, false, false, 4) >= 3);
    let proposed = c.confirm(t, observed(t, false, 2)).unwrap().unwrap();
    assert!(proposed.operation() == UP && !service.bearer().connected(B.slot));
    c.foreground();
    bus.no_write();
}

#[test]
fn loss_is_only_identity_until_a_new_session_and_never_tolerates_reverse_drift() {
    let bus = Bus::new();
    for fail_after in 1..=6 {
        let (mut c, t) = bus.watched();
        let t = t + SECOND;
        lost(&mut c, t);
        for step in 1..=5 {
            let now = t + step * SECOND;
            let mut next = files(now, step == 5);
            next.status.pdn = Some(step);
            c.local_event(&Update::default(), Some(next));
            assert!(c.grant.is_none() && c.pending().is_none() && c.r1.loss.is_some());
            assert_eq!(c.resumable(now), step == 5);
            if step == fail_after {
                let mut reverse = files(now + 1, false);
                reverse.status.pdn = Some(step - 1);
                c.local_event(&Update::default(), Some(reverse));
                assert!(c.r1.loss.is_none() && !c.resumable(now + 1));
                c.local_event(&Update::default(), Some(files(now + 2, true)));
                assert!(!c.resumable(now + 2));
                break;
            }
        }
        if fail_after == 6 {
            assert!(c.resumable(t + 5 * SECOND));
            assert!(!c.r1.valid(t + 60 * SECOND));
            assert!(!c.resumable(t + 60 * SECOND));
        }
        bus.no_write();
    }
}
