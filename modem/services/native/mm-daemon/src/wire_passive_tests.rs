//! In-memory snapshots only. No nodes, clocks, commands or active transport.
use super::*;

#[test]
fn missing_or_partial_poll_never_credits_a_row_or_grants_a_boundary() {
    for (kind, record) in [
        (Kind::Calls, "42 10 020602\n43 11 8001020201030080\n"),
        (
            Kind::Sec,
            "42 10 ipc0 8001/2 16120300\n43 11 ipc0 8001/2 1612030080\n",
        ),
    ] {
        for err in [Error::InProgress, Error::Aborted] {
            assert!(Ring::passive(Err(err), kind, 41).unwrap().is_none());
        }
        let bytes = record.as_bytes();
        for end in 1..bytes.len() {
            if bytes[end - 1] == b'\n' {
                continue;
            }
            let partial = &bytes[..end];
            assert!(Ring::passive(Ok(partial.to_vec()), kind, 41)
                .unwrap()
                .is_none());
            assert!(Ring::parse(partial.to_vec(), kind).is_err());
        }
        // No incremental concatenation. Only a fresh complete snapshot
        // can expose both rows from the unchanged per-consumer floor.
        let fresh = Ring::passive(Ok(bytes.to_vec()), kind, 41)
            .unwrap()
            .unwrap();
        let rows = fresh.since(41).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.sequence).collect::<Vec<_>>(),
            [42, 43]
        );
        assert_eq!(
            fresh.fields(&rows[1]).last().unwrap(),
            record.split_ascii_whitespace().last().unwrap().as_bytes()
        );
        assert!(fresh.since(fresh.head()).unwrap().is_empty());
    }
}

#[test]
fn a_short_tail_cannot_hide_a_broken_prefix_or_lost_source_identity() {
    for kind in [Kind::Sec, Kind::Calls] {
        for err in [
            Error::Protocol,
            Error::Stale,
            Error::TooMany,
            Error::Unsupported,
        ] {
            assert!(matches!(Ring::passive(Err(err), kind, 41), Err(e) if e == err));
        }
        let record = if kind == Kind::Sec {
            "ipc1 8001/2 1612030080"
        } else {
            "020602"
        };
        let sample =
            |prefix: &str| Ring::passive(Ok(format!("{prefix}44 12 0").into_bytes()), kind, 41);
        assert!(matches!(sample("42 10 bad\n"), Err(Error::Protocol)));
        assert!(matches!(
            sample(&format!("43 11 {record}\n")),
            Err(Error::Aborted)
        ));
        assert!(matches!(
            sample(&format!("4294967295 11 {record}\n")),
            Err(Error::Stale)
        ));
        let old = format!("40 10 {record}\n");
        assert!(sample(&old).unwrap().is_none());
        let rollback = Ring::passive(Ok(old.into_bytes()), kind, 41)
            .unwrap()
            .unwrap();
        assert!(matches!(rollback.since(41), Err(Error::Stale)));
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn complete_short_response_cannot_replace_the_following_control_verdict() {
    use a22x_ims_runtime::service::dispatch::cp;
    for (slot, port) in [(Slot::One, "ipc0"), (Slot::Two, "ipc1")] {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for verdict in ["0080", "0481"] {
            let raw =
                format!("42 10 {port} 8001/2 16120300\n43 11 {port} 8001/2 161203{verdict}\n");
            let cut = raw.as_bytes()[..raw.len() - 1].to_vec();
            assert!(Ring::passive(Ok(cut), Kind::Sec, 41).unwrap().is_none());
            let ring = Ring::passive(Ok(raw.into_bytes()), Kind::Sec, 41)
                .unwrap()
                .unwrap();
            let mut proof = Vec::new();
            for row in ring.since(41).unwrap() {
                let (command, kind, sec, data) =
                    ims_cp_receipt::response(&ring, row, owner).unwrap();
                let event = Event {
                    sec: Some(sec),
                    owner,
                    tag: 0,
                    command,
                    kind,
                    sequence: row.sequence,
                    stamp_ms: row.millis,
                    data,
                };
                if let Some(clip) = ims_cp_receipt::clip(&event, owner, cp::Command::Activity, 41) {
                    proof.push(clip.line().to_owned());
                }
            }
            assert_eq!(proof, [format!("43 11 {port} 8001/2 161203{verdict}")]);
        }
    }
}
