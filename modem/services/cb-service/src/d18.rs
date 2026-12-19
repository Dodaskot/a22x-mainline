//! D18 shared input contract. No host paths, modem handles or helper calls.
use crate::{
    cb_document, Alert, Binding, Error, Input, Outcome, Receiver, SecReaders, Service, Slot,
    Verdict,
};
use a22x_cb_core::{ActiveContext, Document, FileIdentity, FileStamp, MAX_DOCUMENT};
use a22x_mm_core::events::{self, Kind, Row};
use std::fmt::Write as _;
use std::fs::{self, File};
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;

const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};
const LEAF: &str = "a22x-cb-profile-v1.json";

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

fn new_events(raw: &[u8], seen: u32, kind: Kind, boundary: bool) -> String {
    let mut storage = [Row::default(); events::MAX_ROWS];
    let count = match events::select(raw, seen, kind, boundary, &mut storage) {
        Ok(n) => n,
        Err(events::Error::Boundary) => return "OSError".into(),
        Err(e) => panic!("outside the bounded n084 input contract: {e:?}"),
    };
    // Render the selected spans as the original token lists plus the
    // canonical lowercase hex representation of the accepted payload.
    let mut out = Vec::new();
    for row in &storage[..count] {
        let start = row.start as usize;
        let fields = raw[start..start + row.size as usize]
            .split(|c| matches!(c, b' ' | 9..=13 | 28..=31))
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.iter()
                    .map(|&b| if b.is_ascii() { char::from(b) } else { '�' })
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let payload = fields
            .get(if kind == Kind::Calls { 2 } else { 4 })
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        assert_eq!(row.millis, fields[1].parse::<u32>().unwrap());
        out.push(format!("[{}, {:?}, {:?}]", row.sequence, fields, payload));
    }
    format!("[{}]", out.join(", "))
}

#[test]
fn polling_and_command_boundaries_are_distinct() {
    let raw = b"malformed\n1 2 ipc0 0c08/3 000001\n1 2 ipc1 x AB\ntail";
    assert_eq!(
        new_events(raw, 0, Kind::Sec, false),
        r#"[[1, ["1", "2", "ipc1", "x", "AB"], "ab"]]"#
    );
    assert_eq!(new_events(raw, 0, Kind::Sec, true), "OSError");
    assert_eq!(new_events(raw, 1, Kind::Sec, false), "[]");
}

#[test]
fn profile_witness_rejects_replacement_and_changed_times() {
    let before = stamp();
    let raw = b"abc";
    assert!(Document::checked(raw, before, before, before.identity).is_some());
    for name in ["ctime", "mtime", "size", "replaced", "short"] {
        assert!(!changed(name));
    }
}

fn stamp() -> FileStamp {
    FileStamp {
        identity: FileIdentity {
            device: 1,
            inode: 3,
        },
        regular: true,
        uid: 0,
        links: 1,
        mode: 0o400,
        size: 3,
        ctime_ns: 100,
        mtime_ns: 200,
    }
}

struct Port {
    head: Option<String>,
    seen: usize,
}

impl Input for Port {
    fn head(&mut self) -> Result<String, Error> {
        self.head.clone().ok_or(Error::NotFound)
    }
    fn context(&mut self) -> Option<ActiveContext> {
        None
    }
    fn boot_ns(&mut self) -> u64 {
        100
    }
    fn monotonic_ms(&mut self) -> u64 {
        10
    }
}

impl Receiver for Port {
    fn rows(&mut self) -> Result<String, Error> {
        panic!("no second input read")
    }
    fn fault(&mut self) {
        panic!("unexpected read fault")
    }
    fn missing(&mut self, _: u64) {
        panic!("unexpected dedicated gap")
    }
    fn verdict(&mut self, _: u64, _: Verdict) {
        panic!("unexpected channel verdict")
    }
    fn current(&mut self, owner: Binding) -> bool {
        owner == OWNER
    }
    fn received(&mut self, channel: u16, chars: usize) {
        assert_eq!((channel, chars), (4380, 1));
    }
    fn notify(&mut self, alert: &Alert) -> Outcome {
        assert_eq!((alert.message_serial, alert.body.as_str()), (1, "X"));
        self.seen += 1;
        Outcome::Unknown
    }
}

fn directory(path: &Path) -> File {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    File::open(path).unwrap()
}

