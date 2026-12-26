// SPDX-License-Identifier: GPL-2.0-or-later
//! Existing paired fixture only. Do not start a system service or a real adapter.
use super::*;
use dbus::blocking::BlockingSender;

const GET: &str = "GetIncomingRules";
const SET: &str = "SetIncomingRule";
const DECISION: &str = "GetIncomingDecision";
const FILE: &str = "var/lib/a22x-mm-incoming.v1/global";
const BLOCK: (&str, &str, &str, &str) = ("address", "Maple", "silence", "filter");
const ALLOW: (&str, &str, &str, &str) = ("address", "Maple", "ring", "notify");
const REMOVE: (&str, &str, &str, &str) = ("address", "Maple", "", "");
type Row = (String, String, String, String);
type Scope = (PathArg, u64);
type Wire<T> = Result<T, dbus::Error>;

fn owner(f: &Fixture) -> Wire<(String,)> {
    daemon(&f.bus).method_call(DBUS, "GetNameOwner", (MM,))
}

fn request(name: &str, method: &str) -> Message {
    let mut m = Message::new_method_call(name, ROOT, AUTH, method).unwrap();
    m.set_auto_start(false);
    m
}

fn read(bus: &Connection, name: &str, scope: &Scope) -> Wire<(u64, Vec<Row>)> {
    let m = request(name, GET).append2(scope.0.clone(), scope.1);
    let response = bus.send_with_reply_and_block(m, TIMEOUT)?;
    assert!(response.sender().as_deref() == Some(name));
    Ok(response.read2().unwrap())
}

fn set(
    bus: &Connection,
    name: &str,
    scope: &Scope,
    revision: u64,
    row: (&str, &str, &str, &str),
) -> Wire<u64> {
    let m = request(name, SET)
        .append3(scope.0.clone(), scope.1, revision)
        .append1(row);
    let response = bus.send_with_reply_and_block(m, TIMEOUT)?;
    assert!(response.sender().as_deref() == Some(name));
    Ok(response.read1().unwrap())
}

fn expect(bus: &Connection, name: &str, scope: &Scope, rows: &[(&str, &str, &str, &str)]) -> u64 {
    let (version, found) = read(bus, name, scope).unwrap();
    assert!(version > 0 && found.len() == rows.len());
    for (actual, expected) in found.iter().zip(rows) {
        assert!(
            (
                actual.0.as_str(),
                actual.1.as_str(),
                actual.2.as_str(),
                actual.3.as_str()
            ) == *expected
        );
    }
    version
}

fn mobile(f: &Fixture, name: &str) -> [Scope; 2] {
    let reply = f
        .bus
        .send_with_reply_and_block(request(name, "GetMobileLines"), TIMEOUT)
        .unwrap();
    let (version, lines): (u32, Lines) = reply.read2().unwrap();
    assert_eq!(version, 1);
    std::array::from_fn(|i| {
        let path = Object::from(format!("{ROOT}/Modem/{i}"));
        let row = &lines[&path];
        assert_eq!(row.1, i as u32 + 1);
        assert!(row.2 > 0);
        (path, row.2)
    })
}

fn boot(f: &Fixture) -> (Worker, String) {
    assert!(owner(f).is_err());
    let mm = Worker::run(&mut selected(&f.image, &f.root), &f.root, "READY");
    let (name,) = owner(f).unwrap();
    let global = (Object::from(ROOT), 0);
    // Merely reading/writing rules cannot complete adapter admission.
    assert!(read(&f.bus, &name, &global).is_err());
    assert!(set(&f.bus, &name, &global, 1, BLOCK).is_err());
    let _guard = activate(f, &mm);
    assert!(snapshot(&f.bus).1.is_empty());
    (mm, name)
}

fn stop(f: &Fixture, mm: Worker, name: &str) {
    drop(mm);
    let at = Instant::now();
    while owner(f).is_ok() {
        assert!(at.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(10));
    }
    f.bus.release_name(OF).unwrap();
    fs::remove_file(f.root.join(format!("proc/{}/exe", std::process::id()))).unwrap();
    let global = (Object::from(ROOT), 0);
    assert!(read(&f.bus, name, &global).is_err());
    assert!(set(&f.bus, name, &global, 1, BLOCK).is_err());
    assert!(read(&f.bus, MM, &global).is_err());
    assert!(owner(f).is_err());
}

#[test]
fn standin_incoming_policy_epoch_and_restart() {
    super::isolated::run(
        "invoke::incoming_policy::standin_incoming_policy_epoch_and_restart",
        exercise_epoch_and_restart,
    );
}

