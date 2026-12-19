use super::*;
use a22x_cb_core::{
    cb_context, Boundary, Check, Conditions, Document, FileIdentity, FileStamp, Request,
};

const DOC:&[u8]=br#"{"version":1,"slot":1,"invocation":"0123456789abcdef0123456789abcdef","issued_ns":7999999,
 "expires_ns":20000000000,"home":"00101","serving":"00102","roaming":false,"first_ms":7,"sim_events":3,
 "rules":[{"home":"00101","serving":"00102","roaming":false,"ranges":[[0,1],[259,65535]]}]}"#;

fn request(now: u64) -> Request<'static> {
    let identity = FileIdentity {
        device: 1,
        inode: 2,
    };
    let file = FileStamp {
        identity,
        regular: true,
        uid: 0,
        links: 1,
        mode: 0o400,
        size: DOC.len() as u64,
        ctime_ns: 1,
        mtime_ns: 1,
    };
    let context = cb_context(
        "00101",
        "SIM1 READY events=3 latest=READY query=INIT\n",
        "stop=0 blocked=0 finished=0 error=0 registered=4 domain=2 state=2 t_first=7\n",
        "{\"PLMN\": \"00102\"}\n",
    )
    .unwrap()
    .active(Conditions {
        owns_bus_name: true,
        identity_received: true,
        sim_ready: true,
        radio_off: false,
    });
    let check = Check {
        context,
        document: Document::checked(DOC, file, file, identity),
        sampled_ns: now,
    };
    Request {
        mode: "local-v1",
        invocation: "0123456789abcdef0123456789abcdef",
        first: check,
        second: check,
        boundary: Boundary::Dedicated("v1 0 0\n"),
    }
}

#[cfg(not(feature = "local-v1"))]
#[test]
fn profiles_are_not_a_default_capability() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let initial = dir.journal();
    assert!(matches!(
        s.prepare(FIRST, 1, NOW, request(NOW)),
        Err(Error::Unsupported)
    ));
    assert!(initial == dir.journal());
    assert_eq!(s.deadline_ns(), None);
}

#[cfg(feature = "local-v1")]
#[test]
fn witnessed_policy_is_durable_and_remains_blocked_after_unknown() {
    for pending in [true, false] {
        let dir = Temp::new();
        let mut s = dir.bound(FIRST, NOW);
        let before = dir.journal();
        let a22x_cb_core::Intent::Apply(change) = s.prepare(FIRST, 17, NOW, request(NOW)).unwrap()
        else {
            panic!()
        };
        assert_eq!((change.owner, change.serial), (FIRST, 17));
        assert_eq!(change.payload(), &[1, 2, 0, 0, 0, 1, 0, 3, 1, 255, 255]);
        assert_ne!(before, dir.journal());
        assert_eq!(s.deadline_ns(), Some(NOW + 5_000_000_001));
        if !pending {
            let out = s
                .process(FIRST, NOW + 1, Event::DispatchUnknown { serial: 17 })
                .unwrap();
            assert_eq!(out.verdict, Some((17, Verdict::Unknown(Reason::Dispatch))));
        }
        drop(s);
        let mut restored = dir.bound(NEXT, NOW + 2);
        assert!(matches!(
            restored.prepare(NEXT, 18, NOW + 3, request(NOW + 3)),
            Err(Error::InProgress)
        ));
        assert_eq!(restored.deadline_ns(), None);
        assert_eq!(restored.pending_channel(), Some((FIRST, 17)));
        dedicated(&mut restored, NEXT, NOW + 3, 0, None);
        let out = dedicated(
            &mut restored,
            NEXT,
            NOW + 4,
            1,
            Some(&row(1, 1, 4380, 0, "synthetic")),
        );
        assert_eq!(out.alerts.len(), 1);
    }
}

#[cfg(feature = "local-v1")]
#[test]
fn post_page_recheck_settles_only_an_unambiguous_suffix() {
    for (reply, expected) in [("0080", Verdict::Accepted), ("0100", Verdict::Refused(1))] {
        let dir = Temp::new();
        let mut s = dir.bound(FIRST, NOW);
        s.prepare(FIRST, 17, NOW, request(NOW)).unwrap();
        s.process(
            FIRST,
            NOW + 1,
            Event::Published {
                serial: 17,
                logged_ms: 100,
            },
        )
        .unwrap();
        let rows = format!(
            "1 101 ipc0 8001/2 041a03{reply}\n{}",
            row(2, 1, 1, 0, "test")
        );
        let out = dedicated(&mut s, FIRST, NOW + 2, 2, Some(&rows));
        assert_eq!(out.recheck, Some(17));
        assert!(out.verdict.is_none());
        s.complete(FIRST, out.alerts[0].serial, Outcome::Confirmed)
            .unwrap();
        let result = s
            .process(
                FIRST,
                NOW + 3,
                Event::Finalize {
                    serial: 17,
                    context: request(NOW + 3).second.context,
                },
            )
            .unwrap();
        assert_eq!(result.verdict, Some((17, expected)));
        drop(s);
        let mut s = dir.bound(NEXT, NOW + 4);
        assert!(matches!(
            s.prepare(NEXT, 18, NOW + 4, request(NOW + 4)),
            Err(Error::Stale)
        ));
    }
}