fn agent(path: &Path, cb: Option<u64>, dedicated: bool) -> (Service, Port) {
    let mut service = Service::open(directory(path)).unwrap();
    service.bind(OWNER, 1, 1, 100).unwrap();
    let mut port = Port {
        head: dedicated.then(|| format!("v1 {} 0\n", cb.unwrap())),
        seen: 0,
    };
    assert_eq!(service.read(OWNER, &mut port).unwrap(), dedicated);
    if let Some(head) = cb.filter(|_| !dedicated) {
        let rows = if head == 0 {
            String::new()
        } else {
            format!("{head} 1 ipc0 041a/3 00\n")
        };
        service.read_legacy(OWNER, &rows, &mut port).unwrap();
    }
    assert_eq!((service.cursor(), service.dedicated()), (cb, dedicated));
    (service, port)
}

fn py<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "None".to_owned(), |v| v.to_string())
}

fn flag(b: bool) -> &'static str {
    if b {
        "True"
    } else {
        "False"
    }
}

fn event_cases() {
    for (name, calls, raw, seen) in [
        ("empty", false, b"".as_slice(), 0),
        ("blank", false, b"\n", 0),
        ("mixed", false, b"bad\n2 1 ipc0 a FF\n1 2 ipc1 b\n3 3 ipc1 c 00aa\n", 0),
        ("missing-ms", false, b"4\n5 +2 ipc0 x\n6 00000000001 ipc0 a\n", 0),
        ("u32", false, b"4294967296 0 ipc0 x\n4294967295 4294967295 ipc0 x F0\n", 0),
        ("long-seq", false, b"00000000001 1 a b\n0000000002 0000000003 abc xyz\n", 0),
        ("stamp", false, b"4 4294967296 a b\n5 08 ipc1 y AA\n", 0),
        ("odd", false, b"1 0 ipc0 040d/3 A\n2 3 ipc1 code z0\n", 0),
        ("fields", false, b"2 1 ipc0\n3 2 ipc1 b 01 extra\n4 3 x y\n", 0),
        ("tail", false, b"1 1 a b\n2 2 b c 01", 0),
        ("tail-only", false, b"1 2 a b", 0),
        ("duplicate", false, b"1 0 x y 00\n1\t0 x y 00  \n", 0),
        ("wrong-duplicate", false, b"1 0 x y 00\n1 0 x y 01\n", 0),
        ("replaced-ascii", false, b"1 0 \xff y\n1 0 \xfe y\n", 0),
        ("delimiters", false, b"1\x1c2\x1dabc\x1ey\x1fFF\r\n", 0),
        ("cursor", false, b"1 1 x y\n2 2 x y\n3 3 x y\n", 2),
        ("cursor-equal", false, b"7 1 x y\n", 7),
        ("cursor-max", false, b"4294967295 1 x y\n", u32::MAX),
        ("zero", false, b"0 1 x y\n", 0),
        ("ussd", false, b"2 1 ipc0 0c08/3\n2 2 ipc0 0c08/3 0101\n2 3 ipc0 0c08/3 010103AA\n2 4 ipc0 0c08/3 010101aabb\n", 0),
        ("calls", true, b"1 2 0001\n2 3 01020304\n3 4 00ff01\n", 0),
        ("calls-fields", true, b"1 2 112233 44\n2 3\n3 4 ZZbb11\n", 0),
        ("calls-seen", true, b"1 2 ffffff\n2 3 abc123\n", 1),
        ("calls-partial", true, b"1 2 ffffff\n2 3 abc123", 0),
        ("calls-duplicate", true, b"2 3 abc123\n2 3 abc123\n", 0),
    ] {
        for boundary in [false, true] {
            let kind = if calls {Kind::Calls} else {Kind::Sec};
            let result = new_events(raw, seen, kind, boundary);
            println!("D18\tevents.{name}.{}\t{}\t{seen}\t{}\t{}\t{result}",
                     u8::from(boundary), flag(calls), flag(boundary), hex(raw));
        }
    }
}

