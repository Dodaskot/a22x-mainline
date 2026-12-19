// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_bootformat_native::*;

fn single(name: &str, mode: u32, bytes: &[u8]) -> Entries {
    Entries::from([(name.into(), Entry::new(mode, bytes))])
}

fn set_field(raw: &mut [u8], index: usize, value: u32) {
    let pos = 6 + index * 8;
    raw[pos..pos + 8].copy_from_slice(format!("{value:08X}").as_bytes());
}

#[test]
fn deterministic_newc_preserves_modes_data_and_sorted_names() {
    let entries = Entries::from([
        ("run/link".into(), Entry::new(0o120777, b"app")),
        ("run/app".into(), Entry::new(0o100755, b"a\0c")),
        ("run".into(), Entry::new(0o40755, [])),
    ]);
    let raw = pack_newc(&entries).unwrap();
    assert_eq!(raw.len(), 512);
    assert_eq!(&raw[..22], b"07070100000001000041ED");
    assert_eq!(&raw[38..54], b"000000026B210617");
    assert_eq!(&raw[94..102], b"00000004");
    assert_eq!(&raw[110..116], b"run\0\0\0");
    assert_eq!(&raw[116..138], b"07070100000002000081ED");
    assert_eq!(&raw[226..240], b"run/app\0\0\0a\0c\0");
    assert_eq!(&raw[350..364], b"run/link\0\0app\0");
    assert_eq!(&raw[474..485], b"TRAILER!!!\0");
    assert!(raw[485..].iter().all(|&b| b == 0));
    assert_eq!(unpack_newc(&raw).unwrap(), entries);
    assert_eq!(pack_newc(&unpack_newc(&raw).unwrap()).unwrap(), raw);
}

#[test]
fn alignment_and_ascii_name_limits() {
    assert_eq!(align(2048, 2048), Ok(2048));
    assert_eq!(align(2049, 2048), Ok(4096));
    assert_eq!(align(usize::MAX, 1), Ok(usize::MAX));
    assert_eq!(align(usize::MAX, 4), Err(Error::Overflow));
    assert!(align(1, 0).is_err());
    let name = "a".repeat(1023);
    let at_limit = single(&name, 0o100600, b"end");
    assert_eq!(
        unpack_newc(&pack_newc(&at_limit).unwrap()).unwrap(),
        at_limit
    );
    let over = single(&(name + "a"), 0o100600, b"");
    assert_eq!(
        unpack_newc(&pack_newc(&over).unwrap()),
        Err(Error::Invalid("cpio-metadata"))
    );
    for name in [
        "", "/a", "a/", "a//b", ".", "..", "a/../b", "./b", "a\0b", "é",
    ] {
        assert_eq!(
            pack_newc(&single(name, 0o100644, b"")),
            Err(Error::Invalid("bad-output-path"))
        );
    }
}

#[test]
fn malformed_header_and_metadata_fail_before_consuming_payload() {
    let raw = pack_newc(&single("aa", 0o100755, b"x")).unwrap();
    for cut in 0..110 {
        assert_eq!(unpack_newc(&raw[..cut]), Err(Error::Invalid("cpio-header")));
    }
    for i in [0, 5, 6, 36, 109] {
        let mut bad = raw.clone();
        bad[i] = b'Z';
        assert_eq!(unpack_newc(&bad), Err(Error::Invalid("cpio-header")));
    }
    for (field, value) in [
        (2, 1),
        (3, 1),
        (9, 1),
        (10, 1),
        (12, 1),
        (11, 0),
        (11, 1),
        (11, 1025),
    ] {
        let mut bad = raw.clone();
        set_field(&mut bad, field, value);
        assert_eq!(unpack_newc(&bad), Err(Error::Invalid("cpio-metadata")));
    }
    let mut bad = raw.clone();
    bad[112] = 1;
    assert_eq!(unpack_newc(&bad), Err(Error::Invalid("cpio-metadata")));
    for name in [b"..", b"/a", b"a\0", b"\x80x"] {
        let mut bad = raw.clone();
        bad[110..112].copy_from_slice(name);
        assert_eq!(unpack_newc(&bad), Err(Error::Invalid("cpio-path")));
    }
    let mut bad = raw.clone();
    set_field(&mut bad, 6, u32::MAX);
    assert!(unpack_newc(&bad).is_err());
    let mut ignored = raw.clone();
    for field in [0, 5, 7, 8] {
        set_field(&mut ignored, field, u32::MAX);
    }
    ignored[..110].make_ascii_lowercase();
    assert_eq!(unpack_newc(&ignored), unpack_newc(&raw));
}

#[test]
fn duplicates_missing_parents_and_special_files_are_rejected() {
    let mut tree = single("a/b", 0o100644, b"b");
    for parent in [None, Some(0o100644), Some(0o120777)] {
        if let Some(mode) = parent {
            tree.insert("a".into(), Entry::new(mode, []));
        }
        assert_eq!(
            unpack_newc(&pack_newc(&tree).unwrap()),
            Err(Error::Invalid("cpio-ancestor"))
        );
    }
    for mode in [0o020600, 0o060600, 0o010600, 0o140600, 0o040755] {
        let raw = pack_newc(&single("a", mode, b"x")).unwrap();
        assert_eq!(unpack_newc(&raw), Err(Error::Invalid("cpio-type")));
    }
    for mode in [0o100644, 0o120777] {
        let mut raw = pack_newc(&single("a", mode, b"x")).unwrap();
        set_field(&mut raw, 4, 2);
        assert_eq!(unpack_newc(&raw), Err(Error::Invalid("cpio-type")));
    }
    let mut tree = single("a", 0o100600, b"");
    tree.insert("b".into(), Entry::new(0o100600, []));
    let mut duplicate = pack_newc(&tree).unwrap();
    duplicate[222] = b'a';
    assert_eq!(unpack_newc(&duplicate), Err(Error::Invalid("cpio-path")));
}

#[test]
fn trailer_padding_count_and_empty_archive_boundaries() {
    let empty = pack_newc(&Entries::new()).unwrap();
    assert_eq!(empty.len(), 512);
    assert!(unpack_newc(&empty).unwrap().is_empty());
    assert!(unpack_newc(&empty[..121]).unwrap().is_empty());
    let mut nonzero = empty.clone();
    nonzero.push(1);
    assert_eq!(unpack_newc(&nonzero), Err(Error::Invalid("cpio-trailer")));
    let mut payload = empty;
    set_field(&mut payload, 6, 1);
    assert_eq!(unpack_newc(&payload), Err(Error::Invalid("cpio-trailer")));
    let mut tree: Entries = (0..1024)
        .map(|i| (format!("file{i:04}"), Entry::new(0o100600, [])))
        .collect();
    assert_eq!(unpack_newc(&pack_newc(&tree).unwrap()).unwrap(), tree);
    tree.insert("more".into(), Entry::new(0o100600, []));
    assert_eq!(
        unpack_newc(&pack_newc(&tree).unwrap()),
        Err(Error::Invalid("cpio-header"))
    );
}
