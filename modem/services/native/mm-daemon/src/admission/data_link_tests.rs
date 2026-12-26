//! Only inert synthetic metadata and the service's ordinary null descriptor.
//! Address examples are documentation ranges. No helper or MM request runs.
use super::{image, put, root, Profile};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};

const CLASS: &str = "sys/class/net/a22x0";
const TARGET: &str = "../../devices/virtual/net/a22x0";
const IFACE: &str = "sys/devices/virtual/net/a22x0";
const ALIAS: &str = "sys/devices/virtual/net/a22x0/ifalias";
const IFINDEX: &str = "sys/devices/virtual/net/a22x0/ifindex";
const CONF: &str = "proc/sys/net/ipv6/conf/a22x0";
const MODE: &str = "proc/sys/net/ipv6/conf/a22x0/addr_gen_mode";

fn dir(p: &Profile, name: &str) {
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(p.root.join(name))
        .unwrap();
}

fn node(p: &Profile, name: &str) -> File {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(p.root.join(name))
        .unwrap()
}

fn fixture() -> Profile {
    let p = root();
    for path in [
        "sys/kernel/debug/a22x_sms",
        "sys/class/net",
        "sys/devices/virtual/net",
        "proc/sys/net/ipv6/conf",
        "usr/share/mobile-broadband-provider-info",
        "etc/a22x",
        "usr/bin",
        "usr/sbin",
        "etc/alternatives",
    ] {
        dir(&p, path);
    }
    for file in ["usr/bin/ip", "usr/sbin/xtables-nft-multi"] {
        put(&p.root.join(file), 0o755, &[])
            .write_all(&image(1))
            .unwrap();
    }
    symlink("../bin/ip", p.root.join("usr/sbin/ip")).unwrap();
    for name in ["iptables", "ip6tables"] {
        symlink(
            format!("/etc/alternatives/{name}"),
            p.root.join("usr/sbin").join(name),
        )
        .unwrap();
        symlink(
            format!("/usr/sbin/{name}-nft"),
            p.root.join("etc/alternatives").join(name),
        )
        .unwrap();
        symlink(
            "xtables-nft-multi",
            p.root.join(format!("usr/sbin/{name}-nft")),
        )
        .unwrap();
    }
    p
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn data_link_waits_for_each_leaf_and_issues_the_pinned_directory_once() {
    let mut p = fixture();
    p.pin_data().unwrap();
    assert!(p.data_link().unwrap().is_none());
    symlink(TARGET, p.root.join(CLASS)).unwrap();
    assert!(p.data_link().unwrap().is_none());
    dir(&p, CONF);
    assert!(p.data_link().unwrap().is_none());
    let mode = node(&p, MODE);
    mode.write_all_at(b"0\n", 0).unwrap();
    assert!(p.data_link().unwrap().is_none());
    dir(&p, IFACE);
    node(&p, IFINDEX).write_all_at(b"11\n", 0).unwrap();
    assert!(p.data_link().unwrap().is_none());
    // An empty alias is enough to pin the attribute. Its contents cannot
    // grant a session at this boundary.
    let alias = node(&p, ALIAS);
    let (fd, link) = p.data_link().unwrap().unwrap();
    let expected = p.root.join(IFACE).symlink_metadata().unwrap();
    let actual = fd.metadata().unwrap();
    assert_eq!(
        (actual.dev(), actual.ino()),
        (expected.dev(), expected.ino())
    );
    assert!(link.pending().is_none() && link.uncertain().is_none());
    mode.write_all_at(b"1\n", 0).unwrap();
    alias.write_all_at(b"\n", 0).unwrap();
    p.confirm().unwrap();
    assert!(p.data_link().is_err());
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn data_link_never_replaces_a_partial_or_complete_observation() {
    for name in [CLASS, IFACE, ALIAS, IFINDEX, CONF, MODE, "sys/class/net"] {
        let mut p = fixture();
        dir(&p, CONF);
        dir(&p, IFACE);
        node(&p, ALIAS);
        node(&p, IFINDEX).write_all_at(b"11\n", 0).unwrap();
        if name != CLASS && name != IFACE {
            node(&p, MODE);
        }
        if name != ALIAS && name != IFINDEX && name != CONF {
            symlink(TARGET, p.root.join(CLASS)).unwrap();
        }
        p.pin_data().unwrap();
        if name == MODE || name == "sys/class/net" {
            assert!(p.data_link().unwrap().is_some());
        } else {
            assert!(p.data_link().unwrap().is_none());
        }
        let path = p.root.join(name);
        fs::rename(&path, p.root.join("original")).unwrap();
        match name {
            MODE | ALIAS | IFINDEX => drop(node(&p, name)),
            CLASS => symlink(TARGET, &path).unwrap(),
            IFACE | CONF | "sys/class/net" => dir(&p, name),
            _ => {}
        }
        assert!(p.confirm().is_err(), "{name}");
    }
}

// Arch and Fedora keep one directory of programs: /usr/sbin is a link to bin
// and there is no /etc/alternatives. The tools are found as real files there.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn tools_are_found_where_sbin_is_a_link_to_bin() {
    let mut p = fixture();
    fs::remove_dir_all(p.root.join("usr/sbin")).unwrap();
    fs::remove_dir_all(p.root.join("etc/alternatives")).unwrap();
    put(&p.root.join("usr/bin/xtables-nft-multi"), 0o755, &[])
        .write_all(&image(1))
        .unwrap();
    symlink("bin", p.root.join("usr/sbin")).unwrap();
    p.pin_data().unwrap();
    p.confirm().unwrap();
    assert!(p
        .tracked
        .iter()
        .any(|(path, _)| path == &p.root.join("usr/bin/xtables-nft-multi")));
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn data_link_never_masks_a_redirect_or_missing_parent_while_waiting() {
    for name in [CLASS, IFACE, ALIAS, IFINDEX, CONF, MODE, "sys/class/net"] {
        let mut p = fixture();
        if matches!(name, ALIAS | IFINDEX) {
            dir(&p, IFACE);
        } else if name == MODE {
            dir(&p, CONF);
        }
        let path = p.root.join(name);
        if name == "sys/class/net" {
            fs::rename(&path, p.root.join("original")).unwrap();
        }
        if name != "sys/class/net" {
            symlink("unexpected", &path).unwrap();
        }
        assert!(p.pin_data().is_err(), "{name}");
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn an_index_arriving_last_and_a_clean_restart_each_supply_one_usable_link() {
    use a22x_data_files::{Binding, Config, Files, Slot};

    for (lane, owner) in [(0, None), (1, Some(Slot::Two))] {
        let mut initial = fixture();
        dir(&initial, IFACE);
        dir(&initial, CONF);
        symlink(TARGET, initial.root.join(CLASS)).unwrap();
        let mode = node(&initial, MODE);
        mode.write_all_at(b"0\n", 0).unwrap();
        node(&initial, ALIAS)
            .write_all_at(b"fixture 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53\n", 0)
            .unwrap();
        node(&initial, "etc/a22x/data-sim")
            .write_all_at(b"2\n", 0)
            .unwrap();
        node(&initial, "sys/kernel/debug/a22x_sms/state")
            .write_all_at(
                b"pdn=5 stop=0 finished=0 blocked=0 error=0 registered=12 state=2 t_first=20\n",
                0,
            )
            .unwrap();
        node(&initial, "sys/kernel/debug/a22x_sms/data_lane")
            .write_all_at(
                format!("lane={lane} phase=5 want=0 step=0 fail=0 switches=7\n").as_bytes(),
                0,
            )
            .unwrap();
        initial.pin_data().unwrap();
        let registry = |p: &Profile, interface| {
            Files::open(Config {
                sms: File::open(p.root.join("sys/kernel/debug/a22x_sms")).unwrap(),
                settings: File::open(p.root.join("etc/a22x")).unwrap(),
                markers: File::open(p.root.join("run")).unwrap(),
                interface,
            })
            .unwrap()
        };
        let verify = |p: &Profile, mut files: Files, mut link: a22x_link_io::Link| {
            for slot in Slot::ALL {
                let b = Binding {
                    slot,
                    generation: 1,
                };
                link.bind(b).unwrap();
                files.bind(b).unwrap();
            }
            let s = files.snapshot(1_000_000_000, 1_000_000_000).unwrap();
            assert!(s.session.unwrap().ipv4.is_some());
            assert_eq!(s.selected, Some(Slot::Two));
            assert_eq!(s.owner, owner);
            assert!(link.pending().is_none() && link.uncertain().is_none());
            p.confirm().unwrap();
        };

        // A ready alias cannot substitute for the index needed by Link.
        let mut files = registry(&initial, None);
        assert!(initial.data_link().unwrap().is_none());
        assert!(files.snapshot(1, 1).unwrap().session.is_none());
        node(&initial, IFINDEX).write_all_at(b"11\n", 0).unwrap();
        let (fd, link) = initial.data_link().unwrap().unwrap();
        files.replace_interface(Some(fd)).unwrap();
        // A setup completion can change the observed mode without
        // creating another interface or another descriptor entitlement.
        mode.write_all_at(b"1\n", 0).unwrap();
        drop(mode);
        verify(&initial, files, link);

        // A new owner sees the same root after the previous writer exits.
        // Re-run the actual journal and pin checks before taking the link.
        node(&initial, "var/lib/a22x-mm-native/n084.lock");
        dir(&initial, "var/lib/a22x-mm-native/inbox.v1");
        let root = initial.root.clone();
        drop(initial);
        let mut next = Profile {
            root,
            uid: 0,
            cs_multi: false,
            mode_read: false,
            paired: true,
            masks: Default::default(),
            tracked: vec![],
            mutable_dirs: vec![],
            absent: vec![],
            writer_lock: None,
            inbox_dirs: Default::default(),
            interface: None,
        };
        next.observe_journal().unwrap();
        next.pin_data().unwrap();
        next.acquire_writer().unwrap();
        let (fd, link) = next.data_link().unwrap().unwrap();
        verify(&next, registry(&next, Some(fd)), link);
        assert!(next.data_link().is_err());

        // The data side starts again in the same process: the same interface,
        // as often as it takes, and its open marker goes to the evidence.
        for turn in 0..2 {
            let parts = next.data_parts(false).unwrap();
            assert!(parts.profiles.is_none());
            verify(&next, parts.files, parts.link.unwrap());
            let journal = next.root.join(super::super::super::JOURNAL);
            let marker = journal.join(format!("pending.{turn:016x}"));
            fs::write(&marker, "x").unwrap();
            assert!(next.set_aside(&marker) && !marker.exists());
            assert!(!next.set_aside(&next.root.join("etc/a22x")));
        }
    }
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn only_a_missing_or_foreign_distribution_input_ends_the_restarts() {
    use crate::admission::Fail;
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    const MBPI: &str = "usr/share/mobile-broadband-provider-info";
    const XT: &str = "usr/sbin/xtables-nft-multi";
    let refusal = |change: &dyn Fn(&Profile)| {
        let mut p = fixture();
        change(&p);
        p.pin_data().err()
    };
    let mode = |p: &Profile, name: &str, mode: u32| {
        fs::set_permissions(p.root.join(name), Permissions::from_mode(mode)).unwrap()
    };
    assert!(refusal(&|_| {}).is_none());
    let settled: [&dyn Fn(&Profile); 6] = [
        &|p| fs::remove_dir(p.root.join(MBPI)).unwrap(),
        &|p| mode(p, MBPI, 0o777),
        &|p| {
            fs::remove_dir(p.root.join(MBPI)).unwrap();
            put(&p.root.join(MBPI), 0o644, &[]);
        },
        &|p| fs::remove_file(p.root.join(XT)).unwrap(),
        &|p| mode(p, XT, 0o775),
        &|p| mode(p, "usr/share", 0o777),
    ];
    for change in settled {
        assert!(matches!(refusal(change), Some(Fail::Layout)));
    }
    // The kernel's and the system's own inputs may still appear.
    for name in ["sys/kernel/debug/a22x_sms", "etc/a22x"] {
        let gone = refusal(&|p| fs::remove_dir(p.root.join(name)).unwrap());
        assert!(matches!(gone, Some(Fail::Policy)));
    }
}
