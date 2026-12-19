use a22x_inbox_service::Clock;
use a22x_mm_notification::*;
use a22x_mms_service::{self as mms, Registration};
use a22x_telephony::{
    backend::{Direction, SmsState, State},
    subscription::{Line, LineState},
};
use std::fs::{self, DirBuilder, File, OpenOptions, Permissions};
use std::num::NonZeroU32;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[path = "fixtures/broadcast.rs"]
mod broadcast;
#[path = "fixtures/messages.rs"]
mod messages;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 12,
};
const NEXT: Binding = Binding {
    slot: Slot::One,
    generation: 9,
};
const NOW: u64 = 45_000_000_000;
const SMS: &str = "0201000000110000028100000862215121436500020041";
const WAP: &str = "02010000001d00400281000004622151214365000e0605040b8423f0010601be8c8200";
const DATA: &[u8] = &[1, 6, 1, 190, 140, 130, 0];
const END: u64 = NOW + 10_000_000_000;

fn clock() -> Clock {
    Clock {
        boottime_ns: NOW,
        realtime_ns: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64,
    }
}

fn registration() -> Registration<'static> {
    Registration {
        present: true,
        session: true,
        identity_received: true,
        ready: true,
        connected: true,
        modem_connected: true,
        unlock_required: 1,
        primary_slot: 1,
        single_slot: true,
        active: true,
        home: "00101",
        operator: "00101",
        packet_service_state: 2,
        registration_state: 1,
        primary_apn: Some("data.test"),
    }
}

