// SPDX-License-Identifier: GPL-2.0-or-later
//! In-memory, inert R1 receipt fixture. These tags are not programs.
use super::*;
use a22x_admission_native::{sha256, Mark, Name};
use std::cell::RefCell;
use std::fmt::Write as _;
use std::process::ExitCode;
use std::rc::Rc;
use support::{r1, MM, OFONO, OTHER, PIN};

const MANAGER: &str = "libexec/a22x-mm/a22x-modemd";
const OWNER: &str = "libexec/a22x-ofono/a22x-ofono-owner";
const MEDIA: [[u8; 32]; 2] = [[121; 32], [122; 32]];
const HELPERS: [&str; 7] = [
    "bin/a22x-sim",
    "lib/a22x-modem/a22x-callaudio",
    "lib/a22x-modem/a22x-notify",
    "lib/a22x-modem/a22x-sim2-kick",
    "lib/a22x-modem/a22x-voice",
    "libexec/a22x-hfp/a22x-hfp-bridge",
    "libexec/a22x-hfp/hfp-select",
];
const RUN: u64 = 4_294_967_440_123_456;

fn stamp(ino: u64) -> Stamp {
    Stamp {
        id: FileId { dev: 5, ino },
        ctime_ns: 1_000 + ino,
    }
}
fn sum(bytes: &[u8]) -> String {
    sha256(bytes.to_vec())
        .iter()
        .fold(String::new(), |mut s, byte| {
            write!(s, "{byte:02x}").unwrap();
            s
        })
}
fn tag(name: &str) -> Vec<u8> {
    let mut bytes = vec![0; 64];
    bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..24].copy_from_slice(&[3, 0, 183, 0, 1, 0, 0, 0]);
    bytes[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
    bytes.extend_from_slice(name.as_bytes());
    bytes
}
fn item<'a>(path: &'static str, mode: u32, ino: u64, bytes: &'a [u8]) -> Entry<'a> {
    Entry {
        path,
        stamp: stamp(ino),
        uid: 0,
        gid: 0,
        links: 1,
        mode: libc::S_IFREG | mode,
        body: Body::Bytes(bytes),
    }
}

