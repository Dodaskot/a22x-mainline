// SPDX-License-Identifier: MIT
use super::*;
use a22x_profile_service::{Card, Cut, File as Input, Receipt};
use std::os::unix::fs::{symlink, MetadataExt};

const LOOKUP: &str = "run/a22x-secondary-lookup-1000000000-1-3";
const PAIR_PATH: &str = "run/a22x-secondary-pair-1000000000-1-3";
const ATTACH: &str = "run/a22x-secondary-attach-1000000000-1-3";

fn lookup(f: &Files) -> Lookup {
    journal::lookup(&f.storage.run, OWNER, KEY).unwrap()
}
fn claim(f: &Files, serial: u64, kind: Effect) -> Outcome {
    journal::reserve(&f.storage.run, OWNER, KEY, serial, kind).unwrap()
}
fn cut(i: u32) -> Cut {
    let c = Card {
        epoch: 1,
        boundary: 1,
        card_event: 3,
        card_ns: SEC,
        status: 2,
    };
    let r = Receipt {
        serial: 1 + u64::from(i & 128 != 0),
        phase: 2 + (i & 3) as u8,
        event: if i & 4 != 0 { 0 } else { 11 },
    };
    Cut {
        run: SEC,
        source: 2 * SEC + u64::from(i & 256 != 0),
        control: 2 + u32::from(i & 512 != 0),
        head: 9 + ((i >> 3) & 15),
        cards: [c; 2],
        receipts: [r; 2],
        ps: 2,
        ps_event: 5,
    }
}

#[test]
fn python_marker_bytes_permissions_and_restore() {
    let t = Fixture::new();
    let f = t.files();
    assert!(matches!(lookup(&f), Lookup::Absent));
    assert_eq!(claim(&f, 2, Effect::ClaimLookup), Outcome::Confirmed);
    assert!(matches!(lookup(&f), Lookup::Unpaired));
    assert_eq!(claim(&f, 3, Effect::ClaimLookup), Outcome::Rejected);
    assert_eq!(claim(&f, 4, Effect::ClaimPair(PAIR)), Outcome::Confirmed);
    assert!(matches!(lookup(&f),Lookup::Existing(p) if p==PAIR));
    assert_eq!(claim(&f, 5, Effect::ClaimAttach), Outcome::Confirmed);
    assert_eq!(claim(&f, 6, Effect::ClaimAttach), Outcome::Rejected);
    let mut counts = [0usize; 3];
    for line in reference().lines() {
        let mut fields = line.split_ascii_whitespace();
        match fields.next().unwrap() {
            "J" => {
                let serial = match fields.next().unwrap() {
                    "lookup" => 2u64,
                    "pair" => 4,
                    "attach" => 5,
                    _ => panic!(),
                };
                let leaf = fields.next().unwrap();
                let path = t.path("run").join(leaf);
                assert_eq!(fs::metadata(&path).unwrap().mode(), libc::S_IFREG | 0o600);
                let bytes = fs::read(path).unwrap();
                let expected = fields.next().unwrap();
                if expected == "-" {
                    assert!(bytes.is_empty());
                } else {
                    use std::fmt::Write;
                    let mut hex = String::new();
                    for b in bytes {
                        write!(hex, "{b:02x}").unwrap();
                    }
                    assert_eq!(hex, expected);
                }
                let receipt = t.path("run").join(format!("{leaf}.owner-v1"));
                assert_eq!(
                    fs::metadata(&receipt).unwrap().mode(),
                    libc::S_IFREG | 0o600
                );
                assert_eq!(
                    fs::read(receipt).unwrap(),
                    [SEC, 1, 3, 1, serial]
                        .into_iter()
                        .flat_map(u64::to_le_bytes)
                        .collect::<Vec<_>>()
                );
                counts[0] += 1;
            }
            "M" => {
                let m = fields.next().unwrap().parse::<u32>().unwrap();
                assert_eq!(counts[1], m as usize);
                mode(&t.path(PAIR_PATH), m);
                let expected = fields.next().unwrap() == "1";
                assert_eq!(
                    matches!(lookup(&f), Lookup::Existing(_)),
                    expected,
                    "mode {m:o}"
                );
                counts[1] += 1;
                if m == 0o7777 {
                    mode(&t.path(PAIR_PATH), 0o600)
                }
            }
            "R" => {
                let i = fields.next().unwrap().parse::<u32>().unwrap();
                assert_eq!(counts[2], i as usize);
                let expected = fields.next().unwrap() == "1";
                let Lookup::Existing(value) = lookup(&f) else {
                    panic!()
                };
                assert_eq!(value.matches(cut(i)), expected, "restore {i}");
                counts[2] += 1;
            }
            "N" => (),
            _ => panic!(),
        }
    }
    assert_eq!(counts, [3, 4096, 1024]);
}

