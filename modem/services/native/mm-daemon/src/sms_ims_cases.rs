//! One part on either way, never on both without a proof.
use super::tests::{advance, centre, setup, setup_jobs, Memory};
use super::*;
use a22x_ims_runtime::service::dispatch::{
    sms::engine::Event as Said, sms::submit::Act, SmsCommand,
};
use a22x_telephony::{backend::SmsState, subscription::Slot};
use ims_sms::Scope;

const WORKER: u64 = 5;

fn offer(w: &mut Work, owner: Binding, epoch: u64) -> Scope {
    let scope = Scope {
        owner,
        worker: WORKER,
        epoch,
    };
    w.messages.line(owner, Some(scope), Some(true), true);
    scope
}

fn say(w: &mut Work, owner: Binding, serial: u64, act: Act, reference: u8) {
    let event = Said::Settled {
        serial,
        act,
        reference,
    };
    w.ims_sms_event(owner, WORKER, event, 6).unwrap();
}

/// The first part of the first job is with the network.
fn handed(slot: Slot) -> (Work, Backend, Memory, [sms::Intent; 2]) {
    let (mut w, mut b, mut io, jobs) = setup(slot);
    let owner = jobs[0].owner;
    centre(&mut w, &mut b, &mut io, owner);
    offer(&mut w, owner, 7);
    advance(&mut w, &mut b, &mut io, 5);
    // The modem has only been asked for the service centre.
    assert_eq!(io.writes, [(owner, 1, false)]);
    let Some(SmsCommand::Submit { epoch, serial, .. }) = w.ims_sms_command(owner, WORKER) else {
        panic!("no order")
    };
    assert_eq!((epoch, serial), (7, jobs[0].serial));
    assert!(w.ims_sms_command(owner, WORKER).is_none());
    for now in 6..9 {
        io.fresh = now;
        advance(&mut w, &mut b, &mut io, now);
    }
    assert!(io.writes.len() == 1 && w.completed.is_empty());
    (w, b, io, jobs)
}

#[test]
fn the_word_of_the_centre_is_the_result_and_the_modem_never_hears_of_it() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, jobs) = handed(slot);
        let owner = jobs[0].owner;
        // Neither the other line, another worker nor another part counts.
        say(&mut w, jobs[1].owner, jobs[0].serial, Act::Done, 1);
        say(&mut w, owner, jobs[0].serial + 9, Act::Done, 1);
        let event = Said::Settled {
            serial: jobs[0].serial,
            act: Act::Done,
            reference: 1,
        };
        w.ims_sms_event(owner, WORKER + 1, event, 6).unwrap();
        advance(&mut w, &mut b, &mut io, 9);
        assert!(w.completed.is_empty());
        say(&mut w, owner, jobs[0].serial, Act::Done, 0x42);
        advance(&mut w, &mut b, &mut io, 10);
        assert!(matches!(
            w.completed[0].result,
            Ok(Response::SmsSent {
                reference: 0x42,
                ..
            })
        ));
        assert_eq!(w.sms.state(&b, jobs[0].id), Ok(SmsState::Sent));
        assert!(io.writes.len() == 1 && !io.stopped && w.message.is_none());
        assert_eq!(io.settled, [1, 2]);
    }
}

#[test]
fn a_proven_refusal_gives_the_same_part_to_the_modem_once() {
    for slot in Slot::ALL {
        let (mut w, mut b, mut io, jobs) = handed(slot);
        let owner = jobs[0].owner;
        say(&mut w, owner, jobs[0].serial, Act::FallbackNas, 0);
        io.fresh = 10;
        advance(&mut w, &mut b, &mut io, 10);
        // Under the marker which the part already had.
        assert_eq!(io.writes, [(owner, 1, false), (owner, 2, true)]);
        say(&mut w, owner, jobs[0].serial, Act::FallbackNas, 0);
        advance(&mut w, &mut b, &mut io, 11);
        assert_eq!(io.writes.len(), 2);
        // Without a reply of the modem the old pause of the line holds.
        advance(&mut w, &mut b, &mut io, jobs[0].deadline_ns);
        assert!(w.sms.uncertain(slot));
        w.sms
            .release_uncertain(&mut b, jobs[0].deadline_ns)
            .unwrap();
        w.sms
            .release_uncertain(&mut b, jobs[0].deadline_ns + 1)
            .unwrap();
        assert!(w.sms.uncertain(slot));
    }
}