struct Dataset {
    payload: Vec<(&'static str, u32, Vec<u8>)>,
    lock: Vec<u8>,
    catalog: Vec<u8>,
}

impl Dataset {
    fn clean() -> Self {
        Self::build(false, "0.1.10", "0.1.7", false)
    }
    fn build(package: bool, mm_version: &str, owner_version: &str, revoked: bool) -> Self {
        Self::sized(package, mm_version, owner_version, revoked, 0)
    }
    /// The manager padded to at least `size` bytes.
    fn sized(
        package: bool,
        mm_version: &str,
        owner_version: &str,
        revoked: bool,
        size: usize,
    ) -> Self {
        let mut payload = Vec::new();
        let mut records = Vec::new();
        for path in HELPERS {
            let bytes = tag(path);
            records.push(format!(
                r#""{path}":{{"sha256":"{}","size":{}}}"#,
                sum(&bytes),
                bytes.len()
            ));
            payload.push((path, 0o755, bytes));
        }
        let version = "0.3.0+r.1";
        let runtime=format!("{{\"files\":{{{}}},\"requires\":{REQUIRES},\"schema\":\"a22x-userspace-r1\",\"version\":\"{version}\"}}\n",records.join(","));
        let h = sum(runtime.as_bytes());
        payload.push(("runtime.json", 0o644, runtime.into_bytes()));
        let mut mm = tag("synthetic mm");
        mm.resize(size.max(mm.len()), 0);
        let ofono = tag("synthetic ofono");
        let me = sum(&mm);
        let oe = sum(&ofono);
        let source = if revoked {
            "adf1e96a36cbd00e5ca31d8ed5cb1a139ef7ecec".to_owned()
        } else {
            "3".repeat(40)
        };
        let mdesc = format!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","component":"a22x-modemd-native","entry":"a22x-modemd","files":{{"a22x-modemd":{{"sha256":"{me}","size":{}}}}},"requires":{{"explicit_selection":true,"only_provider":"org.freedesktop.ModemManager1","run_ns":"u64-decimal","selection":"a22x-selection-r1","userspace":"a22x-userspace-r1"}},"schema":"a22x-mm-component-r1","source_commit":"{source}","version":"{mm_version}"}}
"#,
            "4".repeat(64),
            mm.len()
        );
        let odesc = format!(
            r#"{{"architecture":"arm64","automatic_activation":false,"cargo_lock_sha256":"{}","component":"a22x-ofono-native","entry":"a22x-ofono-owner","files":{{"a22x-ofono-owner":{{"sha256":"{oe}","size":{}}}}},"requires":{{"authority":"org.a22x.ModemAuthority1","authority_version":1,"explicit_selection":true,"manager":"org.freedesktop.ModemManager1","only_provider":"org.ofono"}},"schema":"a22x-ofono-component-v1","selectable_by_userspace_v1":false,"source_commit":"{}","version":"{owner_version}"}}
"#,
            "5".repeat(64),
            ofono.len(),
            "6".repeat(40)
        );
        let m = sum(mdesc.as_bytes());
        let o = sum(odesc.as_bytes());
        payload.push((MANAGER, 0o755, mm));
        payload.push((OWNER, 0o755, ofono));
        payload.push(("libexec/a22x-mm/component.json", 0o644, mdesc.into_bytes()));
        payload.push((
            "libexec/a22x-ofono/component.json",
            0o644,
            odesc.into_bytes(),
        ));
        for path in [
            "mm.native",
            "mm.inbox.native",
            "mm.data.native",
            "ofono.enabled",
            "ofono.native",
        ] {
            payload.push((path, 0o644, b"1\n".to_vec()));
        }
        let row = format!("{version} {h} {m} {o} {me} {oe} {PIN} {OTHER}\n");
        let mut catalog = format!("R1 boot {row}");
        let (source, origin) = if package {
            write!(catalog, "R1 package {row}").unwrap();
            ("package", "/usr/lib/a22x/native-r")
        } else {
            ("boot", "/run/a22x/native-r")
        };
        let receipt = format!(
            r#"{{"entry":"/run/a22x-selected/libexec/a22x-mm/a22x-modemd","fallback":"refuse","manifest_sha256":"{h}","mm_component":"a22x-mm-component-r1","mm_data_native":true,"mm_inbox_native":true,"mm_native_sha256":"{m}","mm_ofono_pair":true,"mode":"native-r","ofono":true,"ofono_component":"a22x-ofono-component-v1","ofono_native_sha256":"{o}","origin":"{origin}","reason":"{source}-selected","root":"/run/a22x-selected","schema":"a22x-selection-r1","source":"{source}","state":"selected","state_schema":"a22x-state-v1","uapi":"a22x-16609-n084-inbox2-v1","userspace_schema":"a22x-userspace-r1","version":"{version}"}}
"#
        );
        let lock = sum(receipt.as_bytes()).into_bytes();
        payload.push(("selection.json", 0o644, receipt.into_bytes()));
        Self {
            payload,
            lock,
            catalog: catalog.into_bytes(),
        }
    }

    fn entries(&self) -> Vec<Entry<'_>> {
        let mut out: Vec<_> = self
            .payload
            .iter()
            .enumerate()
            .map(|(i, (key, mode, data))| item(key, *mode, 10 + i as u64, data))
            .collect();
        for (i, key) in [
            "lib/a22x-volte/media-stock.json",
            "lib/a22x-volte2/media-stock.json",
        ]
        .into_iter()
        .enumerate()
        {
            let mut profile = item(key, 0o600, 40 + i as u64, &[]);
            profile.body = Body::PrivateProfile {
                size: 20 + i,
                digest: MEDIA[i],
            };
            out.push(profile);
        }
        out
    }

    fn auth(&self) -> Authority {
        Authority {
            pins: sha256(self.catalog.clone()),
            media: MEDIA,
        }
    }
    fn boundary<'a>(&'a self, files: &'a [Entry<'a>], ordinal: u64) -> Boundary<'a> {
        Boundary {
            ordinal,
            host: r1(true),
            context: Context {
                pid: MM.pid,
                uid: 0,
                euid: 0,
                root: "/",
                run_is_mount: true,
                runtime: ROOT,
                argv: &[LAUNCHER],
            },
            journal: Journal {
                parent_chain_verified: true,
                root: Directory::Absent,
                inbox: Directory::Absent,
            },
            image: Image {
                path: ROOT,
                parent_chain_verified: true,
                before: stamp(1),
                after: stamp(1),
                files,
                lock: item("/run/a22x-selector.lock", 0o600, 2, &self.lock),
                catalog: item("/run/a22x/native-r.pins", 0o644, 3, &self.catalog),
            },
        }
    }
}

