// SPDX-License-Identifier: GPL-2.0-or-later
//! Synthetic file trees and in-memory D-Bus messages. No address is opened.
use super::*;
use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

const BUS_ID: &str = "0123456789abcdef0123456789abcdef";
const V1: &str = "1 0123456789abcdef0123456789abcdef :1.21 45 1000 7 11\n";
const V2: &str = "2 0123456789abcdef0123456789abcdef :1.21 45 1000 7 11 67 5 6 7 8 9 10\n";
const ENABLED: &str = "run/a22x-selected/ofono.enabled";
const NATIVE: &str = "run/a22x-selected/ofono.native";
const PROGRAM: &str = "run/a22x-selected/libexec/a22x-ofono/a22x-ofono-owner";
const PREPARED: &str = "run/a22x-ofono-native/prepared.v1";
const ACTIVE: &str = "var/lib/a22x-ofono-native/active.v1";
const FILES: [(&str, u32); 4] = [
    (ENABLED, 0o644),
    (NATIVE, 0o644),
    (PROGRAM, 0o755),
    (ACTIVE, 0o600),
];

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = env::temp_dir().join(format!(
            "ready-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let tree = Self(path);
        for dir in [
            "run/a22x-ofono-native",
            "var/lib/a22x-ofono-native",
            "run/a22x-selected/libexec/a22x-ofono",
        ] {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(tree.0.join(dir))
                .unwrap();
        }
        for (name, mode) in FILES {
            tree.put(
                name,
                match name {
                    PROGRAM => b"fixture",
                    ACTIVE => V1.as_bytes(),
                    _ => b"1\n",
                },
                mode,
            );
        }
        tree
    }
    fn put(&self, name: &str, data: &[u8], mode: u32) {
        fs::write(self.0.join(name), data).unwrap();
        self.mode(name, mode);
    }
    fn mode(&self, name: &str, mode: u32) {
        fs::set_permissions(self.0.join(name), fs::Permissions::from_mode(mode)).unwrap();
    }
    fn files(&self) -> Files<'_> {
        // SAFETY: Linux geteuid has no preconditions or failure result.
        Files {
            root: &self.0,
            uid: unsafe { libc::geteuid() },
        }
    }
    fn replace(&self, name: &str) {
        let path = self.0.join(name);
        fs::rename(&path, path.with_extension("old")).unwrap();
    }
}

#[derive(Default)]
struct Time {
    elapsed: Cell<Duration>,
}
impl Clock for &Time {
    fn elapsed(&self) -> Duration {
        self.elapsed.get()
    }
    fn sleep(&mut self, step: Duration) {
        // The controller can request only an initial, bounded wait.
        assert!(!step.is_zero() && step <= STEP);
        self.elapsed.set(self.elapsed() + step);
    }
}

