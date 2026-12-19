use a22x_telephony::{
    passive::{healthy_run, Failure, Pair, Window, MAX_STATE},
    registration::Registration,
};

const SECOND: u64 = 1_000_000_000;
const RUN: u64 = 41_333_789_012;
const FIRST: u32 = 41_333;

fn state(run: u64) -> String {
    format!("stop=0 finished=0 error=0 blocked=0 t_first={}\nd17q_v=1 d17d_v=1 d17e_run={run} d17d_run={run}\nrsrp=-115 call=0xabc fs_total=18446744073709551615\n",
        (run/1_000_000) as u32)
}

fn row(event: u64, cs: u8, ps: u8, act: u8) -> String {
    format!("version=2 run_ns={RUN} channel=195 boundary=9 card_event=9 cs_event={} ps_event={} epoch=5 events={} status=READY cs={cs} ps={ps} cs_act={act} ps_act={act}\n",
            event,event+1,event+1)
}

fn observe(
    window: &mut Window,
    ns: u64,
    first: &str,
    second: &str,
) -> Result<a22x_telephony::passive::Projection, Failure> {
    let s = state(RUN);
    window.observe(
        ns,
        FIRST,
        Pair {
            state: [s.as_bytes(); 3],
            sim2: [first.as_bytes(), second.as_bytes()],
        },
    )
}

#[test]
fn health_requires_canonical_complete_nonduplicated_fields() {
    let source = state(RUN);
    assert_eq!(healthy_run(source.as_bytes(), FIRST), Ok(RUN));
    for field in ["blocked", "stop", "error", "finished"] {
        let changed = source.replace(&format!("{field}=0"), &format!("{field}=1"));
        assert_eq!(
            healthy_run(changed.as_bytes(), FIRST),
            Err(Failure::Unhealthy)
        );
        let omitted = source.replace(&format!("{field}=0"), "ignored=0");
        assert_eq!(healthy_run(omitted.as_bytes(), FIRST), Err(Failure::State));
    }
    for bad in [
        "",
        "t_first=1\n",
        "state=1",
        "state=1\n\n",
        "call=0xabc\n",
        "unrecognized\n",
        "state=0xabcdefffe\n",
        "state=000\n",
        "state=-0\n",
        "state=+1\n",
        "state=18446744073709551616\n",
        "state=-2147483649\n",
        "status=READY\n",
        "a=0\tb=0\n",
        "a=0\rb=0\n",
        "foo=A\n",
        "X=1\n",
        "a=1  b=2\n",
    ] {
        let invalid = if bad.is_empty() {
            source.trim_end().to_owned()
        } else {
            format!("{source}{bad}")
        };
        assert_eq!(
            healthy_run(invalid.as_bytes(), FIRST),
            Err(Failure::State),
            "{bad}"
        );
    }
    assert_eq!(
        healthy_run(&[b'0'; MAX_STATE + 1], FIRST),
        Err(Failure::State)
    );
    assert_eq!(
        healthy_run(source.as_bytes(), FIRST + 1),
        Err(Failure::Generation)
    );
    let mixed = source.replace(&format!("d17e_run={RUN}"), &format!("d17e_run={}", RUN + 1));
    assert_eq!(
        healthy_run(mixed.as_bytes(), FIRST),
        Err(Failure::Generation)
    );
}

#[test]
fn all_brackets_and_both_rows_must_belong_to_one_run() {
    let old = state(RUN);
    let new = state(RUN + 17);
    let normal = row(17, 6, 6, 33);
    let other = normal.replace(&RUN.to_string(), &(RUN + 17).to_string());
    for idx in 0..5 {
        let mut state = [old.as_bytes(); 3];
        let mut sim2 = [normal.as_bytes(); 2];
        if idx < 3 {
            state[idx] = new.as_bytes()
        } else {
            sim2[idx - 3] = other.as_bytes()
        }
        let mut w = Window::default();
        assert_eq!(
            w.observe(0, FIRST, Pair { state, sim2 }),
            Err(Failure::Generation)
        );
        assert_eq!(
            observe(&mut w, 1, &normal, &normal),
            Err(Failure::Generation)
        );
    }
    // Same u32 milliseconds after wraparound still cannot replace the owner.
    let later = RUN + (1u64 << 32) * 1_000_000;
    let mut w = Window::default();
    observe(&mut w, 0, &normal, &normal).unwrap();
    let row = normal.replace(&RUN.to_string(), &later.to_string());
    let state = state(later);
    assert_eq!(
        w.observe(
            1,
            FIRST,
            Pair {
                state: [state.as_bytes(); 3],
                sim2: [row.as_bytes(); 2]
            }
        ),
        Err(Failure::Generation)
    );
}

#[test]
fn domain_projection_is_never_an_admission() {
    for (cs, ps, act, registration, tech, pre) in [
        (2, 2, 1, 1, 2, Registration::Packet),
        (2, 2, 2, 1, 8, Registration::Packet),
        (6, 6, 3, 5, 16, Registration::Packet),
        (6, 6, 33, 5, 16384, Registration::Packet),
        (2, 6, 33, 4, 16384, Registration::Packet),
        (1, 1, 33, 4, 0, Registration::Wait),
        (1, 2, 254, 1, 0, Registration::Wait),
    ] {
        let line = row(16, cs, ps, act);
        let value = observe(&mut Window::default(), 0, &line, &line).unwrap();
        assert_eq!(
            (
                value.registration,
                value.access_technologies,
                value.prerequisite
            ),
            (registration, tech, pre)
        );
    }
    // A report older than a replacement card witness cannot be attributed.
    let line = row(16, 2, 2, 33)
        .replace("card_event=9", "card_event=18")
        .replace("events=17", "events=18");
    let value = observe(&mut Window::default(), 0, &line, &line).unwrap();
    assert_eq!(
        (
            value.registration,
            value.access_technologies,
            value.prerequisite
        ),
        (4, 0, Registration::Wait)
    );
}

#[test]
fn interrupted_circuit_and_regression_are_seen_in_first_half_of_pair() {
    let mut w = Window::default();
    let a = row(16, 6, 1, 3);
    let b = row(20, 1, 1, 3);
    let c = row(22, 6, 1, 3);
    assert_eq!(
        observe(&mut w, 0, &a, &a).unwrap().prerequisite,
        Registration::Wait
    );
    assert_eq!(
        observe(&mut w, 20 * SECOND, &b, &c).unwrap().prerequisite,
        Registration::Wait
    );
    assert_eq!(
        observe(&mut w, 40 * SECOND, &c, &c).unwrap().prerequisite,
        Registration::Circuit
    );
    assert_eq!(
        observe(&mut w, 41 * SECOND, &b, &c),
        Err(Failure::Regression)
    );
    assert_eq!(
        observe(&mut w, 42 * SECOND, &c, &c),
        Err(Failure::Regression)
    );
}

#[test]
fn changing_witness_bad_row_and_reversed_time_are_terminal() {
    let a = row(16, 2, 2, 33);
    let b = row(20, 2, 2, 33).replace("card_event=9", "card_event=19");
    let mut w = Window::default();
    assert_eq!(observe(&mut w, 1, &a, &b), Err(Failure::CardChanged));
    let mut w = Window::default();
    assert_eq!(observe(&mut w, 1, &a, "truncated"), Err(Failure::Record));
    let mut w = Window::default();
    observe(&mut w, 1, &a, &a).unwrap();
    assert_eq!(observe(&mut w, 0, &a, &a), Err(Failure::Clock));
}
