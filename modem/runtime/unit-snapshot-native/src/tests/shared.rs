// SPDX-License-Identifier: GPL-2.0-or-later
//! Fedora's type-wide 10-timeout-abort.conf, which systemd lists on every
//! service, ordered by file name among our own drop-ins.
use super::*;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

const FEDORA: &str = "/usr/lib/systemd/system/service.d/10-timeout-abort.conf";
const FEDORA_TEXT: &[u8] = b"# This file is part of the systemd package.\n\
#\n\
[Service]\n\
TimeoutStopFailureMode=abort\n";

/// systemd lists `paths` on every one of the three units, ours included.
fn listing(paths: &'static [&'static str]) -> Edit<impl Fn(&Message, Message) -> Result<Message>> {
    Edit(Mock::default(), move |m: &Message, r: Message| {
        if m.member().as_deref() == Some("Get")
            && m.read2::<&str, &str>()
                .is_ok_and(|(_, n)| n == "DropInPaths")
        {
            let ours = m.path().unwrap() == path(MM);
            let list: Vec<&str> = paths
                .iter()
                .copied()
                .filter(|p| ours || *p != DROP_IN)
                .collect();
            return Ok(prop(m, list));
        }
        Ok(r)
    })
}

fn digest(snap: &Snapshot) -> a22x_admission_native::Digest {
    let m = snap.manager();
    let a = snap.adapter();
    R1Host {
        manager: m,
        adapter: a,
        store: snap.store(),
        condition: snap.condition(),
        prevent_exit: snap.prevent_exit(),
        ..reference::r1(false)
    }
    .before_selection(m.dispatch_hash, a.ready_hash)
    .unwrap()
}

#[test]
fn a_verified_type_wide_drop_in_is_ignored_anywhere_in_the_list() {
    let plain = Tree::populated();
    let bus = Mock::default();
    let expected = digest(&Snapshot::sample(&Bus::new(&bus), plain.files()).unwrap());
    let t = Tree::populated();
    t.put(FEDORA, FEDORA_TEXT, 0o644);
    t.put("/etc/systemd/system/service.d/zz.conf", b"[Unit]\n", 0o444);
    for paths in [
        &[DROP_IN, FEDORA][..],
        &[FEDORA, DROP_IN],
        &[DROP_IN, FEDORA, "/etc/systemd/system/service.d/zz.conf"],
    ] {
        let paths: &'static [&'static str] = Box::leak(paths.to_vec().into_boxed_slice());
        let mock = listing(paths);
        let snap = Snapshot::sample(&Bus::new(&mock), t.files()).unwrap();
        // The views carry only our own drop-ins; no pin or digest changes.
        assert_eq!(snap.manager().unit.drop_ins, DROP_IN);
        assert_eq!(
            snap.manager().drop_in_hash,
            a22x_admission_native::R1_DROP_IN
        );
        assert_eq!(snap.adapter().unit.drop_ins, "");
        assert_eq!(snap.store().unit.drop_ins, "");
        assert_eq!(digest(&snap), expected, "{paths:?}");
    }
}

#[test]
fn any_other_drop_in_or_an_unverified_file_still_refuses() {
    let error = |t: &Tree, paths: &'static [&'static str]| {
        Snapshot::sample(&Bus::new(&listing(paths)), t.files()).err()
    };
    let t = Tree::populated();
    t.put(FEDORA, FEDORA_TEXT, 0o644);
    // Places: a prefix directory aimed at our names, another unit's or
    // our unit's directory elsewhere, a directory systemd does not read.
    for paths in [
        &[
            DROP_IN,
            "/usr/lib/systemd/system/a22x-.service.d/10-timeout-abort.conf",
        ][..],
        &[
            DROP_IN,
            "/usr/lib/systemd/system/a22x-modemd.service.d/x.conf",
        ],
        &[DROP_IN, "/opt/service.d/10-timeout-abort.conf"],
        &[DROP_IN, "/usr/lib/systemd/system/service.d/x.txt"],
        &[FEDORA],
        &[DROP_IN, DROP_IN, FEDORA],
    ] {
        assert_eq!(error(&t, paths), Some("unit-definition"), "{paths:?}");
    }
    let listed: &'static [&'static str] = &[DROP_IN, FEDORA];
    // Contents beyond the reviewed keys.
    for text in [
        &b"[Service]\nExecStartPre=/bin/true\n"[..],
        b"[Service]\nEnvironment=LD_PRELOAD=/x.so\n",
        b"[Service]\nUser=nobody\n",
        b"[Install]\nWantedBy=multi-user.target\n",
        b"[Service]\nTimeoutStopFailureMode=abort \\\nExecStartPre=/bin/true\n",
        b"[Service]\nTimeoutStopFailureMode=ab\xffort\n",
    ] {
        let t = Tree::populated();
        t.put(FEDORA, text, 0o644);
        assert_eq!(error(&t, listed), Some("unit-shared-drop-in"));
    }
    let t = Tree::populated();
    let mut long = b"[Service]\nTimeoutStopFailureMode=abort\n".to_vec();
    long.resize(4097, b'#');
    t.put(FEDORA, &long, 0o644);
    assert_eq!(error(&t, listed), Some("unit-file"));
    // Missing, group-writable, a symlink, a hard link, a writable parent.
    let t = Tree::populated();
    assert_eq!(error(&t, listed), Some("unit-shared-drop-in"));
    t.put(FEDORA, FEDORA_TEXT, 0o664);
    assert_eq!(error(&t, listed), Some("unit-file"));
    let t = Tree::populated();
    t.put("/usr/lib/systemd/system/real.conf", FEDORA_TEXT, 0o644);
    fs::create_dir_all(t.path("/usr/lib/systemd/system/service.d")).unwrap();
    symlink("../real.conf", t.path(FEDORA)).unwrap();
    assert_eq!(error(&t, listed), Some("unit-file"));
    let t = Tree::populated();
    t.put(FEDORA, FEDORA_TEXT, 0o644);
    fs::hard_link(t.path(FEDORA), t.path("/usr/lib/systemd/system/copy.conf")).unwrap();
    assert_eq!(error(&t, listed), Some("unit-file"));
    let t = Tree::populated();
    t.put(FEDORA, FEDORA_TEXT, 0o644);
    let dir = t.path("/usr/lib/systemd/system/service.d");
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(error(&t, listed), Some("unit-parent"));
}

#[test]
fn a_changed_type_wide_drop_in_refuses_at_recheck() {
    let t = Tree::populated();
    t.put(FEDORA, FEDORA_TEXT, 0o644);
    let n = std::cell::Cell::new(0);
    let inner = listing(&[DROP_IN, FEDORA]);
    let mock = Edit(Mock::default(), |m: &Message, r: Message| {
        if m.member().as_deref() == Some("GetUnit") {
            n.set(n.get() + 1);
            if n.get() == 4 {
                t.put(FEDORA, b"[Service]\nTimeoutStopFailureMode=kill\n", 0o644);
            }
        }
        (inner.1)(m, r)
    });
    assert_eq!(
        Snapshot::sample(&Bus::new(&mock), t.files()).err(),
        Some("unit-tree-changed")
    );
}