#[test]
fn permissions_and_immutable_input_sources() {
    let t = Fixture::new();
    let uid = sys::Owner::test();
    if uid.uid != 0 || uid.gid != 0 {
        assert!(Files::open(t.config()).is_err());
    }
    for (name, original, bad) in [
        ("policy", 0o700, 0o770),
        ("db/serviceproviders.xml", 0o644, 0o664),
        ("policy/index", 0o600, 0o640),
    ] {
        mode(&t.path(name), bad);
        assert!(Files::open_as(t.config(), uid).is_err());
        mode(&t.path(name), original);
    }
    let mut c = t.config();
    c.data = Some(
        File::options()
            .read(true)
            .write(true)
            .open(t.path("policy/index"))
            .unwrap(),
    );
    assert!(Files::open_as(c, uid).is_err());
    let mut c = t.config();
    c.data = None;
    assert!(Files::open_as(c, uid).is_ok());
    let index = t.path("policy/index");
    write(&index, 0o600, b"{}");
    assert!(Files::open_as(t.config(), uid).is_ok()); // legacy empty dictionary
    write(&index, 0o600, b"{");
    assert!(Files::open_as(t.config(), uid).is_err());
    write(&index, 0o600, DATA);
    let mut f = t.files();
    let before = f.snapshot(OWNER, clock(NOW)).unwrap();
    assert!(before.data_enabled && !before.inputs.override_exists && !before.attach_exists);
    assert!(matches!(
        before.inputs.initial,
        Input::ObservedInitial { bytes: None, .. }
    ));
    assert!(matches!(before.inputs.data, Input::Bytes(DATA)));
    write(&t.path("policy/initial-apns.json"), 0o600, INITIAL);
    write(&t.path("run/a22x-data-off"), 0o600, &[]);
    symlink("missing", t.path("policy/apn")).unwrap();
    let after = f.snapshot(OWNER, clock(NOW)).unwrap();
    assert!(!after.data_enabled && after.inputs.override_exists);
    assert!(matches!(
        after.inputs.initial,
        Input::ObservedInitial {
            bytes: Some(INITIAL),
            ..
        }
    ));
    mode(&t.path("policy/initial-apns.json"), 0o640);
    assert!(f.snapshot(OWNER, clock(NOW)).is_err());
    fs::remove_file(t.path("policy/initial-apns.json")).unwrap();
    assert!(matches!(
        f.snapshot(OWNER, clock(NOW)).unwrap().inputs.initial,
        Input::ObservedInitial { bytes: None, .. }
    ));
    write(&t.path("db/fresh.xml"), 0o644, ANDROID);
    fs::rename(t.path("db/fresh.xml"), t.path("db/apns-conf.xml")).unwrap();
    assert!(f.snapshot(OWNER, clock(NOW)).is_err());
    let mut f = t.files();
    write(&index, 0o600, b"{}");
    assert!(f.snapshot(OWNER, clock(NOW)).is_err());
}

#[test]
fn explicit_apn_preserves_case_and_rechecks_the_current_policy() {
    let t = Fixture::new();
    let path = t.path("policy/apn");
    let mut files = t.files();
    assert!(matches!(files.explicit_apn(), Ok(None)));
    let mut previous = files.inputs().unwrap().0.initial.revision().unwrap();
    for (row, kind, expected) in [
        ("ip Network.test\n", 2, "Network.test"),
        (" ipv6\tMixed-Case.Example\r\n", 5, "Mixed-Case.Example"),
        ("ipv4v6 Data.test", 6, "Data.test"),
    ] {
        let fresh = t.path("policy/fresh");
        write(&fresh, 0o600, row.as_bytes());
        fs::rename(fresh, &path).unwrap();
        let selected = files.explicit_apn().unwrap().unwrap();
        assert!(selected.0 == kind && selected.1 == expected);
        assert!(previous.upgrade().is_none());
        let inputs = files.inputs().unwrap().0;
        assert!(inputs.override_exists && inputs.indexed("00101").is_none());
        assert!(inputs.select("00101", true).body.is_none());
        previous = inputs.initial.revision().unwrap();
        assert!(files.explicit_apn().unwrap().unwrap() == selected);
        assert!(previous.upgrade().is_some());
        assert!(fs::read(&path).unwrap() == row.as_bytes());
    }
}

