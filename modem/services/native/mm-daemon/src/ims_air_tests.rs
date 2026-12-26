// SPDX-License-Identifier: GPL-2.0-or-later
//! Real plans of a call, carried out without a modem.
use super::*;
use cp::{Command, Event, State, Update, Verdict};

fn way() -> Shared {
    let ip = |s: &str| s.parse().unwrap();
    let session = Session::new(ip("2001:db8::1"), ip("2001:db8::2"), None).unwrap();
    let owner = Binding {
        slot: a22x_ims_runtime::Slot::Two,
        generation: 3,
    };
    Air::new(owner, session)
}

const BODY: &str = "v=0\r\nm=audio 4800 RTP/AVP 116\r\na=rtpmap:116 AMR-WB/16000/1\r\na=fmtp:116 octet-align=1\r\na=sendrecv\r\n";

fn profile(owner: Binding) -> cp::Profile {
    cp::Profile::from_hex(
        owner,
        super::super::routes::nothing(),
        Some("00101"),
        &[("00101", 0)],
    )
    .unwrap()
}

fn start(owner: Binding, body: Option<&str>) -> cp::Plan {
    let (local, remote) = ("2001:db8::1", "2001:db8::9");
    let remote = (remote.parse().unwrap(), 4800);
    cp::media_start(
        &profile(owner),
        local.parse().unwrap(),
        remote,
        body,
        false,
        true,
    )
    .unwrap()
}

/// Every step gets the answer which the form of the modem's receipts allows.
fn run(state: &mut State, air: &Shared, serial: u64, plan: cp::Plan) -> cp::Report {
    let owner = air.borrow().owner();
    let mut now = serial * 10_000_000_000;
    let mut intent = state.prepare(owner, serial, now, plan).unwrap();
    loop {
        let token = intent.token;
        let answer = air.borrow_mut().perform(&intent);
        let before = air.borrow_mut().step();
        let sent = Event::Sent {
            token,
            before_seq: before.into(),
        };
        let mut update = state.observe(owner, now, sent).unwrap();
        if matches!(update, Update::Pending) {
            update = if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                let done = answer != Answer::Now(false);
                let clip =
                    crate::wire::ims_cp_receipt::Clip::own(owner, intent.command, before, done);
                let clip = clip.unwrap();
                let line = clip.line();
                state.observe(owner, now, Event::Record { token, line })
            } else {
                now += 100_000_000;
                state.observe(owner, now, Event::Tick(token))
            }
            .unwrap();
        }
        match update {
            Update::Next(next) => intent = next,
            Update::Complete(report) => return report,
            Update::Pending => panic!("no answer to {:?}", intent.command),
        }
    }
}

#[test]
fn a_call_starts_changes_and_stops_in_this_order() {
    let air = way();
    let owner = air.borrow().owner();
    let mut state = State::new(owner);
    let report = run(&mut state, &air, 1, start(owner, Some(BODY)));
    assert!(report.all_ok());
    let mut orders = std::mem::take(&mut air.borrow_mut().orders);
    let [Order::Start(sound)] = orders.make_contiguous() else {
        panic!("no start")
    };
    assert!(sound.aligned && sound.codec.is_some_and(|c| c.payload == 116));
    assert_eq!(sound.remote.1, 4800);
    // A new description in the call: the old sound ends first.
    assert!(run(&mut state, &air, 2, start(owner, Some(BODY))).all_ok());
    let mut orders = std::mem::take(&mut air.borrow_mut().orders);
    assert!(matches!(
        orders.make_contiguous(),
        [Order::Stop, Order::Start(_)]
    ));
    let stop = cp::media_stop(&profile(owner), true);
    assert!(run(&mut state, &air, 3, stop).all_ok());
    assert_eq!(air.borrow().orders, [Order::Stop]);
}

#[test]
fn what_only_a_modem_needs_is_done_at_once() {
    let air = way();
    let owner = air.borrow().owner();
    let mut state = State::new(owner);
    use cp::Registration::*;
    for (serial, step) in (1..).zip([
        ApplicationStart,
        SetRegistered(false),
        SetRegistered(true),
        ApplicationStop { stopped: true },
    ]) {
        let report = run(&mut state, &air, serial, cp::ims_state(step, 5).unwrap());
        assert!(report.all_ok());
    }
    let list = cp::call_list("+4900000", Some(5), true).unwrap();
    assert!(run(&mut state, &air, 9, list).all_ok());
    assert!(air.borrow().orders.is_empty());
}

#[test]
fn without_a_codec_or_a_tunnel_the_start_is_refused() {
    for up in [true, false] {
        let air = way();
        air.borrow_mut().up = up;
        let owner = air.borrow().owner();
        let body = (!up).then_some(BODY);
        let report = run(&mut State::new(owner), &air, 1, start(owner, body));
        let failure = report.failure.unwrap();
        assert_eq!(
            (failure.command, failure.verdict),
            (Command::Media, Verdict::Refused)
        );
        assert!(air.borrow().orders.is_empty());
        assert_eq!(air.borrow().session().is_some(), up);
    }
}