#[test]
fn standin_incoming_policy_patterns_and_phrases() {
    super::isolated::run(
        "invoke::incoming_policy::standin_incoming_policy_patterns_and_phrases",
        exercise_patterns,
    );
}

fn exercise_patterns() {
    let f = fixture(752, true, None);
    let global = (Object::from(ROOT), 0);
    let (mm, name) = boot(&f);
    let bus = &f.bus;
    let [first, _second] = mobile(&f, &name);
    let rev = expect(bus, &name, &global, &[]);
    // Unknown kinds, empty or padded patterns, a phrase with a voice action.
    for row in [
        ("starts", "", "reject", ""),
        ("ends", "  ", "", "filter"),
        ("contains", "a\tb", "", "filter"),
        ("phrase", "...", "", "filter"),
        ("phrase", "gratis", "reject", ""),
        ("regex", "a.*", "", "filter"),
    ] {
        assert!(set(bus, &name, &global, rev, row).is_err());
    }
    assert_eq!(expect(bus, &name, &global, &[]), rev);
    let starts = ("starts", "+4930", "reject", "filter");
    let phrase = ("phrase", "gratis gewinn", "", "filter");
    let rev2 = set(bus, &name, &global, rev, starts).unwrap();
    let rev3 = set(
        bus,
        &name,
        &global,
        rev2,
        ("phrase", "Gratis  GEWINN!", "", "filter"),
    )
    .unwrap();
    // Exact rules come first, then patterns, in the order they were set.
    let exact = set(bus, &name, &global, rev3, BLOCK).unwrap();
    expect(bus, &name, &global, &[BLOCK, starts, phrase]);
    let file = f.root.join(FILE);
    let saved = fs::read(&file).unwrap();
    assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
    // A card keeps its own list and never writes the file.
    let card = ("contains", "5550", "silence", "");
    let r = set(bus, &name, &first, exact, card).unwrap();
    expect(bus, &name, &first, &[card]);
    assert!(fs::read(&file).unwrap() == saved && r > exact);
    stop(&f, mm, &name);
    // Restart: the saved lists return unchanged.
    let (last, then) = boot(&f);
    expect(bus, &then, &global, &[BLOCK, starts, phrase]);
    // The exact list keeps byte for byte the format of earlier services.
    let lines = fs::read(&file).unwrap();
    assert_eq!(lines, b"INCOMING-v1\naddress\tMaple\tsilence\tfilter\n");
    let pats = file.with_file_name("patterns");
    let patterns = fs::read(&pats).unwrap();
    assert!(patterns.starts_with(b"PATTERNS-v1\n"));
    assert_eq!(pats.metadata().unwrap().mode() & 0o7777, 0o600);
    // Carry both files to a run with another image, if one was asked for.
    if let Some(dir) = std::env::var_os("A22X_CARRY") {
        fs::write(Path::new(&dir).join("global"), &lines).unwrap();
        fs::write(Path::new(&dir).join("patterns"), &patterns).unwrap();
    }
    stop(&f, last, &then);

    // A damaged `patterns` closes only the patterns; exact rules go on.
    let mut broken = patterns.clone();
    broken.extend_from_slice(b"starts\t+49\tbogus\t\n");
    fs::write(&pats, &broken).unwrap();
    let (m1, n1) = boot(&f);
    expect(bus, &n1, &global, &[BLOCK]);
    assert!(set(bus, &n1, &global, 1, ("starts", "+49", "reject", "")).is_err());
    let rv = expect(bus, &n1, &global, &[BLOCK]);
    set(bus, &n1, &global, rv, REMOVE).unwrap();
    assert!(fs::read(&pats).unwrap() == broken);
    assert_eq!(fs::read(&file).unwrap(), b"INCOMING-v1\n");
    stop(&f, m1, &n1);
    // A damaged `global` closes only the exact list; patterns go on.
    fs::write(&pats, &patterns).unwrap();
    fs::write(&file, b"INCOMING-v1\naddress\tMaple\tbogus\t\n").unwrap();
    let damaged = fs::read(&file).unwrap();
    let (m2, n2) = boot(&f);
    expect(bus, &n2, &global, &[starts, phrase]);
    let rv = expect(bus, &n2, &global, &[starts, phrase]);
    assert!(set(bus, &n2, &global, rv, BLOCK).is_err());
    let rv2 = set(bus, &n2, &global, rv, ("contains", "5550", "silence", "")).unwrap();
    assert!(rv2 > rv && fs::read(&file).unwrap() == damaged);
    stop(&f, m2, &n2);
    // A write cut off before the rename leaves only a partial file, which
    // the next start removes without touching either list.
    fs::write(&file, b"INCOMING-v1\naddress\tMaple\tsilence\tfilter\n").unwrap();
    let before = fs::read(&pats).unwrap();
    let cut = pats.with_file_name("patterns.new");
    files::put(&cut, b"PATTERNS-v1\nstarts\t+4", 0o600);
    let (m3, n3) = boot(&f);
    assert!(!cut.exists() && fs::read(&pats).unwrap() == before);
    expect(
        bus,
        &n3,
        &global,
        &[BLOCK, starts, phrase, ("contains", "5550", "silence", "")],
    );
    stop(&f, m3, &n3);
}