#[test]
fn present_invalid_apn_never_becomes_an_automatic_choice() {
    let t = Fixture::new();
    let path = t.path("policy/apn");
    let mut files = t.files();
    for row in [
        b"".as_slice(),
        b"ip",
        b"IP Data.test",
        b"ip bad..test",
        b"ip -bad.test",
        b"ip Data.test - -",
        b"ip Data.test\nextra",
        b"ip\x1cData.test",
        b"ip Data.test\0",
        b"ipv6 \xff",
        &[b' '; 129],
    ] {
        write(&path, 0o600, row);
        assert!(files.explicit_apn().is_err());
        let inputs = files.inputs().unwrap().0;
        assert!(inputs.override_exists && inputs.indexed("00101").is_none());
    }
    write(&path, 0o400, b"ip Data.test");
    assert!(matches!(files.explicit_apn(), Err(Error::Rejected)));
    fs::rename(&path, t.path("policy/link-target")).unwrap();
    symlink("link-target", &path).unwrap();
    assert!(matches!(files.explicit_apn(), Err(Error::Rejected)));
    assert!(files.inputs().unwrap().0.override_exists);
}

#[test]
fn reload_initial_and_rollback_give_fresh_revisions_on_the_same_card() {
    let t = Fixture::new();
    let mut files = t.files();
    let path = t.path("policy/initial-apns.json");
    let initial = files.snapshot(OWNER, clock(NOW)).unwrap().inputs;
    let original = initial.initial.revision().unwrap();
    let data = initial.select("00101", true).body.unwrap();
    let same = files.inputs().unwrap().0;
    assert!(same.initial.confirms(Some(&original)));
    assert!(same.select("001010", true).body.is_none());

    write(&path, 0o600, INITIAL);
    let updated = files.inputs().unwrap().0;
    let changed = updated.initial.revision().unwrap();
    let attach = updated.select("00101", true).body.unwrap();
    assert_ne!(data, attach);
    assert_eq!(&attach[4..15], b"attach.test");
    assert!(original.upgrade().is_none());
    assert!(!updated.initial.confirms(Some(&original)));
    assert!(updated.select("001010", true).apn.is_none());

    fs::rename(&path, t.path("policy/parked")).unwrap();
    let back = files.snapshot(OWNER, clock(NOW)).unwrap().inputs;
    assert_eq!(back.select("00101", true).body.unwrap(), data);
    assert!(!back.initial.confirms(Some(&original)));
    assert!(!back.initial.confirms(Some(&changed)));
    fs::rename(t.path("policy/parked"), &path).unwrap();
    let restored = files.inputs().unwrap().0;
    assert_eq!(restored.select("00101", true).body.unwrap(), attach);
    assert!(!restored.initial.confirms(Some(&changed)));
    let prior = restored.initial.revision().unwrap();
    mode(&path, 0o640);
    assert!(files.inputs().is_err());
    assert!(prior.upgrade().is_none());
    mode(&path, 0o600);
    assert!(!files.inputs().unwrap().0.initial.confirms(Some(&prior)));
}

#[test]
fn identical_catalogues_never_share_a_seal_between_files_owners() {
    use std::sync::{Arc, Weak};
    let t = Fixture::new();
    let mut first = t.files();
    let mut other = t.files();
    let seal = |f: &mut Files| {
        f.with_catalogues(|mbpi, android, id| {
            assert_eq!(mbpi, MBPI);
            assert_eq!(android, ANDROID);
            Arc::downgrade(id)
        })
        .unwrap()
    };
    let previous = seal(&mut first);
    let independent = seal(&mut other);
    assert!(Weak::ptr_eq(&previous, &seal(&mut first)));
    assert!(!Weak::ptr_eq(&previous, &independent));
    let path = t.path("policy/initial-apns.json");
    write(&path, 0o640, INITIAL);
    assert!(first.with_catalogues::<()>(|_, _, _| panic!()).is_err());
    assert!(previous.upgrade().is_none());
    mode(&path, 0o600);
    assert!(!Weak::ptr_eq(&previous, &seal(&mut first)));
    assert!(Weak::ptr_eq(&independent, &seal(&mut other)));
    drop(other);
    assert!(independent.upgrade().is_none());
}