fn state(run: u64) -> Vec<u8> {
    format!("blocked=0 stop=0 finished=0 error=0\nd17d_v=1 d17q_v=1 d17d_run={run} d17e_run={run} t_first={}\n",(run/1_000_000)as u32).into_bytes()
}
fn pair<'a>(a: &'a [u8], b: &'a [u8]) -> ReadPair<'a> {
    let original = Source {
        id: stamp(100).id,
        uid: 0,
        gid: 0,
        mode: libc::S_IFREG | 0o400,
        links: 1,
    };
    let read = |ordinal, raw| Read {
        ordinal,
        raw,
        flags: OPEN_FLAGS,
        eof: true,
        named_before: original,
        opened_before: original,
        opened_after: original,
        named_after: original,
    };
    ReadPair {
        path: ORIGIN,
        resolved_before: ORIGIN,
        resolved_after: ORIGIN,
        original,
        reads: [read(2, a), read(3, b)],
    }
}
fn plan(data: &Dataset, entries: &[Entry<'_>]) -> Replay {
    let raw = state(RUN);
    prepare(data.auth(), &data.boundary(entries, 1))
        .unwrap()
        .measure(pair(&raw, &raw))
        .unwrap()
}

#[test]
fn only_the_reviewed_pair_and_full_decimal_generation_reach_the_sink() {
    assert_eq!(
        sum(REQUIRES.as_bytes()),
        "22ab52dd7fe0fcc1eb704e7fe81a7f6fbe61ed845345cd516384ceb710b867d9"
    );
    assert_eq!(
        READER_SOURCE_SHA256,
        "2f21737f4b241e344e87b00b92ddc456241b1ee9c22744c9c02404a502f94ad9"
    );
    for package in [false, true] {
        let data = Dataset::build(package, "0.1.10", "0.1.7", false);
        let mut entries = data.entries();
        let approved = plan(&data, &entries);
        entries.reverse();
        let call = approved.check(&data.boundary(&entries, 4)).unwrap();
        assert_eq!(
            call.argv(),
            [
                "/run/a22x-selected/libexec/a22x-mm/a22x-modemd",
                "--service",
                "--run-ns",
                "4294967440123456"
            ]
        );
        let mut calls = 0;
        let result = exec::transfer(call, |argv, env| {
            calls += 1;
            assert_eq!(
                argv.map(|s| s.to_str().unwrap()),
                [ENTRY, "--service", "--run-ns", "4294967440123456"]
            );
            assert_eq!(
                env.map(|s| s.to_str().unwrap()),
                [
                    "A22X_RUNTIME=/run/a22x-selected",
                    "A22X_SIM2_AUTOMATIC=1",
                    "A22X_SIM2_PROFILES=initial",
                    "A22X_SIM2_SIGNAL=1",
                    "A22X_SIM2_NMDEV=1",
                    "A22X_PERSIM=1"
                ]
            );
            Err("unknown")
        });
        assert_eq!(calls, 1);
        assert_eq!(result, Err("unknown"));
    }
}

#[test]
fn the_manager_may_have_exactly_the_size_limit() {
    use crate::layout::MAX_ELF;
    let raw = state(RUN);
    let data = Dataset::sized(false, "0.1.10", "0.1.7", false, MAX_ELF);
    let entries = data.entries();
    let approved = plan(&data, &entries);
    assert!(approved.check(&data.boundary(&entries, 4)).is_ok());
    let data = Dataset::sized(false, "0.1.10", "0.1.7", false, MAX_ELF + 1);
    let entries = data.entries();
    let refused = prepare(data.auth(), &data.boundary(&entries, 1))
        .and_then(|p| p.measure(pair(&raw, &raw)).map(|_| ()));
    assert!(refused.is_err());
}

#[test]
fn old_component_or_revoked_source_stays_rejected_even_with_matching_hashes() {
    for (m, o, revoked) in [
        ("0.1.9", "0.1.7", false),
        ("0.1.10", "0.1.6", false),
        ("0.1.9", "0.1.6", false),
        ("0.1.10", "0.1.7", true),
    ] {
        let d = Dataset::build(false, m, o, revoked);
        let files = d.entries();
        assert!(prepare(d.auth(), &d.boundary(&files, 1)).is_err());
    }
}

#[test]
fn every_selected_entry_mandatory_single_and_stable() {
    let d = Dataset::clean();
    let files = d.entries();
    assert_eq!(files.len(), 20);
    for idx in 0..files.len() {
        for variant in 0..9 {
            let mut changed = files.clone();
            let e = &mut changed[idx];
            match variant {
                0 => e.mode ^= 0o020,
                1 => e.links = 2,
                2 => e.uid = 1,
                3 => e.gid = 1,
                4 => e.body = Body::Bytes(b"0\n"),
                5 => e.stamp = files[(idx + 1) % files.len()].stamp,
                6 => e.path = "../other",
                7 => e.path = files[(idx + 1) % files.len()].path,
                _ => {
                    changed.remove(idx);
                }
            }
            assert!(
                prepare(d.auth(), &d.boundary(&changed, 1)).is_err(),
                "entry {idx} variant {variant}"
            );
        }
        let mut changed = files.clone();
        changed[idx].stamp.ctime_ns += 1;
        assert!(plan(&d, &files).check(&d.boundary(&changed, 4)).is_err());
    }
    let mut extra = files.clone();
    extra.push(item("mm.cs.multi", 0o644, 50, b"1\n"));
    assert!(prepare(d.auth(), &d.boundary(&extra, 1)).is_err());
}

#[test]
fn receipt_rehash_does_not_authorize_an_old_or_substituted_profile() {
    for (what, replacement) in [
        ("a22x-selection-r1", "a22x-selection-v2"),
        ("a22x-selection-r1", "a22x-selection-v1"),
        ("\"mm_ofono_pair\":true", "\"mm_ofono_pair\":false"),
        ("\"ofono\":true", "\"ofono\":false"),
        ("\"fallback\":\"refuse\",", ""),
        ("\"mode\":\"native-r\"", "\"mode\":\"other\""),
        ("\"source\":\"boot\"", "\"source\":\"package\""),
        ("/run/a22x/native-r", "/run/a22x"),
        ("boot-selected", "package-refused-fallback"),
        ("\"version\":", "\"extra\":1,\"version\":"),
        ("\"mm_data_native\":true", "\"mm_data_native\":false"),
        ("\n", "\n\n"),
    ] {
        let mut d = Dataset::clean();
        let data = &mut d
            .payload
            .iter_mut()
            .find(|f| f.0 == "selection.json")
            .unwrap()
            .2;
        let old = std::str::from_utf8(data).unwrap();
        assert!(old.contains(what));
        *data = old.replace(what, replacement).into_bytes();
        d.lock = sum(data).into_bytes();
        let files = d.entries();
        assert_eq!(
            prepare(d.auth(), &d.boundary(&files, 1)).err(),
            Some("wrong-receipt")
        );
    }
}

#[test]
fn external_authority_and_lock_are_independent_requirements() {
    let data = Dataset::clean();
    let files = data.entries();
    for variant in 0..16 {
        let mut b = data.boundary(&files, 1);
        let mut auth = data.auth();
        match variant {
            0 => auth.pins = [0; 32],
            1 => auth.pins[7] ^= 1,
            2 => auth.media.swap(0, 1),
            3 => auth.media[1] = [0; 32],
            4 => b.image.lock.mode |= 0o004,
            5 => b.image.lock.body = Body::Bytes(PIN.as_bytes()),
            6 => b.image.catalog.links = 2,
            7 => b.image.catalog.path = "/etc/a22x/native-r.pins",
            8 => b.image.catalog.body = Body::Bytes(b"R1 boot bad\n"),
            9 => b.image.after.ctime_ns += 1,
            10 => b.image.parent_chain_verified = false,
            11 => b.image.path = "/usr/lib/a22x/native-r",
            12 => b.image.lock.path = "/run/a22x-selected/a22x-selector.lock",
            13 => b.host.adapter.ready_hash = PIN,
            14 => b.host.manager.dispatch_hash = OTHER,
            _ => b.image.catalog.stamp = b.image.lock.stamp,
        }
        assert!(prepare(auth, &b).is_err(), "external variant {variant}");
    }
    let mut unapproved = Dataset::build(true, "0.1.10", "0.1.7", false);
    unapproved.catalog = data.catalog.clone();
    let files = unapproved.entries();
    assert!(prepare(unapproved.auth(), &unapproved.boundary(&files, 1)).is_err());
}

#[test]
fn strict_generation_grammar_sentinels_and_wraparound() {
    for n in [
        1_000_000,
        1_000_001,
        4_294_967_295_999_999,
        RUN,
        u64::MAX - 1,
    ] {
        let a = state(n);
        let b = String::from_utf8(a.clone()).unwrap().replace(
            "blocked=0",
            "extra=0xdeadbeef min=-2147483648 max=18446744073709551615 blocked=0",
        );
        assert_eq!(pair(&a, b.as_bytes()).verify(1), Ok((n, 3)));
    }
    for n in [0, 1, 999_999, 4_294_967_296_000_000, u64::MAX] {
        let raw = state(n);
        assert!(pair(&raw, &raw).verify(1).is_err());
    }
    let healthy = String::from_utf8(state(RUN)).unwrap();
    let low = state(RUN - 4_294_967_296_000_000);
    assert!(pair(healthy.as_bytes(), &low).verify(1).is_err());
    for (from, to) in [
        ("blocked=0", "blocked=1"),
        ("stop=0", "stop=1"),
        ("finished=0", "finished=1"),
        ("error=0", "error=1"),
        ("error=0", "error=0x0"),
        ("blocked=0", "blocked=00"),
        ("blocked=0", "blocked=0 blocked=0"),
        ("d17d_v=1", "d17d_v=2"),
        ("d17q_v=1", "d17q_v=01"),
        ("d17q_v=1", "other=1"),
        ("d17d_run=4", "d17d_run=3"),
        ("d17e_run=4", "d17e_run=0"),
        ("t_first=1", "t_first=2"),
        ("blocked=0", "blocked=0  more=3"),
        ("blocked=0", "blocked=0 more=-2147483649"),
        ("blocked=0", "blocked=0 more=18446744073709551616"),
        ("blocked=0", "blocked=0 more=0xABC"),
        ("blocked=0", "blocked=0 More=1"),
        ("blocked=0", "blocked=0 more=+1"),
        ("\n", "\r\n"),
        ("\n", "\t"),
        ("\n", "\n\n"),
        ("\n", "\0\n"),
    ] {
        assert!(healthy.contains(from));
        let bad = healthy.replace(from, to);
        assert!(
            pair(bad.as_bytes(), bad.as_bytes()).verify(1).is_err(),
            "{from} -> {to}"
        );
    }
    let mut exact = healthy.into_bytes();
    for i in 0..350 {
        let key = format!("n{i}=18446744073709551615 ");
        if exact.len() + key.len() > 8180 {
            break;
        }
        exact.splice(..0, key.bytes());
    }
    let last = format!("pad={} ", "1".repeat(8192 - exact.len() - 5));
    exact.splice(..0, last.bytes());
    assert_eq!(exact.len(), 8192);
    assert_eq!(pair(&exact, &exact).verify(1), Ok((RUN, 3)));
    exact.insert(0, b'a');
    assert!(pair(&exact, &exact).verify(1).is_err());
}

#[test]
fn every_generation_read_binds_the_original_source() {
    let ok = state(RUN);
    for i in 0..2 {
        for mutation in 0..12 {
            let mut p = pair(&ok, &ok);
            let r = &mut p.reads[i];
            match mutation {
                0 => r.named_before.id.dev += 1,
                1 => r.opened_before.id.ino += 1,
                2 => r.opened_after.id.dev += 1,
                3 => r.named_after.id.ino += 1,
                4 => r.flags &= !libc::O_NOFOLLOW,
                5 => r.flags &= !libc::O_NONBLOCK,
                6 => r.flags &= !libc::O_CLOEXEC,
                7 => r.flags |= libc::O_RDWR,
                8 => r.eof = false,
                9 => r.raw = &ok[..ok.len() - 1],
                10 => r.ordinal = 1,
                _ => r.opened_after.links = 2,
            }
            assert!(p.verify(1).is_err(), "read {i} mutation {mutation}");
        }
    }
    for variant in 0..10 {
        let mut p = pair(&ok, &ok);
        match variant {
            0 => p.path = "/untrusted",
            1 => p.resolved_before = "/other",
            2 => p.resolved_after = "/other",
            3 => p.original.uid = 1,
            4 => p.original.gid = 1,
            5 => p.original.links = 2,
            6 => p.original.mode |= 0o004,
            7 => p.original.mode = libc::S_IFLNK | 0o400,
            8 => p.original.id.ino = 0,
            _ => p.reads[1].ordinal = p.reads[0].ordinal,
        }
        for r in &mut p.reads {
            r.named_before = p.original;
            r.opened_before = p.original;
            r.opened_after = p.original;
            r.named_after = p.original;
        }
        assert!(p.verify(1).is_err(), "source {variant}");
    }
}

fn directory(inbox: bool, names: &'static [&'static [u8]]) -> Directory<'static> {
    let d = stamp(if inbox { 101 } else { 100 });
    Directory::Present {
        path: if inbox { INBOX_DIR } else { STATE_DIR },
        flags: DIR_FLAGS,
        uid: 0,
        mode: libc::S_IFDIR | 0o700,
        named: d,
        opened: d,
        after: d,
        names,
    }
}

