//! Synthetic MM routing, before n084's separate per-slot frame encoder.
use super::*;
use a22x_audio_core::Signal;

const CUT: VoiceCut = VoiceCut { calls: 17, sec: 35 };

fn attempt(slot: Slot, tag: u64) -> Attempt {
    let owner = Binding {
        slot,
        generation: 30 + u64::from(slot.number()),
    };
    Attempt::fixture(tag, owner, tag, 0)
}

fn check<'a>(
    request: impl Fn() -> Output<'a>,
    expected: impl Fn(Command<'a>) -> bool,
    receipt: Receipt,
) {
    for slot in Slot::ALL {
        // Independent attempts. A busy open maps to Aborted, an outstanding
        // barrier to InProgress, and EBUSY on write or close to Unknown.
        for (tag, result) in [
            (70, Err(Error::Aborted)),
            (71, Err(Error::InProgress)),
            (72, Ok(Delivery::Unknown)),
            (73, Ok(Delivery::Written)),
        ] {
            let a = attempt(slot, tag);
            let route = Route::prepare(
                a,
                request(),
                |owner| {
                    assert_eq!(owner, a.owner);
                    Ok(CUT)
                },
                |owner, sec| {
                    assert_eq!(owner, a.owner);
                    Ok(if sec { CUT.sec } else { CUT.calls })
                },
            )
            .unwrap();
            let other = attempt(Slot::ALL[1 - slot as usize], 69);
            let previous =
                (result != Ok(Delivery::Written)).then_some((other.owner, other.tag, 11));
            let mut sms = previous;
            let mut events = VecDeque::new();
            let mut calls = 0;
            let actual = route.issue(&mut sms, &mut events, |owner, serial, command| {
                calls += 1;
                assert_eq!((owner, serial), (a.owner, tag));
                assert!(expected(command));
                result.map(|delivery| (delivery, 91))
            });
            assert_eq!(calls, 1);
            assert_eq!(actual, result);
            if result == Ok(Delivery::Written) {
                match receipt {
                    Receipt::Sms(floor) => {
                        assert_eq!(sms, Some((a.owner, tag, floor)));
                        assert!(events.is_empty());
                        continue;
                    }
                    Receipt::Event => {
                        let event = events.pop_front().unwrap();
                        assert_eq!((event.owner, event.tag, event.stamp_ms), (a.owner, tag, 91));
                        assert_eq!((event.kind, event.command, event.sequence), (1, 0, 0));
                        assert!(event.sec.is_none() && event.data.is_empty());
                    }
                    Receipt::None => {}
                }
            }
            assert_eq!(sms, previous);
            assert!(events.is_empty());
        }
    }
}

#[test]
fn call_and_background_routes_keep_the_bound_slot_on_busy_unknown_and_success() {
    check(
        || Output::Dial("0000"),
        |c| matches!(c, Command::VoiceStart { number: "0000" }),
        Receipt::Event,
    );
    for cut in [None, Some(CUT)] {
        check(
            || Output::Answer(cut),
            |c| matches!(c, Command::VoiceAnswer),
            Receipt::Event,
        );
        check(
            || Output::Hangup(cut),
            |c| matches!(c, Command::VoiceHangup),
            Receipt::Event,
        );
    }
    let mut body = [0; 85];
    body[..2].copy_from_slice(&[4, 255]);
    check(
        || Output::Pair(&body, CUT),
        |c| matches!(c, Command::VoiceManage(b) if b == &body),
        Receipt::Event,
    );
    check(
        || Output::Inventory,
        |c| matches!(c, Command::VoiceList),
        Receipt::None,
    );
    #[cfg(not(feature = "guest"))]
    check(
        || Output::ModeGet,
        |c| matches!(c, Command::ModeGet),
        Receipt::None,
    );
    #[cfg(not(feature = "guest"))]
    check(
        || Output::NrConfigGet,
        |c| matches!(c, Command::NrConfigGet),
        Receipt::None,
    );
    check(
        || Output::Tone(Signal::CsStart { ascii: b'D' }),
        |c| matches!(c, Command::ToneStart(b'D')),
        Receipt::None,
    );
    check(
        || Output::Tone(Signal::CsStop),
        |c| matches!(c, Command::ToneStop),
        Receipt::None,
    );
    #[cfg(all(feature = "service", not(feature = "guest")))]
    check(
        || Output::Tone(Signal::Ims { event: 11 }),
        |c| matches!(c, Command::ImsTone(b'#')),
        Receipt::None,
    );
}

#[test]
fn sms_and_ussd_use_different_cursors_and_only_credit_complete_delivery() {
    check(
        || Output::Lookup,
        |c| matches!(c, Command::SmsLookup),
        Receipt::Sms(CUT.calls),
    );
    let centre = [1, 0x81];
    let tpdu = [0x41, 0, 1, 0x81, 0xf0, 0, 8, 8, 5, 0, 3, 7, 3, 2, 0, 0x41];
    check(
        || Output::Submit {
            centre: &centre,
            tpdu: &tpdu,
            number: 2,
            total: 3,
        },
        |c| {
            matches!(c, Command::SmsSubmit { centre: sc, tpdu: bytes, part: 2, total: 3 }
                if sc == centre && bytes == tpdu)
        },
        Receipt::Sms(CUT.calls),
    );
    let mut cancel = [0; 185];
    cancel[0] = 3;
    for cut in [None, Some(CUT.sec)] {
        check(
            || Output::Ussd(&cancel, cut),
            |c| matches!(c, Command::Ussd(b) if b == &cancel),
            Receipt::Event,
        );
    }
}

#[test]
fn stale_or_busy_cut_cannot_produce_a_route() {
    for slot in Slot::ALL {
        let a = attempt(slot, 81);
        for output in [
            Output::Answer(Some(CUT)),
            Output::Hangup(Some(CUT)),
            Output::Pair(&[0; 85], CUT),
        ] {
            let stale = VoiceCut {
                calls: CUT.calls + 1,
                ..CUT
            };
            assert!(matches!(
                Route::prepare(a, output, |_| Ok(stale), |_, _| unreachable!()),
                Err(Error::Stale)
            ));
        }
        assert!(matches!(
            Route::prepare(
                a,
                Output::Answer(Some(CUT)),
                |_| Err(Error::InProgress),
                |_, _| unreachable!()
            ),
            Err(Error::InProgress)
        ));
        assert!(matches!(
            Route::prepare(
                a,
                Output::Lookup,
                |_| unreachable!(),
                |_, _| Err(Error::InProgress)
            ),
            Err(Error::InProgress)
        ));
        assert!(matches!(
            Route::prepare(
                a,
                Output::Ussd(&[0; 185], Some(CUT.sec)),
                |_| unreachable!(),
                |_, _| Ok(CUT.sec + 1)
            ),
            Err(Error::Stale)
        ));
    }
}