#[test]
fn reject_catalogue_change_while_constructing_a_plan() {
    let t = Fixture::new();
    let mut files = t.files();
    let mut consulted = None;
    let result = files.with_catalogues(|_, _, seal| {
        consulted = Some(std::sync::Arc::downgrade(seal));
        write(&t.path("db/apns-conf.xml"), 0o644, b"<apns/>");
    });
    assert!(matches!(result, Err(Error::Stale)));
    assert!(consulted.unwrap().upgrade().is_none());
    write(&t.path("db/apns-conf.xml"), 0o644, ANDROID);
    assert!(matches!(files.inputs(), Err(Error::Stale)));
}

#[test]
fn same_card_reloads_changed_and_restored_data_only_under_new_file_admission() {
    let t = Fixture::new();
    let mut first = t.files();
    let before = first.snapshot(OWNER, clock(NOW)).unwrap().inputs;
    let original = before.initial.revision().unwrap();
    let data = before.select("00101", true).body.unwrap();
    let path = t.path("policy/index");
    write(
        &path,
        0o600,
        br#"{"data_profiles_v1":{"00101":["ipv4v6","newlong.test"],"001010":null}}"#,
    );
    assert!(matches!(first.inputs(), Err(Error::Stale)));
    assert!(original.upgrade().is_none());
    let mut next = t.files();
    let updated = next.snapshot(OWNER, clock(NOW)).unwrap().inputs;
    let changed = updated.initial.revision().unwrap();
    let current = updated.select("00101", true).body.unwrap();
    assert_ne!(data, current);
    assert_eq!(&current[4..16], b"newlong.test");
    assert!(updated.select("001010", true).apn.is_none());
    write(&path, 0o600, DATA);
    assert!(matches!(first.inputs(), Err(Error::Stale)));
    assert!(matches!(next.inputs(), Err(Error::Stale)));
    assert!(changed.upgrade().is_none());
    let mut last = t.files();
    let back = last.snapshot(OWNER, clock(NOW)).unwrap().inputs;
    assert_eq!(back.select("00101", true).body.unwrap(), data);
    assert!(!back.initial.confirms(Some(&original)));
    assert!(!back.initial.confirms(Some(&changed)));
}

#[test]
fn sealed_catalogue_replacement_is_terminal_for_the_open_storage() {
    for (name, bytes) in [
        ("db/apns-conf.xml", ANDROID),
        ("db/serviceproviders.xml", MBPI),
    ] {
        let t = Fixture::new();
        let mut files = t.files();
        let prior = files.inputs().unwrap().0.initial.revision().unwrap();
        fs::rename(t.path(name), t.path("db/parked")).unwrap();
        write(&t.path(name), 0o644, bytes);
        assert!(matches!(files.inputs(), Err(Error::Stale)));
        assert!(prior.upgrade().is_none());
        fs::rename(t.path("db/parked"), t.path(name)).unwrap();
        assert!(matches!(files.inputs(), Err(Error::Stale)));
        let mut next = t.files();
        assert!(!next.inputs().unwrap().0.initial.confirms(Some(&prior)));
    }
}

#[test]
fn bad_size_links_and_directory_modes_fail_closed() {
    let t = Fixture::new();
    let initial = t.path("policy/initial-apns.json");
    for len in [0, 65537] {
        write(&initial, 0o600, &vec![b' '; len]);
        assert!(Files::open_as(t.config(), sys::Owner::test()).is_err());
    }
    fs::remove_file(&initial).unwrap();
    symlink("index", &initial).unwrap();
    assert!(Files::open_as(t.config(), sys::Owner::test()).is_err());
    fs::remove_file(&initial).unwrap();
    fs::hard_link(t.path("policy/index"), &initial).unwrap();
    assert!(Files::open_as(t.config(), sys::Owner::test()).is_err());
    fs::remove_file(&initial).unwrap();
    let mut f = t.files();
    mode(&t.path("run"), 0o750);
    assert!(f.snapshot(OWNER, clock(NOW)).is_err());
}