fn activate() -> MmsService {
    let mut m = MmsService::default();
    let request = m.prepare(ONE, 1, NOW, mms::Request {
        registration:registration(), providers:mms::Database::Missing,
        apns:mms::Database::Bytes(br#"<apns><apn mcc="001" mnc="01" apn="mms.test" type="mms" mmsc="https://synthetic.invalid/submit"/></apns>"#),
        existing:&[],
    }).unwrap();
    let actions = m
        .observe(
            ONE,
            NOW,
            mms::Event::Confirm {
                registration: registration(),
                link: Box::new(mms::Context {
                    request,
                    slot: Slot::One,
                    cid: 4,
                    interface: "mms0".into(),
                    role: "mms".into(),
                    confirmed: true,
                    isolated_routes: true,
                    apn: "mms.test".into(),
                    expires_at_ns: END,
                    v4: Some(mms::Family {
                        address: "192.0.2.2".into(),
                        prefix: 24,
                        ..Default::default()
                    }),
                    v6: None,
                }),
                internet: "data0",
                ims: "ims0",
                path_in_use: false,
            },
        )
        .unwrap();
    let [Action::Export { token, owner: ONE }] = actions.as_slice() else {
        panic!("no staged context");
    };
    let actions = m
        .observe(
            ONE,
            NOW,
            mms::Event::Exported {
                registration: registration(),
                token: *token,
                success: true,
            },
        )
        .unwrap();
    assert!(matches!(
        actions.as_slice(),
        [Action::Advertise { owner: ONE }]
    ));
    m
}

fn wait_until(mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "private worker stalled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

// Fork and immediate journal reopen are mutually exclusive in the MM owner.
static PROCESS: Mutex<()> = Mutex::new(());

struct Temp {
    path: PathBuf,
    _guard: MutexGuard<'static, ()>,
}

impl Temp {
    fn new() -> Self {
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        let guard = PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("mm-notice-{}-{seq}", std::process::id()));
        for name in ["", "spool", "spool/inbox", "journal", "cb", "sources"] {
            DirBuilder::new()
                .mode(0o700)
                .create(path.join(name))
                .unwrap();
        }
        Self {
            path,
            _guard: guard,
        }
    }
    fn open(&self, name: &str) -> File {
        File::open(self.path.join(name)).unwrap()
    }
    fn watcher(&self) -> Watcher {
        let program = self.path.join("notify");
        if !program.exists() {
            assert!(Command::new("cc")
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("TMPDIR", &self.path)
                .args([
                    "-std=c11",
                    "-Wall",
                    "-Wextra",
                    "-Werror",
                    "tests/fixtures/notify.c"
                ])
                .arg(format!("-DCALLS={:?}", self.path.join("calls")))
                .arg("-o")
                .arg(&program)
                .status()
                .unwrap()
                .success());
            fs::set_permissions(program, Permissions::from_mode(0o700)).unwrap();
        }
        Watcher::open(Config {
            journal: self.open("cb"),
            sources: self.open("sources"),
            notify: self.open("notify"),
            null: OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/null")
                .unwrap(),
        })
        .unwrap()
    }
    fn calls(&self) -> Vec<u8> {
        let path = self.path.join("calls");
        if path.exists() {
            fs::read(path).unwrap()
        } else {
            Vec::new()
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

struct Harness {
    port: Port,
    inbox: Inbox,
    b: Backend,
    dir: Temp,
    serial: u64,
}

impl Harness {
    fn new(cb: bool) -> Self {
        let dir = Temp::new();
        let mut b = Backend::new(NonZeroU32::MIN);
        for owner in [ONE, TWO] {
            b.update_line(Line {
                owner,
                state: LineState::Home,
            })
            .unwrap();
        }
        b.drain().for_each(drop);
        let inbox = Inbox::attach(&mut b, dir.open("spool"), dir.open("journal"), clock()).unwrap();
        let mut port = Port::new(cb.then(|| dir.watcher()));
        port.set_desktop(true);
        if cb {
            port.bind(&b, ONE, 1, 1, NOW).unwrap();
        }
        Self {
            port,
            inbox,
            b,
            dir,
            serial: 0,
        }
    }

    fn receive(&mut self, snapshot: &str, mut collector: Option<&mut MmsService>) -> InboxUpdate {
        self.inbox
            .queue(&mut self.b, clock(), snapshot.as_bytes())
            .unwrap();
        wait_until(|| {
            self.inbox
                .poll_writer(&mut self.b, |owner, _seq| {
                    let bytes = fs::read(self.dir.path.join("journal/pending.inbox")).unwrap();
                    assert_eq!(bytes.len(), 32);
                    assert_eq!(&bytes[..6], b"MMWR01");
                    let offset = 8 + owner.slot as usize * 8;
                    assert_eq!(&bytes[offset..offset + 8], &owner.generation.to_le_bytes());
                    assert!(!bytes.windows(DATA.len()).any(|s| s == DATA));
                    Ok(())
                })
                .unwrap()
        });
        self.inbox
            .poll_with(
                &mut self.b,
                clock(),
                &mut || {
                    self.serial += 1;
                    self.serial
                },
                &mut |owner, record| match collector.as_mut() {
                    Some(m) => m.accept(owner, record),
                    None => Ok(false),
                },
            )
            .unwrap()
    }

    fn accept(&mut self, update: &InboxUpdate) {
        self.port.observe(&self.b, &self.inbox, update).unwrap();
    }

    fn apply(&mut self, change: Change, mms: Option<&MmsService>) -> Option<Message> {
        self.port
            .change(&self.b, &self.inbox, mms, change, NOW, |owner| {
                assert!(owner == ONE || owner == TWO);
                true
            })
            .unwrap()
    }

    fn publish(&mut self, service: &mut MmsService) -> Id {
        let mut actions = service
            .finish(ONE, NOW, registration(), &self.inbox.held(ONE))
            .unwrap();
        assert_eq!(actions.len(), 1);
        self.port
            .publish_mms(
                &mut self.b,
                &mut self.inbox,
                service,
                NOW,
                actions.pop().unwrap(),
            )
            .unwrap()
    }

    fn withdraw(&mut self, service: &mut MmsService) -> InboxUpdate {
        let actions = service.interrupt(ONE);
        assert!(matches!(
            actions.as_slice(),
            [Action::Withdraw { owner: ONE }]
        ));
        let result = self.inbox.withdraw_mms(&mut self.b, ONE).unwrap();
        self.accept(&result);
        result
    }

    fn delete(&mut self, id: Id) -> InboxUpdate {
        wait_until(|| {
            if !self.inbox.busy() {
                return true;
            }
            let out = self
                .inbox
                .poll(&mut self.b, clock(), &mut || panic!())
                .unwrap();
            assert!(out.added.is_empty() && out.removed.is_empty());
            false
        });
        self.serial += 1;
        let start = self.inbox.delete(&mut self.b, id, self.serial).unwrap();
        assert!(start.removed.is_empty());
        assert!(self.inbox.pending(id));
        let mut result = None;
        wait_until(|| {
            let out = self
                .inbox
                .poll(&mut self.b, clock(), &mut || panic!())
                .unwrap();
            if let Some(done) = &out.completion {
                assert_eq!((done.id, done.result), (id, Ok(())));
                result = Some(out);
                true
            } else {
                false
            }
        });
        let result = result.unwrap();
        self.accept(&result);
        result
    }
}

#[test]
fn desktop_sequence_with_two_sms_a_copy_one_mms_withdrawals_and_cb() {
    fn append(h: &mut Harness, m: &MmsService, trace: &mut Vec<String>) {
        let changes: Vec<_> = h.b.drain().collect();
        for change in changes {
            let item = h.apply(change, Some(m)).unwrap();
            let n = item.id.raw() & u64::from(u32::MAX);
            trace.push(format!(
                "{} {n} {:?} {:?}",
                item.owner.slot.number(),
                item.kind,
                item.event
            ));
            assert!(h.apply(change, Some(m)).is_none());
        }
    }

    let mut h = Harness::new(true);
    let mut m = activate();
    let mut trace = Vec::new();
    let copy = SMS.replacen("1100000281", "1100040281", 1);
    let snapshot = format!("1 0 {SMS}\n2 1 {SMS}\n3 0 {copy}\n4 0 {WAP}\n");
    let accepted = h.receive(&snapshot, Some(&mut m));
    h.accept(&accepted);
    assert_eq!(accepted.added.len(), 2);
    assert_eq!(h.inbox.held(ONE).len(), 1);
    append(&mut h, &m, &mut trace);
    let binary = h.publish(&mut m);
    assert_eq!(h.inbox.data(binary), Some(DATA));
    append(&mut h, &m, &mut trace);
    assert_eq!(h.withdraw(&mut m).removed, [binary]);
    append(&mut h, &m, &mut trace);
    for id in accepted.added {
        assert_eq!(h.delete(id).removed, [id]);
        append(&mut h, &m, &mut trace);
    }
    assert!(h.dir.calls().is_empty());
    assert_eq!(
        broadcast::notify(&mut h, "CB synthetic private"),
        Outcome::Confirmed
    );
    assert_eq!(h.dir.calls(), b"C");
    trace.push("CB".into());
    assert_eq!(trace.len(), 7);
    assert_eq!(fs::read_dir(h.dir.path.join("journal")).unwrap().count(), 0);
    #[cfg(target_arch = "x86_64")]
    {
        let oracle = Command::new("python3")
            .args(["-I", "-B", "tests/fixtures/reference.py", WAP])
            .output()
            .unwrap();
        assert!(
            oracle.status.success(),
            "{}",
            String::from_utf8_lossy(&oracle.stderr)
        );
        assert_eq!(
            trace.join("\n"),
            String::from_utf8(oracle.stdout).unwrap().trim_end()
        );
        eprintln!("matched 7 Python desktop events with synthetic CB, inbox and MMS");
    }
}