#[test]
fn standin_incoming_policy_old_service_reads_global() {
    super::isolated::run(
        "invoke::incoming_policy::standin_incoming_policy_old_service_reads_global",
        exercise_old_reads,
    );
}

/// Run only with `A22X_CARRY` naming the files an earlier run wrote, and with
/// the previous service image in `/fixture`. Without it, nothing is claimed.
fn exercise_old_reads() {
    let Some(dir) = std::env::var_os("A22X_CARRY") else {
        return;
    };
    let dir = Path::new(&dir);
    let f = fixture(753, true, None);
    let file = f.root.join(FILE);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o700)).unwrap();
    files::put(&file, &fs::read(dir.join("global")).unwrap(), 0o600);
    // The earlier service has never heard of this file.
    files::put(
        &file.with_file_name("patterns"),
        &fs::read(dir.join("patterns")).unwrap(),
        0o600,
    );
    let (mm, name) = boot(&f);
    let global = (Object::from(ROOT), 0);
    expect(&f.bus, &name, &global, &[BLOCK]);
    stop(&f, mm, &name);
}

fn exercise_epoch_and_restart() {
    let mut f = fixture(751, true, None);
    let global = (Object::from(ROOT), 0);
    let (mm, name) = boot(&f);
    let bus = &f.bus;
    let [first, second] = mobile(&f, &name);
    let rev = expect(bus, &name, &global, &[]);
    assert_eq!(expect(bus, &name, &first, &[]), rev);
    assert_eq!(expect(bus, &name, &second, &[]), rev);
    let bad = (Object::from(ROOT), first.1);
    assert!(set(bus, &name, &bad, rev, BLOCK).is_err());
    assert!(read(bus, MM, &global).is_err());
    assert!(set(bus, MM, &global, rev, BLOCK).is_err());
    let mut auto = request(&name, SET)
        .append3(global.0.clone(), 0u64, rev)
        .append1(BLOCK);
    auto.set_auto_start(true);
    assert!(bus.send_with_reply_and_block(auto, TIMEOUT).is_err());
    let bad_type = request(&name, GET).append2(global.0.clone(), 0u32);
    assert!(bus.send_with_reply_and_block(bad_type, TIMEOUT).is_err());
    let extra = request(&name, SET)
        .append3(global.0.clone(), 0u64, rev)
        .append2(BLOCK, true);
    assert!(bus.send_with_reply_and_block(extra, TIMEOUT).is_err());
    let no_item = request(&name, DECISION).append3(first.0.clone(), first.1, Object::from(ROOT));
    assert!(bus.send_with_reply_and_block(no_item, TIMEOUT).is_err());
    for row in [
        ("other", "Maple", "", "filter"),
        ("address", "", "ring", ""),
        ("withheld", "Maple", "silence", ""),
        ("unknown", "", "reject", "notify"),
        ("address", "Birch", "dial", ""),
        ("address", "Birch", "", "erase"),
        ("address", "Maple\tBirch", "", "filter"),
    ] {
        assert!(set(bus, &name, &global, rev, row).is_err());
    }
    assert_eq!(expect(bus, &name, &global, &[]), rev);
    let rev2 = set(bus, &name, &global, rev, BLOCK).unwrap();
    assert!(rev2 > rev);
    assert!(set(bus, &name, &global, rev, REMOVE).is_err());
    let file = f.root.join(FILE);
    let saved = fs::read(&file).unwrap();
    assert_eq!(file.metadata().unwrap().mode() & 0o7777, 0o600);
    assert_eq!(
        file.parent().unwrap().metadata().unwrap().mode() & 0o7777,
        0o700
    );
    let rev3 = set(bus, &name, &second, rev2, ALLOW).unwrap();
    let local = ("address", "Birch", "reject", "");
    let rev4 = set(bus, &name, &first, rev3, local).unwrap();
    assert_eq!(expect(bus, &name, &global, &[BLOCK]), rev4);
    assert_eq!(expect(bus, &name, &first, &[local]), rev4);
    assert_eq!(expect(bus, &name, &second, &[ALLOW]), rev4);
    assert!(fs::read(&file).unwrap() == saved);
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);

    // Independent desktop client, same approved account and manager instance.
    let other = Connection::new_address(&format!("unix:path={}/bus", f.root.display())).unwrap();
    assert_eq!(expect(&other, &name, &second, &[ALLOW]), rev4);
    assert!(set(&other, &name, &first, rev3, REMOVE).is_err());
    drop(other);

    files::locked(&f.root);
    let at = Instant::now();
    while read(bus, &name, &second).is_ok() {
        assert!(at.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(20));
    }
    assert!(set(bus, &name, &second, rev4, ALLOW).is_err());
    files::replace(&f.root);
    let at = Instant::now();
    let fresh = loop {
        let reply = bus
            .send_with_reply_and_block(request(&name, "GetMobileLines"), TIMEOUT)
            .unwrap();
        let (_, lines): (u32, Lines) = reply.read2().unwrap();
        if let Some(row) = lines.get(&second.0).filter(|row| row.2 > second.1) {
            break (second.0.clone(), row.2);
        }
        assert!(at.elapsed() < TIMEOUT);
        thread::sleep(Duration::from_millis(20));
    };
    assert!(read(bus, &name, &second).is_err());
    assert!(set(bus, &name, &second, rev4, ALLOW).is_err());
    expect(bus, &name, &fresh, &[]);
    expect(bus, &name, &first, &[local]);
    expect(bus, &name, &global, &[BLOCK]);
    assert!(snapshot(bus).1.is_empty());
    quiet(&mut f.reader);
    assert!(pending(&f.root).is_empty());
    stop(&f, mm, &name);

    // An abandoned, uncommitted candidate must not replace the saved file.
    let partial = file.with_file_name("global.new");
    files::put(&partial, b"partial", 0o600);
    let (again, now) = boot(&f);
    assert!(now != name);
    assert!(read(bus, &name, &global).is_err());
    assert!(set(bus, &name, &first, rev4, local).is_err());
    assert!(!partial.exists() && fs::read(&file).unwrap() == saved);
    let loaded = expect(bus, &now, &global, &[BLOCK]);
    for scope in mobile(&f, &now) {
        expect(bus, &now, &scope, &[]);
    }
    let removed = set(bus, &now, &global, loaded, REMOVE).unwrap();
    assert_eq!(expect(bus, &now, &global, &[]), removed);
    stop(&f, again, &now);
    let (_last, end) = boot(&f);
    expect(bus, &end, &global, &[]);
    assert!(snapshot(bus).1.is_empty());
    quiet(&mut f.reader);
    assert!(pending(&f.root).is_empty());
}