#[test]
fn incomplete_journal_is_a_barrier_legacy_pair_is_recovered() {
    let t = Fixture::new();
    let f = t.files();
    let marker = t.path(LOOKUP);
    let pair = t.path(PAIR_PATH);
    let receipt = t.path(&format!("{LOOKUP}.owner-v1"));
    write(&receipt, 0o600, &[]);
    assert_eq!(claim(&f, 1, Effect::ClaimLookup), Outcome::Rejected);
    assert!(matches!(lookup(&f), Lookup::Unpaired));
    fs::remove_file(&receipt).unwrap();
    write(&marker, 0o600, &[]);
    for raw in [&[][..], &[0; 31], &[0; 33]] {
        write(&pair, 0o600, raw);
        assert!(matches!(lookup(&f), Lookup::Unpaired));
    }
    write(&pair, 0o600, &PAIR.encode());
    assert!(matches!(lookup(&f),Lookup::Existing(p) if p==PAIR));
    let hard = t.path("run/other");
    fs::hard_link(&pair, &hard).unwrap();
    assert!(matches!(lookup(&f), Lookup::Unpaired));
    fs::remove_file(hard).unwrap();
    write(&receipt, 0o600, &[0; 40]);
    assert!(matches!(lookup(&f), Lookup::Unpaired));
    fs::remove_file(marker).unwrap();
    symlink("missing", t.path(LOOKUP)).unwrap();
    assert_eq!(claim(&f, 2, Effect::ClaimLookup), Outcome::Rejected);
    assert!(matches!(lookup(&f), Lookup::Unpaired));
    let t = Fixture::new();
    let f = t.files();
    write(&t.path(ATTACH), 0o600, &[]);
    // The lookup only reads. Attach itself stays spent for this card.
    assert_eq!(claim(&f, 1, Effect::ClaimLookup), Outcome::Confirmed);
    assert_eq!(claim(&f, 2, Effect::ClaimPair(PAIR)), Outcome::Confirmed);
    assert_eq!(claim(&f, 3, Effect::ClaimAttach), Outcome::Rejected);
}

#[test]
fn a_finished_lookup_can_be_forgotten_without_the_attach_marker() {
    let t = Fixture::new();
    let f = t.files();
    assert_eq!(claim(&f, 1, Effect::ClaimLookup), Outcome::Confirmed);
    assert_eq!(claim(&f, 2, Effect::ClaimPair(PAIR)), Outcome::Confirmed);
    assert_eq!(claim(&f, 3, Effect::ClaimAttach), Outcome::Confirmed);
    journal::forget(&f.storage.run, KEY).unwrap();
    assert!(matches!(lookup(&f), Lookup::Absent));
    assert!(t.path(ATTACH).exists());
    assert_eq!(claim(&f, 4, Effect::ClaimAttach), Outcome::Rejected);
}

#[test]
fn serial_generation_and_ordinal_witnesses() {
    let t = Fixture::new();
    let mut f = t.files();
    assert!(f.bind(OWNER).is_err());
    assert!(f.select_card(OWNER, CardKey { epoch: 2, ..KEY }).is_err());
    assert!(f.snapshot(OWNER, clock(SEC - 1)).is_err());
    assert!(f.snapshot(OWNER, clock(NOW)).is_ok());
    assert!(f.snapshot(OWNER, clock(NOW - 1)).is_err());
    assert_eq!(claim(&f, 5, Effect::ClaimLookup), Outcome::Confirmed);
    assert_eq!(claim(&f, 4, Effect::ClaimPair(PAIR)), Outcome::Rejected);
    assert_eq!(claim(&f, 6, Effect::ClaimPair(PAIR)), Outcome::Confirmed);
    let next = Binding {
        generation: 2,
        ..OWNER
    };
    assert!(f.interrupt(next).is_err());
    f.interrupt(OWNER).unwrap();
    assert!(f.bind(OWNER).is_err());
    f.bind(next).unwrap();
    f.select_card(next, KEY).unwrap();
    assert!(matches!(
        f.snapshot(next, clock(NOW)).unwrap().lookup,
        Lookup::Unpaired
    ));
    assert!(matches!(lookup(&t.files()),Lookup::Existing(p) if p==PAIR));
}