#[derive(Clone, Copy, Debug)]
enum Value {
    Present(bool),
    Number(u32),
    Text(&'static str),
    Lost,
    Extra,
    Empty,
    BadSender,
    Signed,
    MissingSender,
}
use Value::*;

#[derive(Clone, Copy, Debug)]
struct Call(&'static str, Option<&'static str>, Value);

fn script(v2: bool) -> Vec<Call> {
    let ofono = [
        Call("GetNameOwner", Some(OFONO), Text(":1.19")),
        Call("GetConnectionUnixProcessID", Some(":1.19"), Number(24)),
        Call("GetConnectionUnixUser", Some(":1.19"), Number(0)),
    ];
    let mm = [
        Call("GetNameOwner", Some(MM), Text(":1.21")),
        Call("GetConnectionUnixProcessID", Some(":1.21"), Number(45)),
        Call("GetConnectionUnixUser", Some(":1.21"), Number(0)),
    ];
    let mut list = vec![Call("NameHasOwner", Some(OFONO), Present(true))];
    list.extend(ofono);
    list.push(Call("GetId", None, Text(BUS_ID)));
    if v2 {
        list.push(Call("GetConnectionUnixProcessID", Some(DBUS), Number(67)));
    }
    list.extend(mm);
    list.extend(mm);
    list.extend(ofono);
    list.extend([mm[0], ofono[0]]);
    list
}

fn reply(
    mut request: Message,
    timeout: Duration,
    Call(method, name, value): Call,
) -> Option<Message> {
    assert_eq!(timeout, Duration::from_millis(1500));
    assert_eq!(request.msg_type(), MessageType::MethodCall);
    assert_eq!(request.destination().as_deref(), Some(DBUS));
    assert_eq!(request.interface().as_deref(), Some(DBUS));
    assert_eq!(request.path().as_deref(), Some("/org/freedesktop/DBus"));
    assert_eq!(request.member().as_deref(), Some(method));
    assert!(!request.get_auto_start() && !request.get_no_reply());
    if let Some(name) = name {
        assert_eq!(request.read1::<&str>().unwrap(), name);
        assert!(!request.iter_init().next());
    } else {
        assert_eq!(request.iter_init().arg_type(), dbus::arg::ArgType::Invalid);
    }
    request.set_serial(1);
    let mut response = request.method_return();
    if !matches!(value, MissingSender) {
        response.set_sender(Some(
            if matches!(value, BadSender) {
                ":1.12"
            } else {
                DBUS
            }
            .into(),
        ));
    }
    Some(match value {
        Lost => return None,
        Present(present) => response.append1(present),
        Number(n) => response.append1(n),
        Text(text) => response.append1(text),
        Signed => response.append1(24i32),
        Empty => response,
        Extra => response.append2(true, 0u32),
        BadSender | MissingSender => response.append1(true),
    })
}

/// Every pause that fits into the whole limit.
const STEPS: usize = (LIMIT.as_millis() / STEP.as_millis()) as usize;

fn check(
    tree: &Tree,
    calls: &[Call],
    mut time: &Time,
    mut before: impl FnMut(usize),
) -> (bool, usize) {
    let mut cursor = 0;
    let handler = |message, timeout| {
        before(cursor);
        let call = calls[cursor];
        cursor += 1;
        reply(message, timeout, call)
    };
    let ok = run(
        [OsString::from("24")].into_iter(),
        0,
        &tree.files(),
        || Some(handler),
        &mut time,
    )
    .is_some();
    (ok, cursor)
}

fn replay(tree: &Tree, calls: &[Call]) -> (bool, usize) {
    check(tree, calls, &Time::default(), |_| ())
}

#[test]
fn command_line_and_user_rejections_are_pre_connection() {
    let tree = Tree::new();
    for (uid, values) in [
        (0, vec![]),
        (0, vec!["24", "25"]),
        (1, vec!["24"]),
        (0, vec!["-1"]),
        (0, vec!["0"]),
        (0, vec!["1"]),
        (0, vec!["02"]),
        (0, vec!["+24"]),
        (0, vec![" 24"]),
        (0, vec!["٢٤"]),
        (0, vec!["99999999999"]),
        (0, vec!["4294967296"]),
    ] {
        let connect = || -> Option<fn(Message, Duration) -> Option<Message>> {
            panic!("unexpected connection")
        };
        assert!(run(
            values.into_iter().map(OsString::from),
            uid,
            &tree.files(),
            connect,
            &mut &Time::default()
        )
        .is_none());
    }
    assert_eq!(pid("2"), Some(2));
    assert_eq!(pid("2147483647"), Some(2147483647));
}

#[test]
fn both_committed_versions_use_only_bus_queries() {
    let tree = Tree::new();
    for (v2, record) in [(false, V1), (true, V2)] {
        tree.put(ACTIVE, record.as_bytes(), 0o600);
        let calls = script(v2);
        assert_eq!(replay(&tree, &calls), (true, calls.len()));
    }
}

#[test]
fn service_may_commit_during_initial_absence() {
    let tree = Tree::new();
    tree.replace(ACTIVE);
    tree.put(PREPARED, V2.as_bytes(), 0o600);
    let mut calls = vec![Call("NameHasOwner", Some(OFONO), Present(false))];
    calls.extend(script(true));
    let result = check(&tree, &calls, &Time::default(), |i| {
        if i == 1 {
            fs::rename(tree.0.join(PREPARED), tree.0.join(ACTIVE)).unwrap();
        }
    });
    assert_eq!(result, (true, calls.len()));
    assert_eq!(fs::read_to_string(tree.0.join(ACTIVE)).unwrap(), V2);
}

#[test]
fn unavailable_bus_is_a_single_failure() {
    let tree = Tree::new();
    let time = Time::default();
    let mut attempts = 0;
    let connect = || -> Option<fn(Message, Duration) -> Option<Message>> {
        attempts += 1;
        None
    };
    assert!(run(
        [OsString::from("24")].into_iter(),
        0,
        &tree.files(),
        connect,
        &mut &time
    )
    .is_none());
    assert_eq!(attempts, 1);
    assert_eq!(time.elapsed.get(), Duration::ZERO);
}

#[test]
fn each_missing_or_changed_reply_stops_without_another_query() {
    let tree = Tree::new();
    tree.put(ACTIVE, V2.as_bytes(), 0o600);
    let calls = script(true);
    // At first resolution a well-formed unique name has no predecessor.
    // Its PID must equal MAINPID, even when the name is already present.
    let mut other = calls.clone();
    other[1].2 = Text(":1.30");
    other[2] = Call("GetConnectionUnixProcessID", Some(":1.30"), Number(27));
    assert_eq!(replay(&tree, &other), (false, 3));
    for (index, Call(_, _, value)) in calls.iter().enumerate() {
        let changed = match value {
            Text(BUS_ID) => Text("0123456789abcdef0123456789abcde0"),
            Text(_) if index == 1 => Text("org.ofono"),
            Text(_) => Text(":1.30"),
            Number(x) => Number(x + 1),
            _ => Signed,
        };
        for error in [
            Lost,
            changed,
            Extra,
            Empty,
            Signed,
            BadSender,
            MissingSender,
        ] {
            let mut steps = calls.clone();
            steps[index].2 = error;
            assert_eq!(
                replay(&tree, &steps),
                (false, index + 1),
                "step {index}: {error:?}"
            );
        }
    }
}

#[test]
fn initial_wait_uses_one_deadline_and_never_awaits_a_replacement() {
    let tree = Tree::new();
    let absent = Call("NameHasOwner", Some(OFONO), Present(false));
    let time = Time::default();
    let steps = vec![absent; STEPS + 1];
    assert_eq!(check(&tree, &steps, &time, |_| ()), (false, STEPS + 1));
    assert_eq!(time.elapsed.get(), Duration::from_secs(27));
    for n in [0, 1, 100, STEPS] {
        let mut steps = vec![absent; n];
        steps.extend(script(false));
        let time = Time::default();
        assert_eq!(check(&tree, &steps, &time, |_| ()), (true, steps.len()));
        assert_eq!(time.elapsed.get(), STEP * n as u32);
    }
    let time = Time::default();
    let mut steps = vec![absent];
    steps.extend(script(false));
    assert_eq!(
        check(&tree, &steps, &time, |i| if i == 0 {
            time.elapsed.set(Duration::from_millis(26999))
        }),
        (true, steps.len())
    );
    assert_eq!(time.elapsed.get(), Duration::from_secs(27));
    let time = Time::default();
    assert_eq!(
        check(&tree, &script(false), &time, |_| time
            .elapsed
            .set(Duration::from_millis(27001))),
        (false, 1)
    );
}

#[test]
fn files_require_exact_mode_type_single_link_and_ownership() {
    let calls = script(false);
    for (name, mode) in FILES {
        let tree = Tree::new();
        let boundary = if name == ACTIVE { 4 } else { 0 };
        for bad in [
            mode ^ 0o001,
            mode ^ 0o200,
            mode | 0o2000,
            mode | 0o4000,
            mode | 0o1000,
            0o777,
        ] {
            tree.mode(name, bad);
            assert_eq!(replay(&tree, &calls), (false, boundary), "{name}: {bad:o}");
        }
        tree.mode(name, mode);
        let mut files = tree.files();
        files.uid ^= 1;
        assert!(files.selected().is_none() && files.committed().is_none());
        let target = tree.0.join(name);
        let copy = target.with_extension("second");
        fs::hard_link(&target, &copy).unwrap();
        assert_eq!(replay(&tree, &calls), (false, boundary));
        tree.replace(name);
        assert_eq!(replay(&tree, &calls), (false, boundary));
        symlink(copy, &target).unwrap();
        assert_eq!(replay(&tree, &calls), (false, boundary));
        let other = Tree::new();
        other.put(name, b"", mode);
        assert_eq!(replay(&other, &calls), (false, boundary));
        other.replace(name);
        fs::create_dir(other.0.join(name)).unwrap();
        assert_eq!(replay(&other, &calls), (false, boundary));
    }
}

#[test]
fn prepared_blocks_commit_even_if_broken_or_empty() {
    let calls = script(false);
    let tree = Tree::new();
    for mode in [0o600, 0o644, 0] {
        tree.put(PREPARED, b"", 0o600);
        tree.mode(PREPARED, mode);
        assert_eq!(replay(&tree, &calls), (false, 4));
        tree.mode(PREPARED, 0o600);
    }
    tree.replace(PREPARED);
    symlink("missing", tree.0.join(PREPARED)).unwrap();
    assert_eq!(replay(&tree, &calls), (false, 4));
}

#[test]
fn marker_bytes_and_untrusted_parents_fail_closed() {
    let calls = script(false);
    for marker in [ENABLED, NATIVE] {
        let tree = Tree::new();
        for bad in ["0\n", "1", "1\n\n", "1\r", "\0\n"] {
            tree.put(marker, bad.as_bytes(), 0o644);
            assert_eq!(replay(&tree, &calls), (false, 0));
        }
    }
    let tree = Tree::new();
    for (dir, mode, boundary) in [
        ("run", 0o777, 0),
        ("run/a22x-selected", 0o775, 0),
        ("run/a22x-selected/libexec", 0o777, 0),
        ("run/a22x-selected/libexec/a22x-ofono", 0o775, 0),
        ("run/a22x-ofono-native", 0o755, 4),
        ("var", 0o777, 4),
        ("var/lib", 0o775, 4),
        ("var/lib/a22x-ofono-native", 0o710, 4),
    ] {
        tree.mode(dir, mode);
        assert_eq!(replay(&tree, &calls), (false, boundary), "{dir}");
        tree.mode(dir, 0o700);
    }
}

#[test]
fn record_requires_canonical_ascii_lf_and_bound_peers() {
    let tree = Tree::new();
    let calls = script(false);
    for bad in [
        V1.trim().to_owned(),
        V1.replace('\n', "\r\n"),
        format!("{V1}\n"),
        V1.replace(' ', "  "),
        V1.replace("1 ", "3 "),
        V1.replace(":1.21", "other"),
        V1.replace(":1.21", ":1.19"),
        V1.replace(BUS_ID, "A"),
        V1.replace(BUS_ID, "z".repeat(32).as_str()),
        V1.replace(" 45 ", " 045 "),
        V1.replace(" 45 ", " 24 "),
        V1.replace(" 45 ", " 1 "),
        V1.replace(" 1000 ", " 0 "),
        V1.replace(" 1000 ", " 4294967295 "),
        V1.replace(" 7 11", " 0 0"),
        V1.replace(" 7 11", " 7 +11"),
        V2.replace(" 9 10\n", " 9\n"),
        V2.replace(" 9 10\n", " 9 10 11\n"),
        V2.replace(" 67 ", " 0 "),
        V2.replace(" 10\n", " 010\n"),
        V2.replace(" 10\n", " 18446744073709551616\n"),
        "x".repeat(321),
    ] {
        tree.put(ACTIVE, bad.as_bytes(), 0o600);
        assert_eq!(replay(&tree, &calls), (false, 4), "{bad:?}");
    }
    tree.put(ACTIVE, &[0xff, 0x0a], 0o600);
    assert_eq!(replay(&tree, &calls), (false, 4));
    for (before, after, at) in [
        (BUS_ID, "ffffffffffffffffffffffffffffffff", 5),
        (":1.21", ":1.22", 6),
        (" 45 ", " 56 ", 7),
    ] {
        tree.put(ACTIVE, V1.replace(before, after).as_bytes(), 0o600);
        assert_eq!(replay(&tree, &calls), (false, at));
    }
}

#[test]
fn changed_files_during_confirmation_never_authorize() {
    let calls = script(false);
    for (name, mode) in FILES {
        let tree = Tree::new();
        let original = fs::read(tree.0.join(name)).unwrap();
        let outcome = check(&tree, &calls, &Time::default(), |step| {
            if step == 7 {
                tree.replace(name);
                tree.put(name, &original, mode);
            }
        });
        assert_eq!(outcome, (false, 8));
    }
    let tree = Tree::new();
    let outcome = check(&tree, &calls, &Time::default(), |step| {
        if step == calls.len() - 1 {
            tree.put(PREPARED, b"unexpected", 0o600);
        }
    });
    assert_eq!(outcome, (false, calls.len()));
}