#[test]
fn journal_pending_even_without_contents_or_with_unknown_ownership_is_terminal() {
    let make = || Journal {
        parent_chain_verified: true,
        root: directory(false, &[b"complete.v1", b"inbox.v1"]),
        inbox: directory(true, &[]),
    };
    assert!(make().verify().is_ok());
    for variant in 0..15 {
        let mut j = make();
        match variant {
            0 => j.parent_chain_verified = false,
            1 => j.root = Directory::Unknown,
            2 => j.inbox = Directory::Unknown,
            3 => j.root = Directory::Absent,
            4 => j.inbox = Directory::Absent,
            5 => j.root = directory(false, &[b"inbox.v1", b"pending."]),
            6 => j.root = directory(false, &[b"pending.\xff", b"inbox.v1"]),
            7 => j.inbox = directory(true, &[b"unrecognized"]),
            8 => j.root = directory(false, &[b"dir/file", b"inbox.v1"]),
            9 => j.inbox = directory(false, &[]),
            10 => {
                if let Directory::Present { ref mut opened, .. } = j.root {
                    opened.id.dev += 1;
                }
            }
            11 => {
                if let Directory::Present { ref mut after, .. } = j.inbox {
                    after.ctime_ns += 1;
                }
            }
            12 => {
                if let Directory::Present { ref mut uid, .. } = j.root {
                    *uid = 2;
                }
            }
            13 => {
                if let Directory::Present { ref mut mode, .. } = j.root {
                    *mode |= 0o010;
                }
            }
            _ => {
                if let Directory::Present { ref mut flags, .. } = j.inbox {
                    *flags &= !libc::O_NOFOLLOW;
                }
            }
        }
        assert!(j.verify().is_err(), "journal {variant}");
    }
}