fn sec_cases(base: &Path) {
    for (i, (name, raw, ussd, cb, dedicated, active, cs)) in [
        ("empty", Some(""), None, None, false, false, None),
        ("zero", Some(""), Some(0), Some(0), false, true, Some(0)),
        ("missing", None, Some(2), Some(3), false, true, Some(4)),
        ("malformed", Some("bogus\n"), None, None, false, false, None),
        (
            "tail",
            Some("5 3 x y\ntail"),
            Some(1),
            Some(2),
            false,
            true,
            Some(3),
        ),
        (
            "duplicate",
            Some("5 1 x y\n5 1 x y\n"),
            Some(5),
            Some(5),
            false,
            true,
            Some(5),
        ),
        (
            "interior",
            Some("broken\n6 0 ipc0 x\n"),
            Some(1),
            Some(2),
            false,
            true,
            Some(3),
        ),
        (
            "ussd-stale",
            Some("5 0 x y\n"),
            Some(6),
            Some(2),
            false,
            false,
            None,
        ),
        (
            "cb-stale",
            Some("5 1 x y\n"),
            Some(4),
            Some(6),
            false,
            false,
            None,
        ),
        (
            "cb-separate",
            Some("5 1 x y\n"),
            Some(4),
            Some(1u64 << 50),
            true,
            false,
            None,
        ),
        (
            "cs-stale",
            Some("5 1 x y\n"),
            Some(3),
            Some(1),
            false,
            true,
            Some(6),
        ),
        (
            "cs-retired",
            Some("5 1 x y\n"),
            Some(3),
            Some(1),
            false,
            false,
            Some(6),
        ),
        (
            "cs-none",
            Some("5 1 x y\n"),
            Some(4),
            Some(3),
            false,
            true,
            None,
        ),
        (
            "all-advance",
            Some("7 1 x y\n9 2 x y\n"),
            Some(1),
            Some(3),
            false,
            true,
            Some(6),
        ),
        (
            "max",
            Some("4294967295 3 x y\n"),
            Some(u32::MAX),
            None,
            false,
            true,
            Some(5),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = base.join(format!("sec-{i}"));
        let (service, port) = agent(&dir, cb, dedicated);
        let before = fs::read(dir.join("receipts")).unwrap();
        let data = raw.map(str::as_bytes).ok_or(Error::NotFound);
        let mut readers = SecReaders {
            ussd,
            call_floor: cs.filter(|_| active),
        };
        let row = format!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            py(ussd),
            py(cb),
            flag(dedicated),
            flag(active),
            py(cs),
            raw.map_or_else(|| "-".to_owned(), |v| hex(v.as_bytes()))
        );
        let head = match service.sec_head(OWNER, data, readers) {
            Ok(v) => v.to_string(),
            Err(Error::NotFound | Error::Protocol | Error::Stale) => "OSError".into(),
            Err(other) => panic!("{other:?}"),
        };
        println!(
            "D18\thead.{name}\t{row}\t{head} {} {} {} {} {}",
            py(ussd),
            py(service.cursor()),
            flag(service.dedicated()),
            flag(active),
            py(cs)
        );
        let advanced = service.sec_seen(OWNER, data, &mut readers);
        assert_eq!(advanced, head != "OSError");
        assert_eq!(
            readers.ussd,
            if advanced { head.parse().ok() } else { ussd }
        );
        assert_eq!(readers.call_floor, cs.filter(|_| active));
        assert_eq!(service.cursor(), cb);
        assert_eq!(service.dedicated(), dedicated);
        assert_eq!(port.seen, 0);
        assert_eq!(before, fs::read(dir.join("receipts")).unwrap());
        println!(
            "D18\tseen.{name}\t{row}\t{} {} {} {} {} {}",
            flag(advanced),
            py(readers.ussd),
            py(service.cursor()),
            flag(service.dedicated()),
            flag(active),
            py(cs)
        );
    }
}

fn profile_cases(base: &Path, root: bool) {
    for (name, mode, size) in [
        ("read-only", 0o400, 1),
        ("read-write", 0o600, 3),
        ("max", 0o400, MAX_DOCUMENT),
        ("empty", 0o600, 0),
        ("too-big", 0o600, MAX_DOCUMENT + 1),
        ("open-mode", 0o644, 3),
        ("execute", 0o700, 3),
        ("special", 0o1400, 3),
        ("missing", 0, 0),
        ("directory", 0, 0),
        ("symlink", 0o400, 3),
        ("hard-link", 0o600, 3),
    ] {
        if !root && name != "read-only" {
            continue;
        }
        let path = base.join(name);
        let run = directory(&path);
        let leaf = path.join(LEAF);
        let bytes = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        match name {
            "missing" => (),
            "directory" => {
                directory(&leaf);
            }
            _ => {
                let target = if name == "symlink" {
                    path.join("data")
                } else {
                    leaf.clone()
                };
                fs::write(&target, &bytes).unwrap();
                fs::set_permissions(&target, fs::Permissions::from_mode(mode)).unwrap();
                if name == "symlink" {
                    symlink("data", &leaf).unwrap();
                }
                if name == "hard-link" {
                    fs::hard_link(&leaf, path.join("other")).unwrap();
                }
            }
        }
        let mut buffer = b"old grant".to_vec();
        let ok = cb_document(&run, &mut buffer).is_some();
        if ok {
            assert_eq!(buffer, bytes);
        } else {
            assert!(buffer.is_empty());
        }
        let result = if ok { hex(&buffer) } else { "None".into() };
        let case = if root { name } else { "wrong-uid" };
        println!("D18\tdocument.{case}\t{name}\t{mode:o}\t{size}\t{result}");
    }
    if root {
        witnessed();
    }
}

