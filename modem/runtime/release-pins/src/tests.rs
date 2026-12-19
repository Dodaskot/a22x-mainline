// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::{format, string::String};

fn row(source: &str) -> String {
    let mut line = format!("R1 {source} 0.3.0+r.1");
    for i in 1..=7 {
        line.push_str(&format!(" {i:064x}"));
    }
    line.push('\n');
    line
}

#[test]
fn agreement_and_exact_roles() {
    let line = row("boot");
    let list = parse(line.as_bytes()).unwrap();
    let pin = |n: u64| format!("{n:064x}");
    let record = list.select(Source::Boot, &pin(1)).unwrap();
    assert_eq!(record.version, "0.3.0+r.1");
    assert_eq!(record.manifest, pin(1));
    assert_eq!(record.mm, pin(2));
    assert_eq!(record.ofono, pin(3));
    assert_eq!(record.mm_elf, pin(4));
    assert_eq!(record.ofono_elf, pin(5));
    assert_eq!(record.mm_launch, pin(6));
    assert_eq!(record.ready, pin(7));
    assert!(list.select(Source::Package, &pin(1)).is_err());
    assert!(list.select(Source::Boot, &pin(2)).is_err());
    assert_eq!(list.boot(), record);
    assert_eq!(list.package(), None);
    let joined = format!("{line}{}", row("package"));
    let list = parse(joined.as_bytes()).unwrap();
    assert_eq!(
        list.select(Source::Package, &pin(1)).unwrap(),
        Record {
            source: Source::Package,
            ..record
        }
    );
}

#[test]
fn independent_upgrade_never_retargets_rollback() {
    let boot = row("boot");
    let mut pkg = row("package").replace("+r.1", "+r.2");
    for n in 1..=5 {
        pkg = pkg.replace(&format!("{n:064x}"), &format!("{:064x}", 10 + n));
    }
    let text = boot + &pkg;
    let catalog = parse(text.as_bytes()).unwrap();
    let p = catalog.package().unwrap();
    assert_eq!(catalog.select(Source::Package, p.manifest), Ok(p));
    assert!(catalog.select(Source::Boot, p.manifest).is_err());
    assert!(
        catalog
            .select(Source::Package, catalog.boot().manifest)
            .is_err()
    );
    assert_eq!(p.mm_launch, catalog.boot().mm_launch);
    assert_eq!(p.ready, catalog.boot().ready);
}

#[test]
fn strict_boundaries() {
    let b = row("boot");
    let p = row("package");
    for text in [
        b.clone() + &b,
        p.clone(),
        p.clone() + &b,
        b.clone() + &p + &p,
        b.clone() + "\n",
        b.clone() + " ",
        b.replace(' ', "\t"),
        b.replace(' ', "  "),
        b.replace('\n', "\r\n"),
        b.replace("R1", "r1"),
        b.replace("boot", "auto"),
        b.replace("0.3.0+r.1", "../other"),
        b.replace("0.3.0+r.1", "β"),
        b.replace("0.3.0+r.1", &"1".repeat(64)),
        b.clone() + "\0",
        b.clone() + "\n" + &p,
    ] {
        assert!(parse(text.as_bytes()).is_err());
    }
    for i in 0..b.len() {
        assert!(parse(&b.as_bytes()[..i]).is_err());
    }
    assert!(parse(&[b'x'; MAX_BYTES + 1]).is_err());
    assert!(parse(&[255, 10]).is_err());
    assert!(Source::from_name("/run/a22x/native-r").is_err());
    for name in ["boot", "package"] {
        let s = Source::from_name(name).unwrap();
        assert_eq!(name, s.as_str());
        assert_eq!(&s.origin()[1..], s.path());
    }
}

#[test]
fn reject_ambiguous_pinsets() {
    let b = row("boot");
    let p = row("package");
    for i in 1..=7 {
        let needle = format!("{i:064x}");
        for replacement in [
            "0".repeat(64),
            "f".repeat(63),
            "A".repeat(64),
            "g".repeat(64),
            "f".repeat(65),
            format!("{:064x}", 1 + i % 7),
        ] {
            assert!(parse(b.replace(&needle, &replacement).as_bytes()).is_err());
        }
        let mixed = b.clone() + &p.replace(&needle, &"a".repeat(64));
        assert!(parse(mixed.as_bytes()).is_err());
    }
    assert!(parse((b + &p.replace("+r.1", "+r.2")).as_bytes()).is_err());
}
