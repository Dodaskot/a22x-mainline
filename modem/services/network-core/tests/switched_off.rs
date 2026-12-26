//! The mobile profiles of a phone whose owner has used several access
//! points. Settings leaves a profile it has switched off for another one
//! with its old priority. Neither names nor access points appear here.
use a22x_network_core::{
    nm::{Value::*, *},
    *,
};

const OWNER: &str = ":1.19";
const S: u64 = 1_000_000_000;
const HIGH: i64 = 1040;
const LOW: i64 = 1050;
const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 3,
};

/// The slot, the binding (device and port, or the SIM name), autoconnect
/// and the metric of either family.
#[derive(Clone, Copy)]
struct Row {
    slot: Option<Slot>,
    named: bool,
    auto: bool,
    metric: [Option<i64>; 2],
}

const fn row(slot: Option<Slot>, named: bool, auto: bool, metric: i64) -> Row {
    Row {
        slot,
        named,
        auto,
        metric: [Some(metric); 2],
    }
}

/// In use on SIM1 and SIM2, and the first profile of SIM1, now off.
const USED: usize = 0;
const PEER: usize = 11;
const STALE: usize = 10;

fn phone() -> [Row; 12] {
    let spare = row(None, true, false, LOW);
    let mut all = [spare; 12];
    all[USED] = row(Some(Slot::One), true, true, HIGH);
    all[1] = row(Some(Slot::Two), false, false, LOW);
    all[2] = row(Some(Slot::Two), true, false, LOW);
    all[STALE] = row(Some(Slot::One), false, false, HIGH);
    all[PEER] = row(Some(Slot::Two), true, true, LOW);
    all
}

fn walk<T>(rows: &[Row], versions: &[u64], f: impl FnOnce(&[Connection<'_>]) -> T) -> T {
    let paths: Vec<_> = (0..rows.len())
        .map(|i| format!("{ROOT}/Settings/{}", i + 1))
        .collect();
    let fields: Vec<_> = rows
        .iter()
        .map(|r| {
            let slot = r.slot.map(|s| s as usize);
            let port = slot.filter(|_| !r.named).map_or("", |i| PORTS[i]);
            let device = slot.filter(|_| !r.named).map_or("", |i| DEVICE_IDS[i]);
            let sim = slot.filter(|_| r.named).map_or("", |i| SIM_IDS[i]);
            let family = |metric: Option<i64>| {
                let mut f = vec![("method", Text("auto"))];
                f.extend(metric.map(|m| ("route-metric", I64(m))));
                f
            };
            (
                [
                    ("type", Text("gsm")),
                    ("autoconnect", Bool(r.auto)),
                    ("interface-name", Text(port)),
                ],
                [("device-id", Text(device)), ("sim-id", Text(sim))],
                r.metric.map(family),
            )
        })
        .collect();
    let sections: Vec<_> = fields
        .iter()
        .map(|(con, gsm, ip)| {
            [
                ("connection", &con[..]),
                ("gsm", &gsm[..]),
                ("ipv4", &ip[0][..]),
                ("ipv6", &ip[1][..]),
            ]
        })
        .collect();
    let entries: Vec<_> = paths
        .iter()
        .zip(&sections)
        .zip(versions)
        .map(|((path, sections), &version)| Connection {
            path,
            sections,
            version,
            rechecked: Some(version),
        })
        .collect();
    f(&entries)
}

fn selected(rows: &[Row]) -> Result<Option<Slot>, Error> {
    walk(rows, &[2; 12], |z| {
        nm_choice(OWNER, z, OWNER).map(|c| c.selected())
    })
}

/// The two writes of Settings, 18 ms apart, then the complete new walk.
fn choose_sim2(rows: &mut [Row; 12]) -> (Option<Slot>, u64) {
    let file = Setting::Text("1");
    let mut s = Settings::watched(file);
    let mut versions = [2; 12];
    let op = s.poll(ONE, 1, 0, true).unwrap().unwrap();
    let first = walk(rows, &versions, |z| {
        s.complete_profiles(op, 0, file, OWNER, z, OWNER)
    });
    assert_eq!(first, Ok(None));
    rows[USED].metric = [Some(LOW); 2];
    rows[PEER].metric = [Some(HIGH); 2];
    let mut now = S;
    for i in [USED, PEER] {
        versions[i] += 1;
        s.changed_profile(now, Some(&format!("{ROOT}/Settings/{}", i + 1)));
        now += 18_000_000;
    }
    for serial in 2..6 {
        now = now.max(s.deadline_ns().unwrap());
        let Some(op) = s.poll(ONE, serial, now, true).unwrap() else {
            continue;
        };
        let store = walk(rows, &versions, |z| {
            s.complete_profiles(op, now, file, OWNER, z, OWNER)
        });
        if let Some(store) = store.unwrap() {
            return (Some(store.selected), now - S);
        }
        if !s.unsettled() {
            break;
        }
    }
    (None, now - S)
}

#[test]
fn a_switched_off_profile_cannot_veto_the_choice_of_the_owner() {
    let mut rows = phone();
    assert_eq!(selected(&rows), Ok(Some(Slot::One)));
    let (stored, elapsed) = choose_sim2(&mut rows);
    assert_eq!(stored, Some(Slot::Two));
    // At once with the second write, not after the quiet window.
    assert!(elapsed <= 36_000_000, "{elapsed}");
}

#[test]
fn an_unclear_switched_off_profile_cannot_veto_either() {
    for metric in [
        [None; 2],
        [Some(HIGH), Some(LOW)],
        [Some(HIGH), None],
        [Some(-1); 2],
    ] {
        for at in [1, 2, STALE] {
            let mut rows = phone();
            rows[at].metric = metric;
            assert_eq!(selected(&rows), Ok(Some(Slot::One)));
            assert_eq!(choose_sim2(&mut rows).0, Some(Slot::Two));
            // Without an enabled preference it is still ambiguous.
            rows[PEER].metric = [Some(LOW); 2];
            assert!(selected(&rows).is_err());
        }
    }
}

#[test]
fn enabled_profiles_keep_every_refusal() {
    // Both SIMs preferred.
    let mut rows = phone();
    rows[PEER].metric = [Some(HIGH); 2];
    assert_eq!(selected(&rows), Ok(None));
    // An implicit or contradictory metric of an enabled profile.
    for at in [USED, PEER] {
        for metric in [[None; 2], [Some(HIGH), Some(LOW)], [Some(LOW), None]] {
            let mut rows = phone();
            rows[at].metric = metric;
            assert!(selected(&rows).is_err());
        }
    }
    // Data of the chosen SIM is off: only the old preference is left.
    let mut rows = phone();
    rows[USED].auto = false;
    assert_eq!(selected(&rows), Ok(Some(Slot::One)));
    rows[2].metric = [Some(HIGH); 2];
    assert_eq!(selected(&rows), Ok(None));
    // No preference at all.
    let mut rows = phone();
    rows[USED].metric = [Some(LOW); 2];
    rows[STALE].metric = [Some(LOW); 2];
    assert_eq!(selected(&rows), Ok(None));
}