#[test]
fn late_owner_guard_context_or_receipt_changes_consume_the_plan() {
    let d = Dataset::clean();
    let files = d.entries();
    for variant in 0..21 {
        let p = plan(&d, &files);
        let mut b = d.boundary(&files, 4);
        match variant {
            0 => b.ordinal = 3,
            1 => b.host.mm_owner = Name::Taken(MM),
            2 => b.host.ofono_owner = Name::Taken(OFONO),
            3 => b.host.guards.confirming = Mark::Unknown,
            4 => b.host.guards.archive_pending = Mark::Present,
            5 => b.host.guards.prepared = Mark::Present,
            6 => b.host.guards.active = Mark::Present,
            7 => b.host.inventory.policy = support::seal(43),
            8 => b.host.bus.daemon[0].exe.ino += 1,
            9 => b.journal.root = directory(false, &[b"pending."]),
            10 => b.journal.root = directory(false, &[]),
            11 => b.context.argv = &[LAUNCHER, "--run-ns", "1"],
            12 => b.context.root = "/test",
            13 => b.context.pid = OFONO.pid,
            14 => b.context.runtime = "/other",
            15 => b.context.uid = 2,
            16 => b.context.euid = 2,
            17 => b.context.run_is_mount = false,
            18 => b.image.lock.stamp.ctime_ns += 1,
            19 => b.image.catalog.stamp.id.ino += 1800,
            _ => b.host.store.condition_result = None,
        }
        assert!(p.check(&b).is_err(), "late change {variant}");
    }
}