#[test]
fn standin_incoming_policy_storage_refusals() {
    super::isolated::run(
        "invoke::incoming_policy::standin_incoming_policy_storage_refusals",
        exercise_storage_refusals,
    );
}

fn exercise_storage_refusals() {
    for case in 0..6 {
        let mut f = fixture(760 + case, true, None);
        let path = f.root.join(FILE);
        let outside = f.root.join("unrelated");
        files::private(path.parent().unwrap());
        let valid = b"INCOMING-v1\naddress\tMaple\tsilence\tfilter\n";
        match case {
            0 => files::put(&path, b"partial", 0o600),
            1 => files::put(&path, valid, 0o644),
            2 => {
                files::put(&outside, valid, 0o600);
                symlink(&outside, &path).unwrap();
            }
            3 => {
                files::put(&outside, valid, 0o600);
                fs::hard_link(&outside, &path).unwrap();
            }
            4 => files::put(
                &path,
                b"INCOMING-v1\naddress\tMaple\tsilence\tfilter\naddress\tMaple\tsilence\tfilter\n",
                0o600,
            ),
            _ => files::put(&path, &vec![b'X'; 400 * 1024], 0o600),
        }
        let prior = fs::read(&path).unwrap();
        let (_mm, name) = boot(&f);
        let global = (Object::from(ROOT), 0);
        // Only the exact list is closed: it lists nothing and refuses edits,
        // while the pattern list, which is intact, stays open.
        assert!(read(&f.bus, &name, &global).unwrap().1.is_empty());
        assert!(set(&f.bus, &name, &global, 1, REMOVE).is_err());
        assert!(set(&f.bus, &name, &global, 1, BLOCK).is_err());
        let lines = mobile(&f, &name);
        assert!(read(&f.bus, &name, &lines[0]).unwrap().1.is_empty());
        assert!(set(&f.bus, &name, &lines[0], 1, ALLOW).is_err());
        assert!(fs::read(&path).unwrap() == prior);
        assert!(snapshot(&f.bus).1.is_empty());
        quiet(&mut f.reader);
    }
}
