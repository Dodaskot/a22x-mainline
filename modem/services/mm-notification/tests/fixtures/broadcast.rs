use super::*;

pub(super) fn page(seq: u64, serial: u16, body: &str) -> String {
    use std::fmt::Write;
    let mut raw = [0; 90];
    raw[..2].copy_from_slice(&[1, 88]);
    raw[2..4].copy_from_slice(&serial.to_be_bytes());
    raw[4..6].copy_from_slice(&4380u16.to_be_bytes());
    raw[6] = 0x48;
    for (out, ch) in raw[8..]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(body.encode_utf16())
    {
        *out = ch.to_be_bytes();
    }
    let mut line = format!("{seq} 1 ipc0 040d/3 ");
    for byte in raw {
        write!(&mut line, "{byte:02x}").unwrap();
    }
    line.push('\n');
    line
}

pub(super) fn notify(h: &mut Harness, body: &str) -> Outcome {
    assert!(h
        .port
        .step(&h.b, ONE, NOW, Some(b""))
        .unwrap()
        .ready
        .is_empty());
    let row = page(1, 99, body);
    let out = h.port.step(&h.b, ONE, NOW, Some(row.as_bytes())).unwrap();
    assert_eq!(out.ready.len(), 1);
    let key = out.ready[0];
    assert!(h.dir.calls().is_empty());
    assert_eq!(h.port.apply(&h.b, key, NOW, |owner| owner == ONE), Ok(None));
    assert_eq!(
        h.port.apply(&h.b, key, NOW, |_| panic!()),
        Err(Error::Stale)
    );
    let mut done = Vec::new();
    wait_until(|| {
        done.extend(h.port.poll(NOW).unwrap());
        !h.port.busy()
    });
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].key, key);
    assert_eq!(h.port.deadline_ns(), None);
    assert!(h
        .port
        .step(&h.b, ONE, NOW, Some(row.as_bytes()))
        .unwrap()
        .ready
        .is_empty());
    done[0].outcome
}

#[test]
fn cb_exec_once_no_history_no_replay_after_unknown_or_restart() {
    for (body, outcome, marker) in [
        ("CB synthetic private", Outcome::Confirmed, b'C'),
        ("CB synthetic uncertain", Outcome::Unknown, b'U'),
    ] {
        let mut h = Harness::new(true);
        assert_eq!(notify(&mut h, body), outcome);
        let receipt = fs::read(h.dir.path.join("cb/receipts")).unwrap();
        for token in [body, "Екстрене", "cell-broadcast"] {
            assert!(!receipt.windows(token.len()).any(|s| s == token.as_bytes()));
        }
        assert_eq!(fs::read_dir(h.dir.path.join("cb")).unwrap().count(), 1);
        h.port = Port::default();
        h.port = Port::new(Some(h.dir.watcher()));
        h.port.bind(&h.b, ONE, 1, 1, NOW).unwrap();
        h.port.set_desktop(true);
        for snapshot in [String::new(), page(1, 99, body)] {
            let out = h
                .port
                .step(&h.b, ONE, NOW, Some(snapshot.as_bytes()))
                .unwrap();
            assert!(out.ready.is_empty());
        }
        assert_eq!(h.dir.calls(), [marker]);
    }
}

#[test]
fn no_desktop_no_authority_no_cb_exec_or_reissued_key() {
    for mode in 0..3 {
        let mut h = Harness::new(true);
        if mode == 0 {
            h.port.set_desktop(false);
        }
        assert!(h
            .port
            .step(&h.b, ONE, NOW, Some(b""))
            .unwrap()
            .ready
            .is_empty());
        let row = page(1, 1, "CB synthetic private");
        let out = h.port.step(&h.b, ONE, NOW, Some(row.as_bytes())).unwrap();
        if mode == 0 {
            assert!(out.ready.is_empty());
        } else {
            let k = out.ready[0];
            if mode == 1 {
                h.port.set_desktop(false);
            }
            let result = h.port.apply(&h.b, k, NOW, |_| false);
            assert!(matches!(result, Err(Error::Rejected | Error::Stale)));
            assert_eq!(h.port.apply(&h.b, k, NOW, |_| panic!()), Err(Error::Stale));
        }
        h.port.set_desktop(true);
        let deadline = h.port.deadline_ns().unwrap();
        assert!(h
            .port
            .step(&h.b, ONE, NOW, Some(row.as_bytes()))
            .unwrap()
            .ready
            .is_empty());
        let done = h.port.poll(deadline).unwrap();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].outcome, Outcome::Rejected);
        assert!(!h.port.busy());
        let again = page(2, 1, "CB synthetic private");
        assert!(h
            .port
            .step(&h.b, ONE, deadline, Some(again.as_bytes()))
            .unwrap()
            .ready
            .is_empty());
        let fresh = page(3, 2, "CB synthetic private");
        assert_eq!(
            h.port
                .step(&h.b, ONE, deadline, Some(fresh.as_bytes()))
                .unwrap()
                .ready
                .len(),
            1
        );
        assert!(h.dir.calls().is_empty());
    }
}

#[test]
fn stale_sim_cannot_launch_even_with_an_earlier_key() {
    let mut h = Harness::new(true);
    assert!(h
        .port
        .step(&h.b, ONE, NOW, Some(b""))
        .unwrap()
        .ready
        .is_empty());
    let row = page(1, 1, "CB synthetic private");
    let key = h
        .port
        .step(&h.b, ONE, NOW, Some(row.as_bytes()))
        .unwrap()
        .ready[0];
    h.b.update_line(Line {
        owner: NEXT,
        state: LineState::Home,
    })
    .unwrap();
    assert_eq!(
        h.port.apply(&h.b, key, NOW, |_| panic!()),
        Err(Error::Stale)
    );
    h.port.bind(&h.b, NEXT, 1, 1, NOW).unwrap();
    assert_eq!(
        h.port.apply(&h.b, key, NOW, |_| panic!()),
        Err(Error::Stale)
    );
    assert!(h.dir.calls().is_empty());
}
