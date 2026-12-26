// SPDX-License-Identifier: GPL-2.0-or-later
//! Wi-Fi calling from a client on the bus to an ePDG and a registrar in
//! memory, through the manager and the provider of the service.
use super::super::super::wifi_wish::{ALLOWED, EARLY, FIRST, GET, ROAMING, SET};
use super::*;
use dbus::arg::{PropMap, Variant};

const FORBIDDEN: &str = "org.freedesktop.ModemManager1.Error.Core.WrongState";

/// The service refuses a call which could have started it.
fn local(mut call: Message) -> Message {
    call.set_auto_start(false);
    call
}

fn row(c: &Client<'_>, b: &mut Bench<'_>, slot: Slot) -> PropMap {
    let reply = c.ask(b, local(c.call(ROOT, EXT, GET))).unwrap();
    let (version, mut rows): (u32, HashMap<ObjectPath, PropMap>) = reply.read2().unwrap();
    assert_eq!(version, 1);
    rows.remove(&modem(slot)).unwrap()
}

fn on(row: &PropMap, key: &str) -> Option<bool> {
    Some(row.get(key)?.0.as_u64()? != 0)
}

fn state(row: &PropMap) -> &str {
    row["State"].0.as_str().unwrap()
}

fn wish(
    c: &Client<'_>,
    b: &mut Bench<'_>,
    slot: Slot,
    epoch: u64,
    words: &[(&str, bool)],
) -> std::result::Result<(), String> {
    let words: PropMap = words
        .iter()
        .map(|(w, v)| ((*w).into(), Variant(Box::new(*v) as Box<dyn RefArg>)))
        .collect();
    let call = c.call(ROOT, EXT, SET).append3(modem(slot), epoch, words);
    c.ask(b, local(call)).map(drop)
}