struct Mock<'a> {
    data: &'a Dataset,
    view: Vec<Entry<'a>>,
    raw: Vec<u8>,
    steps: Rc<RefCell<Vec<&'static str>>>,
    fail_at: usize,
    events: RefCell<Vec<&'static str>>,
    refuse: &'static str,
}

impl Mock<'_> {
    fn event(&self, name: &'static str) -> Result<()> {
        self.events.borrow_mut().push(name);
        require(self.refuse != name, "unavailable")
    }
}
impl Collector for Mock<'_> {
    fn executable(&self) -> Result<std::fs::File> {
        self.event("fd")?;
        Err("no-real-descriptor")
    }
    fn capture(&self, phase: Phase) -> Result<Boundary<'_>> {
        let (name, index) = match phase {
            Phase::Preflight => ("pre", 1),
            Phase::BeforeExec => ("post", 4),
        };
        self.event(name)?;
        let mut b = self.data.boundary(&self.view, index);
        if self.refuse == "occupied" {
            b.host.mm_owner = Name::Unknown;
        }
        if self.refuse == "pending" && index == 4 {
            b.journal.root = directory(false, &[b"pending.synthetic"]);
        }
        Ok(b)
    }
}

#[test]
fn refusal_73_has_no_fallback_or_second_attempt() {
    let data = Dataset::clean();
    for (stop, expected) in [
        ("pre", vec!["pre"]),
        ("occupied", vec!["pre"]),
        ("run", vec!["pre", "run"]),
        ("fd", vec!["pre", "run", "fd"]),
        ("post", vec!["pre", "run", "post"]),
        ("pending", vec!["pre", "run", "post"]),
        ("send", vec!["pre", "run", "post", "send"]),
    ] {
        let m = Mock {
            data: &data,
            view: data.entries(),
            raw: state(RUN),
            steps: Rc::default(),
            fail_at: usize::MAX,
            events: RefCell::new(Vec::new()),
            refuse: stop,
        };
        let code = if matches!(stop, "pre" | "occupied" | "run" | "fd") {
            // This path cannot produce a File. No syscall is made.
            launch(data.auth(), &m)
        } else {
            sequence(data.auth(), &m, |p| {
                let call = p.check(&m.capture(Phase::BeforeExec)?)?;
                exec::transfer(call, |_, _| {
                    m.event("send")?;
                    Err("inert")
                })
            })
        };
        assert_eq!(code, ExitCode::from(73));
        assert_eq!(*m.events.borrow(), expected);
    }
}

