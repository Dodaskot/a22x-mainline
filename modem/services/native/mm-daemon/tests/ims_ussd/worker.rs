//! Script the worker process and radio observations only. Controller::step,
//! Live consumers, MM admission, all private receipt checks and the client's
//! command / feedback codecs are compiled from the original Rust sources.
use super::{clocks, hex, ims_adapter, ims_pump, ims_ussd, mark, note, Backend, Work};
use crate::support::{A, EPOCH};
use actual_runtime as rt;
use rt::{client, Binding, Error, Slot};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
type Result<T> = std::result::Result<T, Error>;
thread_local! {
    static INPUT: RefCell<Option<String>> = const { RefCell::new(None) };
    pub(super) static WRITE: Cell<Write> = const {Cell::new(Write::Normal)};
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Write {
    Normal,
    Deny,
    Short,
}

pub struct Runtime {
    idle: rt::Runtime,
    client: Option<client::State>,
    publication: Option<rt::Notice>,
    last: u64,
    pipe: u64,
    mm: BTreeMap<u64, u64>,
    doubt: Option<rt::Doubt>,
}
impl std::ops::Deref for Runtime {
    type Target = rt::Runtime;
    fn deref(&self) -> &Self::Target {
        &self.idle
    }
}
impl std::ops::DerefMut for Runtime {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.idle
    }
}
impl Runtime {
    pub fn with_serial(last: u64) -> Self {
        Self {
            idle: rt::Runtime::with_serial(last),
            client: None,
            publication: None,
            last,
            pipe: 200,
            mm: BTreeMap::new(),
            doubt: None,
        }
    }
    pub fn binding(&self, slot: Slot) -> Option<Binding> {
        (slot == A.slot && self.client.is_some()).then_some(A)
    }
    pub fn ready(&self, b: Binding) -> bool {
        b == A && self.client.as_ref().is_some_and(|c| c.ready())
    }
    pub fn registered(&self, b: Binding) -> bool {
        b == A && self.client.as_ref().is_some_and(|c| c.registered())
    }
    pub fn usable(&self, b: Binding) -> bool {
        self.registered(b) && self.ready(b)
    }
    pub fn epoch(&self, b: Binding) -> Option<u64> {
        self.registered(b).then_some(EPOCH)
    }
    pub fn drained(&self, b: Binding) -> bool {
        self.binding(b.slot) != Some(b)
    }
    pub fn uncertain(&self, s: Slot) -> Option<rt::Doubt> {
        self.doubt.filter(|d| d.key.binding.slot == s)
    }
    pub fn uncertain_all(&self, s: Slot) -> impl Iterator<Item = rt::Doubt> {
        self.uncertain(s).into_iter()
    }
    pub fn attach(
        &mut self,
        b: Binding,
        serial: u64,
        fixture: rt::Config,
        admit: impl FnOnce(rt::Attempt) -> Result<()>,
    ) -> Result<()> {
        // Only a directory handle from this test is admissible. It cannot be
        // executed and is never passed to a runtime or worker process.
        assert!(fixture.worker.metadata().unwrap().is_dir());
        assert_eq!(b, A);
        assert!(serial > self.last && self.client.is_none());
        admit(rt::Attempt {
            binding: b,
            serial,
            kind: rt::Kind::Attach,
        })?;
        self.last = serial;
        use client::{Grant, Kind, Observation, ResultOf, Ticket};
        let mut c = client::State::new(A, 0).unwrap();
        let registered = ResultOf::Granted(Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        });
        c.action(A, 0, "1 7 ready 1").unwrap();
        c.action(
            A,
            0,
            "1 7 exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -",
        )
        .unwrap();
        for (serial, kind, result) in [
            (1, Kind::Initial, registered),
            (2, Kind::Confirm, ResultOf::Confirmed),
        ] {
            if serial == 2 {
                c.action(A, 0, "1 7 subscribe 1").unwrap();
                c.action(A, 0, "1 7 confirm 2 8000000000").unwrap();
            }
            c.observe(
                A,
                serial,
                0,
                Observation::Complete {
                    ticket: Ticket {
                        owner: A,
                        serial,
                        kind,
                    },
                    result,
                },
                |line| Ok(line.len()),
            )
            .unwrap();
        }
        c.action(A, 0, "1 7 registered 1").unwrap();
        let registered = c.legacy(A, 0, "registered")?.ok_or(Error::WrongState)?;
        assert!(matches!(registered.kind, rt::EventKind::Registered));
        assert!(registered.binding == A);
        assert_eq!(registered.serial, Some(2));
        // Confirmation used the synthetic pipe, before any MM request.
        // As in ims-service, only an attributed request gets an MM serial.
        let serial = registered.serial.and_then(|n| self.mm.get(&n).copied());
        assert!(serial.is_none());
        self.publication = Some(rt::Notice {
            binding: registered.binding,
            serial,
            operation: None,
            kind: rt::NoticeKind::Publish(registered.kind),
        });
        assert!(c.registered());
        self.client = Some(c);
        Ok(())
    }
    pub fn submit(
        &mut self,
        b: Binding,
        serial: u64,
        cmd: rt::Command<'_>,
        admit: impl FnOnce(rt::Attempt) -> Result<()>,
    ) -> Result<rt::Receipt> {
        assert!(matches!(cmd, rt::Command::Ussi(_)));
        assert!(self.usable(b) && serial > self.last && self.doubt.is_none());
        admit(rt::Attempt {
            binding: b,
            serial,
            kind: rt::Kind::Ussi,
        })?;
        note(format!("admit:{serial}"));
        self.last = serial;
        let mode = WRITE.replace(Write::Normal);
        if mode == Write::Deny {
            return Err(Error::WrongState);
        }
        self.pipe += 1;
        let delivery =
            self.client
                .as_mut()
                .unwrap()
                .send(b, self.pipe, clocks()?.boot_ns, cmd, |bytes| {
                    let line = bytes.strip_suffix(b"\n").unwrap();
                    mark(format!("ims:{}", hex(line)));
                    Ok(bytes.len() - usize::from(mode == Write::Short))
                })?;
        let key = rt::Key {
            binding: b,
            serial: self.pipe,
        };
        if delivery == rt::Delivery::Written {
            assert!(self.mm.insert(self.pipe, serial).is_none());
        } else {
            self.doubt = Some(rt::Doubt {
                key,
                space: rt::Space::Pipe,
                serial: Some(serial),
            });
        }
        note(format!("local:{serial}:{}:{delivery:?}", self.pipe));
        Ok(rt::Receipt {
            key,
            serial: Some(serial),
            delivery,
        })
    }
    pub fn step(&mut self, _: &mut impl rt::Ports) -> Result<Vec<rt::Notice>> {
        if let Some(notice) = self.publication.take() {
            assert!(INPUT.take().is_none());
            return Ok(vec![notice]);
        }
        let Some(line) = INPUT.take() else {
            return Ok(Vec::new());
        };
        let Some(e) = self
            .client
            .as_mut()
            .unwrap()
            .legacy(A, clocks()?.boot_ns, &line)?
        else {
            return Ok(Vec::new());
        };
        let rt::EventKind::Ussi(value) = e.kind else {
            panic!("unexpected event family")
        };
        let serial = e.serial.map(|p| self.mm[&p]);
        note(format!("feedback:{:?}:{serial:?}", e.serial));
        Ok(vec![rt::Notice {
            binding: e.binding,
            serial,
            operation: None,
            kind: rt::NoticeKind::Ussi(value),
        }])
    }
}
pub(super) fn setup(w: &mut Work, b: &mut Backend) -> Result<()> {
    assert_eq!(
        w.ims_update(
            b,
            A,
            rt::Demand {
                selected: true,
                switch_on: true,
                sim_ready: true,
                sim2_ready: true,
                ..Default::default()
            }
        )?,
        rt::Decision::Start
    );
    let inert = std::fs::File::open(env!("CARGO_MANIFEST_DIR")).unwrap();
    let cfg = rt::Config {
        worker: inert.try_clone().unwrap(),
        marker_dir: inert,
        digest: [0; 32],
        wake: false,
    };
    let epoch = w.next_serial()?;
    use ims_pump::Journal as _;
    let marker = w.io()?.reserve(A, epoch, 0)?;
    let attach = rt::Attempt {
        binding: A,
        serial: epoch,
        kind: rt::Kind::Attach,
    };
    w.ims_journal.expect(attach, marker)?;
    w.ims.attach(A, epoch, cfg, |a| w.ims_journal.admit(a))?;
    w.ims_journal.finish(attach, Ok(None));
    assert!(w.ims_journal.idle());
    w.io()?.settle(marker)?;
    // The active registration is visible to the client before USSI.
    // Exercise the common event path so the MM publication and the
    // worker's own registration epoch are independently established.
    let update = w.ims.step(&mut ())?;
    assert!(update.completed.is_empty());
    let [published] = update.events.as_slice() else {
        panic!("one registration publication expected");
    };
    assert_eq!(published.route, ims_adapter::Route::Voice);
    assert_eq!(published.registration_epoch, Some(EPOCH));
    assert!(published.notice.binding == A && published.worker_epoch == epoch);
    w.ims_ussd_sample(
        b,
        ims_ussd::Requirements {
            owner: A,
            worker_epoch: epoch,
            registration_epoch: EPOCH,
            observed_ns: clocks()?.boot_ns,
            valid_until_ns: 600_000_000_000,
            enabled: true,
            stopping: false,
            pending_end: false,
            connected: true,
            switching: false,
            act: Some(33),
        },
    )?;
    event(w, b, "ready 0000000000000001 online")
}
pub(super) fn event(w: &mut Work, b: &mut Backend, detail: &str) -> Result<()> {
    use ims_pump::Consumers;
    assert!(INPUT.replace(Some(format!("ussi {detail}"))).is_none());
    let update = w.ims.step(&mut ())?;
    assert!(update.completed.is_empty());
    let mut live = ims_pump::Live;
    for event in update.events {
        assert_eq!(event.route, ims_adapter::Route::Ussi);
        live.ussd_event(w, b, &event)?;
    }
    live.ussd_refresh(w, b, A)
}