#[test]
fn concurrent_reservation_has_one_winner() {
    let t = Fixture::new();
    let a = t.files();
    let b = t.files();
    let gate = std::sync::Barrier::new(2);
    let run = |dir: &sys::Dir| {
        gate.wait();
        journal::reserve(dir, OWNER, KEY, 1, Effect::ClaimLookup).unwrap()
    };
    let mut outcomes = std::thread::scope(|s| {
        let one = s.spawn(|| run(&a.storage.run));
        let other = s.spawn(|| run(&b.storage.run));
        [one.join().unwrap(), other.join().unwrap()]
    });
    if outcomes[0] == Outcome::Rejected {
        outcomes.reverse();
    }
    assert_eq!(outcomes, [Outcome::Confirmed, Outcome::Rejected]);
    assert!(matches!(lookup(&a), Lookup::Unpaired));
}

const AUTO: &[u8] = b"common-internet-v1\n";

fn automatic_fixture() -> Fixture {
    let t = Fixture::new();
    write(
        &t.path("db/serviceproviders.xml"),
        0o644,
        br#"<!DOCTYPE serviceproviders SYSTEM "serviceproviders.2.dtd">
    <serviceproviders><country><provider><gsm>
      <network-id mcc="001" mnc="01"/>
      <network-id mcc="001" mnc="02"/>
      <apn value="attach.test"><usage type="internet"/></apn>
    </gsm></provider></country></serviceproviders>"#,
    );
    write(
        &t.path("db/apns-conf.xml"),
        0o644,
        br#"<apns>
      <apn mcc="001" mnc="01" apn="attach.test" type="default,supl"/>
      <apn mcc="001" mnc="02" apn="attach.test" type="default,supl"/>
    </apns>"#,
    );
    write(
        &t.path("policy/index"),
        0o600,
        br#"{"data_profiles_v1":{"00101":null,"00102":["ipv4v6","other.test"]}}"#,
    );
    t
}

#[test]
fn opt_in_resolves_only_unselected_rows_and_invalidates_witnesses() {
    let t = automatic_fixture();
    let policy = t.path("policy/data-catalogue");
    let mut files = t.files();
    let off = files.inputs().unwrap().0;
    assert!(off.indexed("00101").is_none());
    assert!(off.select("00101", true).body.is_none());
    let before = off.initial.revision().unwrap();
    write(&policy, 0o600, AUTO);
    let current = files.inputs().unwrap().0;
    assert!(!current.initial.confirms(Some(&before)));
    for (home, name) in [
        ("00101", "attach.test"),
        ("00102", "other.test"),
        ("00101", "attach.test"),
    ] {
        let a = current.indexed(home).unwrap();
        assert_eq!(a.fields().1, name);
        assert!(a.fields().2.is_empty() && a.fields().3.is_empty());
        let selected = current.select(home, true);
        assert_eq!(selected.apn.unwrap().fields(), a.fields());
        assert!(selected.body.is_some());
    }
    assert!(current.indexed("00103").is_none());
    let prepared = current.initial.revision().unwrap();
    assert!(files.inputs().unwrap().0.initial.confirms(Some(&prepared)));
    let manual = t.path("policy/apn");
    write(&manual, 0o600, b"ip explicit.test\n");
    let now = files.inputs().unwrap().0;
    assert!(now.override_exists && !now.initial.confirms(Some(&prepared)));
    assert!(now.indexed("00101").is_none() && now.select("00101", true).body.is_none());
    fs::remove_file(manual).unwrap();
    let again = files.inputs().unwrap().0;
    assert!(again.indexed("00101").is_some() && !again.initial.confirms(Some(&prepared)));
    let previous = again.initial.revision().unwrap();
    fs::remove_file(policy).unwrap();
    let off = files.inputs().unwrap().0;
    assert!(!off.initial.confirms(Some(&previous)));
    assert!(off.indexed("00101").is_none());
}

#[test]
fn invalid_opt_in_never_enables_a_lookup_or_reuses_the_old_revision() {
    let t = automatic_fixture();
    let policy = t.path("policy/data-catalogue");
    write(&policy, 0o600, AUTO);
    let mut files = t.files();
    for (perm, body) in [
        (0o644, AUTO),
        (0o600, b"unknown\n".as_slice()),
        (0o600, &AUTO[1..]),
    ] {
        let prior = files.inputs().unwrap().0.initial.revision().unwrap();
        write(&policy, perm, body);
        assert!(files.inputs().is_err());
        write(&policy, 0o600, AUTO);
        assert!(!files.inputs().unwrap().0.initial.confirms(Some(&prior)));
    }
    fs::remove_file(&policy).unwrap();
    symlink(t.path("policy/index"), &policy).unwrap();
    assert!(files.inputs().is_err());
    fs::remove_file(policy).unwrap();
    assert!(files.inputs().unwrap().0.indexed("00101").is_none());
}