struct Handle {
    steps: Rc<RefCell<Vec<&'static str>>>,
    ordinal: u64,
    consumed: bool,
}
impl Drop for Handle {
    fn drop(&mut self) {
        self.steps.borrow_mut().push("close");
    }
}

impl Mock<'_> {
    fn step(&self, name: &'static str) -> Result<()> {
        let mut steps = self.steps.borrow_mut();
        let index = steps.len();
        steps.push(name);
        require(index != self.fail_at, "interrupted")
    }
    fn source(&self) -> Source {
        pair(&self.raw, &self.raw).original
    }
}

impl GenerationReader for Mock<'_> {
    type Handle = Handle;
    fn credentials(&self) -> Result<(u32, u32)> {
        self.event("run")?;
        self.step("uid")?;
        Ok((0, 0))
    }
    fn resolve(&self, path: &str) -> Result<String> {
        assert_eq!(path, ORIGIN);
        self.step("resolve")?;
        Ok(path.to_string())
    }
    fn named(&self, path: &str) -> Result<Source> {
        assert_eq!(path, ORIGIN);
        self.step("named")?;
        Ok(self.source())
    }
    fn open(&self, path: &str, flags: i32) -> Result<(u64, Self::Handle)> {
        assert_eq!(path, "/sys/kernel/debug/a22x_sms/state");
        assert_eq!(
            flags,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK
        );
        self.step("open")?;
        let ordinal = 1 + self.steps.borrow().iter().filter(|s| **s == "open").count() as u64;
        Ok((
            ordinal,
            Handle {
                steps: self.steps.clone(),
                ordinal,
                consumed: false,
            },
        ))
    }
    fn opened(&self, _: &Self::Handle) -> Result<Source> {
        self.step("stat")?;
        Ok(self.source())
    }
    fn read_once(&self, h: &mut Self::Handle, buf: &mut [u8]) -> Result<usize> {
        if h.consumed {
            self.step("eof")?;
            assert_eq!(buf.len(), 1);
            return Ok(usize::from(self.refuse == "short"));
        }
        self.step("read")?;
        h.consumed = true;
        assert_eq!(buf.len(), 8193);
        let b = if self.refuse == "changed" && h.ordinal == 3 {
            state(RUN + 1)
        } else {
            self.raw.clone()
        };
        buf[..b.len()].copy_from_slice(&b);
        Ok(b.len())
    }
}

