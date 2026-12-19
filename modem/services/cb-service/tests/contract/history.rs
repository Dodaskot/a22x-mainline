use super::*;

fn output(path: PathBuf) -> File {
    OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .unwrap()
}

#[test]
fn selected_history_is_separate_and_appended_at_most_once() {
    let dir = Temp::new();
    let other = Temp::new();
    let mut s = dir.bound(FIRST, NOW);
    let mut a = alert(&mut s);
    let _handle = other.file("history", b"earlier\n");
    let path = other.0.join("history");
    let now = "2024-02-29 12:17:21";
    let journal = dir.journal();
    for invalid in [
        "2025-02-29 12:17:21",
        "2024-02-29 12:17:2\n",
        "2024-03-31 13:78:55",
        "",
    ] {
        assert_eq!(
            s.append_history(output(path.clone()), invalid, &mut a),
            Err(Error::InvalidArgs)
        );
    }
    assert_eq!(
        s.append_history(output(dir.0.join("receipts")), now, &mut a),
        Err(Error::Protocol)
    );
    assert_eq!(
        s.append_history(File::open(&path).unwrap(), now, &mut a),
        Err(Error::Protocol)
    );
    fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        s.append_history(output(path.clone()), now, &mut a),
        Err(Error::Protocol)
    );
    fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        s.append_history(output(path.clone()), now, &mut a),
        Ok(Outcome::Confirmed)
    );
    assert_eq!(
        s.append_history(output(path.clone()), now, &mut a),
        Err(Error::Stale)
    );
    assert!(
        fs::read(path).unwrap()
            == b"earlier\n2024-02-29 12:17:21 channel 4380 serial dead\nsynthetic\n"
    );
    assert!(journal == dir.journal());
    assert!(s.reserved(FIRST, a.serial));
    s.complete(FIRST, a.serial, Outcome::Confirmed).unwrap();
}