fn wait(c: &Client<'_>, b: &mut Bench<'_>, slot: Slot, wanted: &str) -> PropMap {
    for _ in 0..200 {
        let row = row(c, b, slot);
        if state(&row) == wanted {
            return row;
        }
    }
    panic!("{wanted}: {}", state(&row(c, b, slot)))
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_choice_reaches_the_operator_and_its_answer_the_client() {
    with(|b, c, _| {
        for slot in Slot::ALL {
            let r = row(c, b, slot);
            assert_eq!((on(&r, ALLOWED), state(&r)), (Some(false), "off"));
            for key in ["VoiceAvailable", "Registered", "CallOverWifi", "Roaming"] {
                assert_eq!(on(&r, key), Some(false), "{key}");
            }
            assert_eq!(on(&r, "CanChange"), Some(true));
        }
        let [one, two] = b.m.generations();
        b.wifi(Slot::One, "away").unwrap();
        wish(c, b, Slot::One, one, &[(ALLOWED, true)]).unwrap();
        let r = wait(c, b, Slot::One, "proven");
        assert_eq!(r["Proof"].0.as_str(), Some("certificate"));
        // An attempt is no registration, and no voice.
        assert_eq!(
            (on(&r, "Registered"), on(&r, "VoiceAvailable")),
            (Some(false), Some(false))
        );
        // The other line knows nothing of it, and gets its own answer.
        assert_eq!(state(&row(c, b, Slot::Two)), "off");
        b.wifi(Slot::One, "home").unwrap();
        b.wifi(Slot::Two, "away").unwrap();
        b.wifi(Slot::Two, "not-allowed").unwrap();
        wish(c, b, Slot::Two, two, &[(ALLOWED, true)]).unwrap();
        wait(
            c,
            b,
            Slot::Two,
            "epdg-refused-9000-non-3gpp-access-to-epc-not-allowed",
        );
        assert_eq!(state(&row(c, b, Slot::One)), "proven");
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn an_operator_without_a_certificate_waits_for_the_user() {
    with(|b, c, _| {
        let epoch = b.m.generations()[0];
        b.wifi(Slot::One, "no-certificate").unwrap();
        b.wifi(Slot::One, "away").unwrap();
        wish(c, b, Slot::One, epoch, &[(ALLOWED, true)]).unwrap();
        let r = wait(c, b, Slot::One, "needs-early-identity");
        assert_eq!(on(&r, EARLY), Some(false));
        wish(c, b, Slot::One, epoch, &[(EARLY, true)]).unwrap();
        let r = wait(c, b, Slot::One, "proven");
        assert_eq!(
            (on(&r, EARLY), r["Proof"].0.as_str()),
            (Some(true), Some("eap"))
        );
        assert_eq!(on(&row(c, b, Slot::Two), EARLY), Some(false));
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_roaming_card_waits_for_its_own_permission() {
    with(|b, c, _| {
        let epoch = b.m.generations()[0];
        b.wifi(Slot::One, "abroad-away").unwrap();
        wish(c, b, Slot::One, epoch, &[(ALLOWED, true)]).unwrap();
        let r = wait(c, b, Slot::One, "roaming");
        assert_eq!(on(&r, ROAMING), Some(false));
        wish(c, b, Slot::One, epoch, &[(ROAMING, true)]).unwrap();
        let r = wait(c, b, Slot::One, "proven");
        assert_eq!(on(&r, ROAMING), Some(true));
        assert_eq!(on(&row(c, b, Slot::Two), ROAMING), Some(false));
        // Off is off for everything.
        wish(c, b, Slot::One, epoch, &[(ALLOWED, false)]).unwrap();
        let r = wait(c, b, Slot::One, "off");
        assert_eq!(
            (on(&r, ALLOWED), on(&r, ROAMING)),
            (Some(false), Some(false))
        );
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn the_order_of_a_card_can_change_during_a_call_and_nothing_else_can() {
    with(|b, c, _| {
        let epoch = b.m.generations()[0];
        assert_eq!(on(&row(c, b, Slot::One), FIRST), Some(false));
        wish(c, b, Slot::One, epoch, &[(ALLOWED, true)]).unwrap();
        wait(c, b, Slot::One, "cellular");
        b.call(Slot::Two, true).unwrap();
        let error = wish(c, b, Slot::One, epoch, &[(FIRST, true), (ROAMING, true)]);
        assert!(error.unwrap_err().contains("CallActive"));
        wish(c, b, Slot::One, epoch, &[(FIRST, true)]).unwrap();
        // The next answer has it already.
        assert_eq!(on(&row(c, b, Slot::One), FIRST), Some(true));
        assert_eq!(on(&row(c, b, Slot::Two), FIRST), Some(false));
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_call_says_whether_it_goes_over_wifi() {
    use crate::bus::{CALL, OVER_WIFI};
    with(|b, _, _| {
        let mark = |b: &mut Bench<'_>| -> Vec<bool> {
            let objects = b.m.backend.objects();
            objects
                .map(|o| b.m.object_view(o)[CALL][OVER_WIFI].0.as_u64() == Some(1))
                .collect()
        };
        b.call(Slot::Two, true).unwrap();
        assert_eq!(mark(b), [false]);
        // Another line is no proof for this call.
        b.wifi(Slot::One, "call").unwrap();
        assert_eq!(mark(b), [false]);
        b.wifi(Slot::Two, "call").unwrap();
        assert_eq!(mark(b), [true]);
        b.wifi(Slot::Two, "call-ends").unwrap();
        assert_eq!(mark(b), [false]);
        b.wifi(Slot::Two, "call").unwrap();
        b.call(Slot::Two, false).unwrap();
        assert!(mark(b).iter().all(|on| !on));
    });
}

/// Every step a client can show, from the provider itself. After the end of a
/// registration no row says that it is there.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_line_which_stays_tells_every_step_and_its_end() {
    with(|b, c, _| {
        let slot = Slot::One;
        let epoch = b.m.generations()[0];
        let way = |c: &Client<'_>, b: &mut Bench<'_>| {
            let fields = c.status(b, slot);
            word(&fields, "voice_over").map(str::to_owned)
        };
        let next = |r: &PropMap| r.get("NextTryMs").and_then(|v| v.0.as_u64());
        b.wifi(slot, "sound").unwrap();
        b.wifi(slot, "away").unwrap();
        wish(c, b, slot, epoch, &[(ALLOWED, true)]).unwrap();
        let r = wait(c, b, slot, "connected");
        assert_eq!(on(&r, "Registered"), Some(false));
        assert_ne!(way(c, b).as_deref(), Some("wifi"));
        let r = wait(c, b, slot, "registered");
        assert_eq!((on(&r, "Registered"), next(&r)), (Some(true), None));
        assert_eq!(way(c, b).as_deref(), Some("wifi"));
        b.wifi(slot, "net-closes").unwrap();
        let r = wait(c, b, slot, "epdg-released");
        assert_eq!(on(&r, "Registered"), Some(false));
        let now = a22x_n084_io::clock().unwrap().boot_ns / 1_000_000;
        assert!((now - 5000..now + 5000).contains(&next(&r).unwrap()));
        assert_ne!(way(c, b).as_deref(), Some("wifi"));
        wait(c, b, slot, "registered");
        for (happens, state) in [("wifi-off", "no-wifi"), ("portal", "no-internet")] {
            b.wifi(slot, happens).unwrap();
            let r = wait(c, b, slot, state);
            assert_eq!((on(&r, "Registered"), next(&r)), (Some(false), None));
        }
        b.wifi(slot, "wifi-on").unwrap();
        wait(c, b, slot, "registered");
        // The other line has never been anywhere but in its mobile network.
        let r = row(c, b, Slot::Two);
        assert_eq!((state(&r), on(&r, "Registered")), ("off", Some(false)));
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_call_over_wifi_has_a_quality_and_a_way() {
    use crate::bus::{CALL, WIFI_QUALITY};
    with(|b, c, _| {
        let slot = Slot::Two;
        let quality = |r: &PropMap| Some(r.get("CallQuality")?.0.as_str()?.to_owned());
        let over = |c: &Client<'_>, b: &mut Bench<'_>, slot| {
            word(&c.status(b, slot), "call_over").map(str::to_owned)
        };
        assert_eq!(over(c, b, slot), None);
        b.call(slot, true).unwrap();
        assert_eq!(over(c, b, slot).as_deref(), Some("ims"));
        assert_eq!(quality(&row(c, b, slot)), None);
        b.wifi(slot, "call").unwrap();
        assert_eq!(over(c, b, slot).as_deref(), Some("wifi"));
        for (happens, wanted) in [
            ("fine", "good"),
            ("losing", "losing"),
            ("mute", "silent"),
            ("fine", "good"),
            ("weak", "weak-wifi"),
            ("fine", "good"),
        ] {
            b.wifi(slot, happens).unwrap();
            let mut told = None;
            for _ in 0..200 {
                told = quality(&row(c, b, slot));
                if told.as_deref() == Some(wanted) {
                    break;
                }
            }
            assert_eq!(told.as_deref(), Some(wanted));
            let object = b.m.backend.objects().next().unwrap();
            let view = b.m.object_view(object);
            assert_eq!(view[CALL][WIFI_QUALITY].0.as_str(), Some(wanted));
        }
        assert_eq!(quality(&row(c, b, Slot::One)), None);
        assert_eq!(over(c, b, Slot::One), None);
        b.wifi(slot, "call-ends").unwrap();
        assert_eq!(over(c, b, slot).as_deref(), Some("ims"));
        assert_eq!(quality(&row(c, b, slot)), None);
        b.call(slot, false).unwrap();
        assert_eq!(over(c, b, slot), None);
    });
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0"]
fn a_choice_is_for_one_card_and_never_during_a_call() {
    with(|b, c, _| {
        let old = b.m.generations()[1];
        wish(c, b, Slot::Two, old, &[(ALLOWED, true)]).unwrap();
        b.serve(Duration::from_millis(60)).unwrap();
        assert_eq!(on(&row(c, b, Slot::Two), ALLOWED), Some(true));
        // Unknown words change nothing.
        assert!(wish(c, b, Slot::Two, old, &[("Other", true)]).is_err());
        // The end of a call is a change, too.
        let signals = |b: &mut Bench<'_>| {
            b.serve(Duration::from_millis(60)).unwrap();
            let mut n = 0;
            while let Some(m) = c.bus.channel().pop_message() {
                n += u32::from(m.member().as_deref() == Some("WifiCallingChanged"));
            }
            n
        };
        c.bus
            .add_match_no_cb("type='signal',member='WifiCallingChanged'")
            .unwrap();
        c.bus.channel().read_write(Some(Duration::ZERO)).unwrap();
        signals(b);
        for busy in [true, false] {
            b.call(Slot::One, busy).unwrap();
            b.serve(Duration::from_millis(60)).unwrap();
            c.bus
                .channel()
                .read_write(Some(Duration::from_millis(50)))
                .unwrap();
            assert_eq!(signals(b), 1, "{busy}");
            for slot in Slot::ALL {
                assert_eq!(on(&row(c, b, slot), "CanChange"), Some(!busy));
            }
            let done = wish(c, b, Slot::Two, old, &[(ALLOWED, true)]);
            assert_eq!(done.is_err(), busy);
        }
        // Another card in the same holder: off, and closed to the old answer.
        b.swap(Slot::Two).unwrap();
        b.serve(Duration::from_millis(200)).unwrap();
        let new = b.m.generations()[1];
        assert_ne!(new, old);
        let late = wish(c, b, Slot::Two, old, &[(EARLY, true)]);
        assert_eq!(late.unwrap_err(), FORBIDDEN);
        let r = row(c, b, Slot::Two);
        assert_eq!((on(&r, ALLOWED), state(&r)), (Some(false), "off"));
    });
}