#[test]
fn sealed_input_change_revokes_the_common_directory() {
    let t = automatic_fixture();
    write(&t.path("policy/data-catalogue"), 0o600, AUTO);
    let mut files = t.files();
    assert!(files.inputs().unwrap().0.indexed("00101").is_some());
    let path = t.path("db/apns-conf.xml");
    let original = fs::read(&path).unwrap();
    write(&path, 0o644, ANDROID);
    assert!(files.inputs().is_err());
    write(&path, 0o644, &original);
    assert!(files.inputs().is_err());
}

fn card(home: &str, name: &str) -> Option<a22x_profile_service::CardApn> {
    a22x_profile_service::CardApn::new(home, 6, name)
}

#[test]
fn a_card_settles_only_what_the_index_leaves_open() {
    let t = automatic_fixture();
    let mut files = t.files();
    let name = |files: &mut Files, home: &str| {
        let apn = files.inputs().unwrap().0.indexed(home);
        apn.map(|a| a.fields().1.to_owned())
    };
    let start = files.inputs().unwrap().0.initial.revision().unwrap();
    // The index has this network: nothing changes, and nothing is revoked.
    let used = files
        .card_apn(Slot::One, card("00102", "card.test"))
        .unwrap();
    assert_eq!(used, (CardUse::Index, Some("other.test".into()), false));
    let current = files.inputs().unwrap().0;
    assert!(current.initial.confirms(Some(&start)));
    // It leaves this one open.
    let used = files
        .card_apn(Slot::Two, card("00101", "card.test"))
        .unwrap();
    assert_eq!(used, (CardUse::Card, Some("card.test".into()), true));
    let current = files.inputs().unwrap().0;
    assert!(!current.initial.confirms(Some(&start)));
    assert!(current.select("00101", true).body.is_some());
    assert!(current.networks().unwrap().known("00101"));
    assert!(current.indexed("00103").is_none());
    // Also a network which no catalogue names becomes known by its card.
    files
        .card_apn(Slot::One, card("00103", "third.test"))
        .unwrap();
    assert!(files.inputs().unwrap().0.networks().unwrap().known("00103"));
    // What the card told comes before the policy for the whole device.
    write(&t.path("policy/data-catalogue"), 0o600, AUTO);
    assert_eq!(name(&mut files, "00101").as_deref(), Some("card.test"));
    // Another card: its predecessor's choice is gone.
    let (_, _, changed) = files.card_apn(Slot::Two, None).unwrap();
    assert!(changed);
    assert_eq!(name(&mut files, "00101").as_deref(), Some("attach.test"));
    fs::remove_file(t.path("policy/data-catalogue")).unwrap();
    assert!(name(&mut files, "00101").is_none());
}

#[test]
fn the_access_point_set_by_hand_always_comes_first() {
    let t = automatic_fixture();
    let mut files = t.files();
    write(&t.path("policy/apn"), 0o600, b"ip explicit.test\n");
    let used = files
        .card_apn(Slot::One, card("00101", "card.test"))
        .unwrap();
    assert_eq!(used, (CardUse::Manual, None, false));
    let inputs = files.inputs().unwrap().0;
    assert!(inputs.indexed("00101").is_none() && inputs.select("00101", true).body.is_none());
    assert_eq!(
        files.explicit_apn().unwrap(),
        Some((2, "explicit.test".into()))
    );
}

#[test]
fn two_cards_of_one_network_share_a_choice_or_have_none() {
    let t = automatic_fixture();
    let mut files = t.files();
    files
        .card_apn(Slot::One, card("00101", "one.test"))
        .unwrap();
    let same = files
        .card_apn(Slot::Two, card("00101", "one.test"))
        .unwrap();
    assert_eq!(same, (CardUse::Card, Some("one.test".into()), false));
    let other = files
        .card_apn(Slot::Two, card("00101", "two.test"))
        .unwrap();
    assert_eq!(other, (CardUse::Nothing, None, true));
    // The first card has its own again when the second one leaves.
    assert!(files.card_apn(Slot::Two, None).unwrap().2);
    let inputs = files.inputs().unwrap().0;
    assert_eq!(inputs.indexed("00101").unwrap().fields().1, "one.test");
}