#[test]
fn an_unknown_end_stays_unknown_and_nothing_is_sent_again() {
    for slot in Slot::ALL {
        for how in 0..3 {
            let (mut w, mut b, mut io, jobs) = handed(slot);
            let owner = jobs[0].owner;
            let mut at = 10;
            match how {
                0 => say(&mut w, owner, jobs[0].serial, Act::Unknown, 0),
                // The registration is gone and never said anything.
                1 => w.messages.line(owner, None, None, false),
                _ => at = jobs[0].deadline_ns,
            }
            advance(&mut w, &mut b, &mut io, at);
            assert_eq!(io.writes.len(), 1, "{how}");
            assert!(matches!(
                w.completed[0].result,
                Err(Error::Aborted | Error::Timeout)
            ));
            assert_eq!(w.sms.state(&b, jobs[0].id), Ok(SmsState::Uncertain));
            assert!(!io.stopped);
            // What comes later finds nothing to change.
            say(&mut w, owner, jobs[0].serial, Act::FallbackNas, 0);
            advance(&mut w, &mut b, &mut io, at + 1);
            assert_eq!(io.writes.len(), 1);
            // No reply of the modem is outstanding: the line is free again.
            w.sms.release_uncertain(&mut b, at + 1).unwrap();
            assert!(!w.sms.uncertain(slot));
        }
    }
}

#[test]
fn an_order_which_nobody_took_goes_to_the_modem() {
    let (mut w, mut b, mut io, jobs) = setup(Slot::One);
    let owner = jobs[0].owner;
    centre(&mut w, &mut b, &mut io, owner);
    offer(&mut w, owner, 7);
    advance(&mut w, &mut b, &mut io, 5);
    // Another registration before the dispatcher asked for the order.
    offer(&mut w, owner, 8);
    assert!(w.ims_sms_command(owner, WORKER).is_none());
    io.fresh = 9;
    advance(&mut w, &mut b, &mut io, 9);
    assert_eq!(io.writes, [(owner, 1, false), (owner, 2, true)]);
}

#[test]
fn every_part_asks_for_the_way_again() {
    let (mut w, mut b, mut io, jobs) = setup_jobs([(Slot::Two, 1, 200), (Slot::One, 1, 1)], false);
    let owner = jobs[0].owner;
    centre(&mut w, &mut b, &mut io, owner);
    offer(&mut w, owner, 7);
    advance(&mut w, &mut b, &mut io, 5);
    assert!(w.ims_sms_command(owner, WORKER).is_some());
    say(&mut w, owner, jobs[0].serial, Act::Done, 1);
    // The service of messages ends between the parts, the line stays.
    let scope = w.messages.part.as_ref().unwrap().scope;
    advance(&mut w, &mut b, &mut io, 6);
    w.messages.line(owner, Some(scope), Some(true), false);
    io.fresh = 8;
    advance(&mut w, &mut b, &mut io, 8);
    assert!(w.completed.is_empty());
    assert_eq!(io.writes, [(owner, 1, false), (owner, 3, true)]);
}

#[test]
fn a_line_without_the_offer_and_a_call_for_help_stay_with_the_modem() {
    for (echo, number) in [(false, "00"), (true, "112")] {
        let (mut w, mut b, mut io, jobs) = setup(Slot::One);
        let owner = jobs[0].owner;
        assert_eq!(help(number, &b, owner), number == "112");
        centre(&mut w, &mut b, &mut io, owner);
        // The other line has the offer. It is of no use here.
        offer(&mut w, jobs[1].owner, 7);
        if echo {
            continue;
        }
        advance(&mut w, &mut b, &mut io, 5);
        assert_eq!(io.writes.last(), Some(&(owner, 2, true)));
    }
}