#[test]
fn generation_reader_closes_each_handle_and_never_reissues_a_failed_read() {
    let data = Dataset::clean();
    let make = |fail_at, refuse| Mock {
        data: &data,
        view: data.entries(),
        raw: state(RUN),
        steps: Rc::default(),
        fail_at,
        events: RefCell::new(Vec::new()),
        refuse,
    };
    let expected = [
        "uid", "resolve", "named", "named", "open", "stat", "read", "eof", "stat", "close",
        "named", "named", "open", "stat", "read", "eof", "stat", "close", "named", "resolve",
    ];
    let success = make(usize::MAX, "");
    assert_eq!(generation::acquire(&success, 1), Ok((RUN, 3)));
    assert_eq!(&*success.steps.borrow(), &expected);
    for (index, token) in expected.iter().enumerate() {
        if *token == "close" {
            continue;
        }
        let m = make(index, "");
        assert_eq!(generation::acquire(&m, 1), Err("interrupted"));
        let observed = m.steps.borrow();
        assert_eq!(observed[..=index], expected[..=index]);
        if matches!(*token, "read" | "stat" | "eof") {
            assert_eq!(observed[index + 1..], ["close"]);
        } else {
            assert_eq!(observed.len(), index + 1);
        }
    }
    for (fault, opens) in [("malformed", 1), ("short", 1), ("changed", 2)] {
        let mut m = make(usize::MAX, fault);
        if fault == "malformed" {
            m.raw = state(0);
        }
        assert!(generation::acquire(&m, 1).is_err());
        assert_eq!(
            m.steps.borrow().iter().filter(|s| **s == "open").count(),
            opens
        );
        assert_eq!(
            m.steps.borrow().iter().filter(|s| **s == "close").count(),
            opens
        );
    }
}

#[test]
fn individually_approved_package_cannot_replace_the_boot_receipt_during_launch() {
    let package = Dataset::build(true, "0.1.10", "0.1.7", false);
    let mut boot = Dataset::clean();
    boot.catalog.clone_from(&package.catalog);
    let package_view = package.entries();
    let boot_view = boot.entries();
    let after = package.boundary(&package_view, 4);
    assert!(prepare(boot.auth(), &after).is_ok());
    let first = plan(&boot, &boot_view);
    assert_eq!(first.check(&after).err(), Some("launch-evidence-changed"));
}

#[test]
fn public_image_check_rejects_mutation_of_each_of_the_22_records() {
    let data = Dataset::clean();
    let files = data.entries();
    let original = data.boundary(&files, 1).image;
    original.check(&data.auth()).unwrap();
    for index in 0..22 {
        let mut members = files.clone();
        let mut lock = original.lock;
        let mut catalog = original.catalog;
        let record = match index {
            20 => &mut lock,
            21 => &mut catalog,
            _ => &mut members[index],
        };
        let mut modified = Vec::new();
        match record.body {
            Body::Bytes(bytes) => {
                modified.extend_from_slice(bytes);
                modified[0] ^= 1;
                record.body = Body::Bytes(&modified);
            }
            Body::PrivateProfile { size, mut digest } => {
                digest[0] ^= 1;
                record.body = Body::PrivateProfile { size, digest };
            }
        }
        let changed = Image {
            files: &members,
            lock,
            catalog,
            ..original
        };
        assert!(changed.check(&data.auth()).is_err(), "record {index}");
    }
    let mut unapproved = data.auth();
    unapproved.pins[0] ^= 1;
    assert_eq!(original.check(&unapproved), Err("native-pins-changed"));
    let mut swapped = data.auth();
    swapped.media.swap(0, 1);
    assert_eq!(original.check(&swapped), Err("snapshot-profile"));
}