#[cfg(feature = "local-v1")]
#[test]
fn no_policy_payload_after_lost_document_or_publish_failure() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut bad = request(NOW);
    bad.second.document = None;
    assert!(matches!(
        s.prepare(FIRST, 1, NOW, bad),
        Err(Error::Rejected)
    ));
    drop(s);
    let mut s = dir.bound(NEXT, NOW + 1);
    assert!(matches!(
        s.prepare(NEXT, 2, NOW + 1, request(NOW + 1)),
        Err(Error::Stale)
    ));

    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let _stale = dir.file("receipts.new", b"old");
    assert!(matches!(
        s.prepare(FIRST, 1, NOW, request(NOW)),
        Err(Error::Aborted)
    ));
    assert!(matches!(
        s.prepare(FIRST, 2, NOW, request(NOW)),
        Err(Error::Aborted)
    ));
}

#[cfg(feature = "local-v1")]
#[test]
fn failed_observation_persists_its_sample_time_instead_of_dispatch_time() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut invalid = request(NOW + 1);
    invalid.first.document = None;
    assert!(matches!(
        s.prepare(FIRST, 1, NOW + 100, invalid),
        Err(Error::Rejected)
    ));
    assert_eq!(s.after_ns(), NOW + 1);
    drop(s);
    let mut s = dir.bound(NEXT, NOW + 101);
    assert_eq!(s.after_ns(), NOW + 1);

    // A grant issued after that observation remains eligible on restart.
    let bytes = std::str::from_utf8(DOC)
        .unwrap()
        .replace("7999999", "8000002");
    let file = FileStamp {
        identity: FileIdentity {
            device: 1,
            inode: 3,
        },
        regular: true,
        uid: 0,
        links: 1,
        mode: 0o400,
        size: bytes.len() as u64,
        ctime_ns: 2,
        mtime_ns: 2,
    };
    let mut req = request(NOW + 102);
    req.first.document = Document::checked(bytes.as_bytes(), file, file, file.identity);
    req.second = req.first;
    assert!(matches!(
        s.prepare(NEXT, 2, NOW + 102, req),
        Ok(Intent::Apply(_))
    ));
}

struct Port {
    head: Result<String, Error>,
    rows: String,
    now: u64,
    order: Vec<&'static str>,
    write: bool,
    active: bool,
}

impl Port {
    fn new() -> Self {
        Self {
            head: Ok("v1 0 0\n".into()),
            rows: String::new(),
            now: NOW,
            order: Vec::new(),
            write: true,
            active: true,
        }
    }
}

impl Input for Port {
    fn head(&mut self) -> Result<String, Error> {
        self.order.push("head");
        self.head.clone()
    }
    fn context(&mut self) -> Option<a22x_cb_core::ActiveContext> {
        self.order.push("context");
        request(self.now).first.context
    }
    fn boot_ns(&mut self) -> u64 {
        self.order.push("boot");
        self.now
    }
    fn monotonic_ms(&mut self) -> u64 {
        self.order.push("mono");
        if self.now == NOW {
            100
        } else {
            102
        }
    }
}

impl Setup for Port {
    fn document(&mut self) -> Option<Document<'_>> {
        self.order.push("document");
        request(self.now).first.document
    }
    fn invocation(&mut self) -> &str {
        self.order.push("invocation");
        request(self.now).invocation
    }
    fn legacy(&mut self) -> Result<String, Error> {
        panic!("no SEC read after observing a dedicated source")
    }
    fn command(&mut self, change: &a22x_cb_core::Change) -> Result<(), DispatchError> {
        assert_eq!(change.owner, FIRST);
        assert_eq!(change.payload(), &[1, 2, 0, 0, 0, 1, 0, 3, 1, 255, 255]);
        self.order.push("write");
        self.write.then_some(()).ok_or(DispatchError::Io)
    }
    fn flush_request(&mut self, ranges: &[(u16, u16)]) -> Result<(), DispatchError> {
        assert_eq!(ranges, &[(0, 1), (259, 65535)]);
        self.order.push("flush");
        Ok(())
    }
    fn arm(&mut self, deadline: u64) -> Result<(), DispatchError> {
        assert_eq!(deadline, NOW + 5_000_000_001);
        self.order.push("arm");
        Ok(())
    }
}

impl Receiver for Port {
    fn rows(&mut self) -> Result<String, Error> {
        self.order.push("rows");
        Ok(self.rows.clone())
    }
    fn fault(&mut self) {
        self.order.push("fault")
    }
    fn missing(&mut self, _: u64) {
        panic!()
    }
    fn verdict(&mut self, serial: u64, result: Verdict) {
        assert_eq!((serial, result), (1, Verdict::Accepted));
        self.order.push("accepted");
    }
    fn current(&mut self, owner: Binding) -> bool {
        assert_eq!(owner, FIRST);
        self.active
    }
    fn received(&mut self, channel: u16, chars: usize) {
        assert_eq!((channel, chars), (4380, 2));
        self.order.push("received")
    }
    fn notify(&mut self, alert: &Alert) -> Outcome {
        assert_eq!(alert.body, "AB");
        self.order.push("notify");
        Outcome::Unknown
    }
}

