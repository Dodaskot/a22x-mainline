use a22x_radio_service::*;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub const AUTH: Authority = Authority {
    epoch: 11,
    owns_name: true,
    authorized: true,
    journal_clear: true,
};
pub const A: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
pub const B: Binding = Binding {
    slot: Slot::Two,
    generation: 1,
};
pub const A2: Binding = Binding { generation: 2, ..A };
pub const B2: Binding = Binding { generation: 2, ..B };
pub const SECOND: u64 = 1_000_000_000;
pub const NOW: u64 = 30 * SECOND;
pub const INITIAL: Observation = Observation {
    boot_ns: NOW,
    monotonic_ns: NOW - SECOND,
    blocked: false,
    idle: true,
};
pub const BLOCK: Observation = Observation {
    blocked: true,
    ..INITIAL
};
pub const FLIGHT: Request = Request::Flight {
    ims: Ims::Down,
    automatic_second: true,
};
pub const FOLLOW: Request = Request::Follow {
    edge: 10,
    owns_name: true,
    port_ready: true,
};

pub fn later(obs: Observation, delta: u64) -> Observation {
    Observation {
        boot_ns: obs.boot_ns + delta,
        monotonic_ns: obs.monotonic_ns + delta,
        ..obs
    }
}

pub struct Stage(pub PathBuf);

impl Stage {
    pub fn new() -> (Self, Service) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("radio-service-test-{}-{id}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let service = Service::open(File::open(&dir).unwrap(), AUTH.epoch).unwrap();
        (Self(dir), service)
    }

    pub fn bound() -> (Self, Service) {
        let (stage, mut service) = Self::new();
        for owner in [A, B] {
            service.bind(AUTH, owner).unwrap();
            let view = service
                .sample(AUTH, owner, INITIAL)
                .unwrap()
                .snapshot
                .unwrap();
            assert!(!view.data_off);
            assert_eq!(view.radio, Power::On);
        }
        (stage, service)
    }

    pub fn pending() -> (Self, Service, Attempt) {
        let (stage, mut service) = Self::bound();
        let data = service.set_data(AUTH, A, 1, BLOCK, false).unwrap();
        assert_eq!(
            data.action,
            Action::DataChanged {
                scope: A.into(),
                serial: 1,
                change: DataChange::Disable
            }
        );
        assert!(data.cancel_data_prepare && data.disconnect_data && data.forget_data_recovery);
        assert!(stage.0.join("a22x-data-off").is_file());
        assert!(!stage.0.join("a22x-radio-off").exists());
        let attempt = switch(service.prepare(AUTH, A, 10, BLOCK, FLIGHT).unwrap());
        assert_eq!(
            attempt,
            Attempt {
                epoch: AUTH.epoch,
                owner: A,
                serial: 10,
                power: Power::Off,
                reason: Reason::Flight
            }
        );
        (stage, service, attempt)
    }
}

pub fn switch(effects: Effects) -> Attempt {
    let Action::Switch(attempt) = effects.action else {
        panic!("expected a power decision, got {effects:?}")
    };
    attempt
}

impl Drop for Stage {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
