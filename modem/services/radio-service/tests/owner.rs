// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_radio_service::{
    events::{Mode, Pending, Probe},
    *,
};
use std::fs::{self, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

const AUTH: Authority = Authority {
    epoch: 5,
    owns_name: true,
    authorized: true,
    journal_clear: true,
};
const LINE: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const OBS: Observation = Observation {
    boot_ns: 31_000_000_000,
    monotonic_ns: 30_000_000_000,
    idle: true,
    blocked: false,
};

fn setup() -> (Service, PathBuf) {
    static ID: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "radio-turn-{}-{}",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
    let mut service = Service::open(File::open(&path).unwrap(), AUTH.epoch).unwrap();
    service.bind(AUTH, LINE).unwrap();
    let _ = service.sample(AUTH, LINE, OBS).unwrap();
    (service, path)
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Event(u64, bool);

struct TilePort {
    marker: PathBuf,
    event: Option<Event>,
    lose_during_forget: bool,
    log: Vec<(&'static str, bool)>,
}
impl TilePort {
    fn record(&mut self, step: &'static str) {
        self.log.push((step, self.marker.try_exists().unwrap()));
    }
}
impl Tile for TilePort {
    type Event = Event;
    fn current(&self, owner: Binding, serial: u64) -> Option<Event> {
        assert_eq!(owner, LINE);
        assert!(serial > 0);
        self.event
    }
    fn enabled(event: &Event) -> bool {
        event.1
    }
    fn forget_recovery(&mut self) {
        self.record("forget");
        if self.lose_during_forget {
            self.event = None;
        }
    }
    fn cancel_prepare(&mut self) {
        self.record("cancel");
    }
    fn disconnect(&mut self) {
        self.record("disconnect");
    }
    fn radio(&mut self) {
        self.record("radio");
    }
    fn poll(&mut self) {
        self.record("poll");
    }
}

pub fn tile_trace() {
    let (mut service, path) = setup();
    let off = Event(2, false);
    let mut tile = TilePort {
        marker: path.join("a22x-data-off"),
        event: Some(off),
        lose_during_forget: false,
        log: vec![],
    };
    let stale = Event(1, false);
    assert_eq!(
        service.enable(AUTH, LINE, 1, OBS, &stale, &mut tile),
        Err(Error::Stale)
    );
    assert_eq!(
        service.enable(
            Authority {
                journal_clear: false,
                ..AUTH
            },
            LINE,
            2,
            OBS,
            &off,
            &mut tile
        ),
        Err(Error::Uncertain)
    );
    assert!(tile.log.is_empty());
    let disable = service.enable(AUTH, LINE, 3, OBS, &off, &mut tile).unwrap();
    assert_eq!(
        tile.log,
        [
            ("forget", false),
            ("cancel", true),
            ("disconnect", true),
            ("radio", true),
            ("poll", true)
        ]
    );
    assert!(
        !disable.forget_data_recovery
            && !disable.cancel_data_prepare
            && !disable.disconnect_data
            && !disable.rescan
    );
    assert!(disable.snapshot.unwrap().data_off);
    assert_eq!(disable.snapshot.unwrap().radio, Power::On);
    let noop = service.enable(AUTH, LINE, 4, OBS, &off, &mut tile).unwrap();
    assert_eq!(noop.action, Action::None);
    assert_eq!(tile.log.len(), 5);
    let flight = Request::Flight {
        ims: Ims::Running,
        automatic_second: true,
    };
    assert_eq!(
        service.prepare(AUTH, LINE, 5, OBS, flight).unwrap().action,
        Action::None
    );
    let on = Event(3, true);
    tile.event = Some(on);
    let enable = service.enable(AUTH, LINE, 6, OBS, &on, &mut tile).unwrap();
    assert!(!enable.snapshot.unwrap().data_off);
    assert_eq!(
        &tile.log[5..],
        [("forget", true), ("radio", false), ("poll", false)]
    );
    tile.event = Some(off);
    tile.lose_during_forget = true;
    assert_eq!(
        service.enable(AUTH, LINE, 7, OBS, &off, &mut tile),
        Err(Error::Stale)
    );
    assert_eq!(&tile.log[8..], [("forget", false)]);
    assert!(!tile.marker.try_exists().unwrap());
}

pub fn timer_trace() {
    let mut absent = Callbacks::default();
    absent.radio_deadline();
    absent.radio_fault();
    assert!(!absent.faulted() && !absent.timer_armed());
    assert!(!absent.scan(Notification::Tick(Pending::default()), |_| panic!()));
    let mut reader = Callbacks::new(true);
    let opened = Probe::Opened {
        token: b"v1\n",
        installed: true,
    };
    let idle = Pending::default();
    let busy = Pending {
        cs_action: true,
        ..idle
    };
    assert!(reader.scan(Notification::Poll(opened), |_| idle));
    assert!(!reader.scan(Notification::Tick(idle), |_| panic!()));
    assert!(!reader.timer_armed());
    reader.radio_deadline();
    reader.radio_deadline();
    assert!(reader.timer_armed());
    assert!(reader.scan(Notification::Tick(busy), |_| idle));
    assert!(!reader.timer_armed());
    reader.radio_fault();
    assert!(reader.faulted());
    assert!(reader.scan(Notification::Poll(Probe::Current), |history| {
        history.radio_deadline();
        idle
    }));
    assert!(!reader.faulted() && reader.timer_armed());
    let ready = Notification::Ready {
        readable: true,
        fault: false,
        token: b"v1\n",
    };
    assert!(!reader.scan(ready, |history| {
        history.radio_fault();
        history.radio_deadline();
        busy
    }));
    assert!(reader.faulted() && reader.timer_armed());
    assert_eq!(reader.mode(), Some(Mode::Polling));
    assert!(reader.scan(Notification::Tick(idle), |_| idle));
    assert!(!reader.faulted() && reader.timer_armed());
    reader.stop();
    reader.radio_deadline();
    assert!(!reader.timer_armed());
    assert_eq!(reader.mode(), Some(Mode::Stopped));
}

pub fn handoff_trace() {
    for case in 0..6 {
        let (mut service, path) = setup();
        let decision = service
            .prepare(AUTH, LINE, 1, OBS, Request::Inserted)
            .unwrap();
        let Action::Switch(attempt) = decision.action else {
            panic!()
        };
        let mut fresh = OBS;
        let mut auth = AUTH;
        match case {
            0 => fresh.boot_ns += flight::SLEEP_NS,
            1 => fresh.blocked = true,
            2 => fresh.idle = false,
            3 => fs::write(path.join("a22x-data-off"), []).unwrap(),
            4 => auth.journal_clear = false,
            _ => {}
        }
        let result = service.check_handoff(auth, attempt, fresh);
        assert_eq!(result.is_ok(), case == 5);
        assert_eq!(
            service.check_handoff(AUTH, attempt, fresh),
            Err(Error::Stale)
        );
        let done = service
            .complete(AUTH, attempt, fresh, Outcome::Unknown, 0)
            .unwrap();
        assert!(done.uncertain.is_some());
        assert_eq!(
            service.prepare(AUTH, LINE, 2, fresh, Request::Inserted),
            Err(Error::Uncertain)
        );
        assert_eq!(
            service.complete(AUTH, attempt, fresh, Outcome::Confirmed, 0),
            Err(Error::Uncertain)
        );
    }
}

#[test]
fn data_changes_match_d18_order_only_for_the_exact_event() {
    tile_trace();
}
#[test]
fn optional_deadline_and_fault_are_bound_to_one_history_scan() {
    timer_trace();
}
#[test]
fn single_handoff_requires_a_current_matching_observation() {
    handoff_trace();
}