fn interleaved(base: &Path) {
    let dir = base.join("interleaved");
    let (mut service, mut port) = agent(&dir, Some(2), false);
    let mut readers = SecReaders {
        ussd: Some(5),
        call_floor: Some(4),
    };
    let mut frame = [0u8; 90];
    frame[..10].copy_from_slice(&[1, 88, 0, 1, 0x11, 0x1c, 0x48, 0, 0, b'X']);
    let raw = format!("2 0 ipc0 041a/3 00\n3 1 ipc0 040d/3 {}\n4 2 ipc0 8001/2 0c07030080\n5 3 ipc1 0c08/3 010100\n6 4 ipc0 x\n",hex(&frame));
    assert!(service.sec_seen(OWNER, Ok(raw.as_bytes()), &mut readers));
    assert_eq!(
        (readers.ussd, readers.call_floor, service.cursor()),
        (Some(6), Some(4), Some(2))
    );
    for _ in 0..2 {
        service.read_legacy(OWNER, &raw, &mut port).unwrap();
        assert_eq!((port.seen, service.cursor()), (1, Some(6)));
    }
    let old = SecReaders {
        ussd: Some(6),
        call_floor: Some(4),
    };
    assert!(!service.sec_seen(
        Binding {
            generation: 2,
            ..OWNER
        },
        Ok(b"8 0 x y\n"),
        &mut readers
    ));
    assert!(readers == old);
    assert_eq!(
        service.read_legacy(OWNER, "bad\n8 1 x y\n", &mut port),
        Err(Error::WrongState)
    );
    assert_eq!((service.cursor(), port.seen), (Some(6), 1));
    println!(
        "RUST_ONLY\tinterleaved\tussd=6 call=4 cb=6 handoffs=1 stale=refused malformed=refused"
    );
}

#[test]
#[ignore = "requires a synthetic isolated D18 directory"]
fn synthetic_d18_snapshot() {
    let base = std::env::var_os("A22X_CB_D18_DIR")
        .map(std::path::PathBuf::from)
        .unwrap();
    let root = base.metadata().unwrap().uid() == 0;
    if root {
        event_cases();
        sec_cases(&base);
        interleaved(&base);
    }
    profile_cases(&base, root);
}

struct Witness<'a> {
    calls: &'a mut String,
    cause: &'a str,
}

impl crate::document::ProfileSource for Witness<'_> {
    fn metadata(&mut self) -> Option<FileStamp> {
        let initial = self.calls.is_empty();
        self.calls.push('F');
        let mut md = stamp();
        match (initial, self.cause) {
            (true, "before-error") | (false, "after-error") => return None,
            (true, "uid") => md.uid = 1,
            (false, "ctime") => md.ctime_ns += 1,
            (false, "mtime") => md.mtime_ns += 1,
            (false, "size") => md.size += 1,
            _ => (),
        }
        Some(md)
    }
    fn read_once(&mut self, buf: &mut [u8]) -> Option<usize> {
        self.calls.push('R');
        assert_eq!(buf.len(), 16_385);
        buf[..3].copy_from_slice(b"abc");
        match self.cause {
            "read-error" => None,
            "short" => Some(2),
            _ => Some(3),
        }
    }
    fn named(&mut self) -> Option<FileIdentity> {
        self.calls.push('S');
        let mut id = stamp().identity;
        match self.cause {
            "stat-error" => None,
            "replaced" => {
                id.inode += 1;
                Some(id)
            }
            _ => Some(id),
        }
    }
    fn close(self) -> bool {
        self.calls.push('C');
        self.cause != "close-error"
    }
}

fn witness(cause: &str) -> (String, String) {
    let mut calls = String::new();
    let mut buffer = b"old grant".to_vec();
    let sample = Witness {
        calls: &mut calls,
        cause,
    };
    let ok = crate::document::observe(sample, &mut buffer).is_some();
    let result = if ok {
        hex(&buffer)
    } else {
        assert!(buffer.is_empty());
        "None".to_owned()
    };
    (result, calls)
}

fn changed(cause: &str) -> bool {
    witness(cause).0 != "None"
}

fn witnessed() {
    for cause in [
        "ok",
        "uid",
        "ctime",
        "mtime",
        "size",
        "replaced",
        "short",
        "before-error",
        "read-error",
        "after-error",
        "stat-error",
        "close-error",
    ] {
        let (result, calls) = witness(cause);
        println!("D18\twitness.{cause}\t{cause}\t{result} {calls}");
    }
}