#[test]
fn missing_and_fault_are_distinct_and_inactive_owner_gets_no_handoff() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut p = Port::new();
    assert_eq!(
        s.setup(FIRST, 1, "disabled", &mut p),
        Err(Error::Unsupported)
    );
    assert!(p.order.is_empty());
    p.head = Err(Error::Aborted);
    assert!(s.read(FIRST, &mut p).unwrap());
    assert!(!s.dedicated());
    p.head = Err(Error::NotFound);
    assert!(!s.read(FIRST, &mut p).unwrap());
    p.head = Ok("broken".into());
    assert!(s.read(FIRST, &mut p).unwrap());
    assert!(s.dedicated());
    p.head = Err(Error::NotFound);
    assert!(s.read(FIRST, &mut p).unwrap());
    assert_eq!(
        p.order,
        ["head", "fault", "head", "head", "fault", "head", "fault"]
    );
    p.order.clear();
    p.head = Ok("v1 0 0\n".into());
    s.read(FIRST, &mut p).unwrap();
    p.active = false;
    p.head = Ok("v1 1 0\n".into());
    p.rows = row(1, 1, 4380, 0, "AB");
    s.read(FIRST, &mut p).unwrap();
    p.active = true;
    p.head = Ok("v1 2 0\n".into());
    p.rows.push_str(&row(2, 1, 4380, 0, "AB"));
    s.read(FIRST, &mut p).unwrap();
    assert_eq!(
        p.order,
        ["head", "head", "rows", "boot", "received", "head", "rows", "boot"]
    );
}

#[cfg(feature = "local-v1")]
#[test]
fn timed_suffix_is_rechecked_after_every_ordered_page_effect() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut p = Port::new();
    assert_eq!(s.setup(FIRST, 1, "local-v1", &mut p), Ok(Dispatch::Pending));
    assert_eq!(
        p.order,
        [
            "document",
            "context",
            "boot",
            "invocation",
            "head",
            "document",
            "context",
            "boot",
            "invocation",
            "boot",
            "write",
            "flush",
            "mono",
            "arm"
        ]
    );
    p.order.clear();
    p.now += 1;
    p.head = Ok("v1 3 0\n".into());
    p.rows = format!(
        "{}2 101 ipc0 8001/2 041a030080\n{}",
        row(1, 1, 4380, 0x22, "B"),
        row(3, 1, 4380, 0x12, "A")
    );
    s.read(FIRST, &mut p).unwrap();
    assert_eq!(
        p.order,
        [
            "head", "rows", "boot", "mono", "boot", "boot", "received", "notify", "context",
            "boot", "accepted"
        ]
    );
    assert_eq!(s.pending_channel(), None);
    assert_eq!(s.after_ns(), NOW + 1);
}

#[cfg(feature = "local-v1")]
#[test]
fn command_failure_preserves_the_terminal_barrier_across_restart() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut p = Port::new();
    p.write = false;
    assert_eq!(
        s.setup(FIRST, 1, "local-v1", &mut p),
        Ok(Dispatch::WriteFailed(DispatchError::Io))
    );
    assert_eq!(p.order.last(), Some(&"write"));
    assert_eq!(s.deadline_ns(), None);
    p.order.clear();
    drop(s);
    let mut s = dir.bound(NEXT, NOW + 1);
    assert_eq!(s.setup(NEXT, 2, "local-v1", &mut p), Err(Error::InProgress));
    assert!(p.order.is_empty());
}

#[test]
fn shared_sec_loses_its_partial_pages_on_switch_and_cannot_reenter() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut p = Port::new();
    p.head = Err(Error::NotFound);
    assert!(!s.read(FIRST, &mut p).unwrap());
    s.read_legacy(FIRST, "", &mut p).unwrap();
    s.read_legacy(FIRST, &row(1, 1, 4380, 0x12, "A"), &mut p)
        .unwrap();
    p.head = Ok("v1 0 0\n".into());
    s.read(FIRST, &mut p).unwrap();
    assert_eq!(s.read_legacy(FIRST, "", &mut p), Err(Error::WrongState));
    p.head = Ok("v1 1 0\n".into());
    p.rows = row(1, 1, 4380, 0x22, "B");
    s.read(FIRST, &mut p).unwrap();
    assert_eq!(p.order, ["head", "boot", "head", "head", "rows", "boot"]);
}

#[test]
fn regressed_page_time_fails_closed_even_when_no_page_is_complete() {
    let dir = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut p = Port::new();
    s.read(FIRST, &mut p).unwrap();
    p.head = Ok("v1 1 0\n".into());
    p.rows = row(1, 1, 4380, 0x12, "A");
    p.now -= 1;
    assert_eq!(s.read(FIRST, &mut p), Err(Error::Stale));
    assert_eq!(s.read(FIRST, &mut p), Err(Error::Aborted));
    assert_eq!(p.order, ["head", "head", "rows", "boot"]);
}
