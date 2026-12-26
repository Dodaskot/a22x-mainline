// SPDX-License-Identifier: GPL-2.0-or-later
//! NetworkManager asks for SIM2 data as soon as the SIM appears, up to a
//! minute before the card has its LTE profile. A refusal makes it give up
//! after a few attempts, until the next change of the device. As D18 did,
//! keep the one original request and answer it when the line is ready. It is
//! not staged in the data service: that would occupy the line which the
//! profile is waiting for.
use super::{failure, Binding, Manager, Message, Result, Slot};
use crate::bus::{modem, SIMPLE};

/// NetworkManager itself waits 120 s.
const WAIT_NS: u64 = 100_000_000_000;

#[derive(Default)]
pub(super) struct Waiting([Option<Held>; 2]);

/// While a request waits, the service looks at it at least this often. Its
/// wait ends with a change of the data or the profile, which the modem
/// reports anyway, or at its own end.
const PACE_NS: u64 = 1_000_000_000;

impl Waiting {
    /// Which SIMs have a held Connect.
    pub(super) fn held(&self) -> [bool; 2] {
        [self.0[0].is_some(), self.0[1].is_some()]
    }

    /// The turn a left-out service still owes the held requests. Before,
    /// a held request kept every turn, seven per second, and NetworkManager
    /// asking again every few seconds kept one held for good.
    /// Calm may sample this repeatedly before a full turn. Only an actual
    /// check of the held request can advance its next deadline.
    pub(super) fn rest_deadline(&self) -> Option<u64> {
        self.0
            .iter()
            .flatten()
            .map(|held| held.until_ns.min(held.checked_ns.saturating_add(PACE_NS)))
            .min()
    }
}

struct Held {
    request: Message,
    owner: Binding,
    until_ns: u64,
    checked_ns: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Wait,
    /// Hand it to the ordinary admission, whose answer is final.
    Perform,
    /// The SIM of this request is gone.
    Withdraw,
}

fn verdict(
    held: (Binding, u64),
    owner: Binding,
    now_ns: Option<u64>,
    waits: impl FnOnce() -> bool,
) -> Verdict {
    if held.0 != owner {
        Verdict::Withdraw
    } else if now_ns.is_none_or(|now| now >= held.1) || !waits() {
        Verdict::Perform
    } else {
        Verdict::Wait
    }
}

fn simple(m: &Message, slot: Slot, member: &str) -> bool {
    m.path().as_deref() == Some(&*modem(slot))
        && m.interface().as_deref() == Some(SIMPLE)
        && m.member().as_deref() == Some(member)
}

impl Manager<'_> {
    /// NetworkManager sees the modem before the second half of the service
    /// may write. A refusal there made it ask again without any pause.
    fn writes_wait(&self) -> bool {
        self.policy
            .is_some_and(|p| !p.permit_write(self.connection, None))
    }

    fn connect_waits(&self, owner: Binding) -> bool {
        // The user has switched the radio off: there is nothing to wait for.
        !self.work.flight
            && (self.writes_wait() || self.data.as_ref().is_some_and(|d| d.connect_waits(owner)))
    }

    /// Take the request out of the ordinary course, or hand it back.
    pub(super) fn hold_connect(&mut self, m: Message) -> Result<Option<Message>> {
        let of = |member| Slot::ALL.into_iter().find(|s| simple(&m, *s, member));
        let connect = of("Connect");
        let Some(slot) = connect.or_else(|| of("Disconnect")) else {
            return Ok(Some(m));
        };
        // A caller that asks again, or wants no connection any more, has
        // given the earlier request up.
        if self.waiting.0[slot as usize]
            .as_ref()
            .is_some_and(|held| held.request.sender() == m.sender())
        {
            self.withdraw_connect(slot, "Cancelled")?;
        }
        let owner = self.backend.line(slot).owner;
        let now = a22x_n084_io::clock().ok().map(|c| c.boot_ns);
        let (Some(now), true, true) = (
            now,
            connect.is_some(),
            self.waiting.0[slot as usize].is_none(),
        ) else {
            return Ok(Some(m));
        };
        if !self.connect_waits(owner) {
            return Ok(Some(m));
        }
        let moving = self
            .data
            .as_ref()
            .and_then(crate::data::Controller::moving_to);
        let unsettled = self
            .data
            .as_ref()
            .is_some_and(crate::data::Controller::choice_unsettled);
        crate::note(match slot {
            _ if self.writes_wait() => "data request waits until the service may write",
            _ if moving == Some(slot) || unsettled => {
                "data request waits until mobile data moves to its SIM"
            }
            _ if self.data.as_ref().is_some_and(|d| d.unregistered(slot)) => match slot {
                Slot::One => "SIM1 data request waits for its packet registration",
                Slot::Two => "SIM2 data request waits for its packet registration",
            },
            Slot::One => "SIM1 data request waits for an address",
            Slot::Two
                if self.data.as_ref().is_some_and(|d| {
                    d.data_sim() == Some(Slot::Two) && d.carrier() == Some(Slot::One)
                }) =>
            {
                "SIM2 data request waits for the data lane"
            }
            Slot::Two => "SIM2 data request waits for the profile or interface",
        });
        self.waiting.0[slot as usize] = Some(Held {
            request: m,
            owner,
            until_ns: now.saturating_add(WAIT_NS),
            checked_ns: now,
        });
        Ok(None)
    }

    fn withdraw_connect(&mut self, slot: Slot, code: &str) -> Result<()> {
        match self.waiting.0[slot as usize].take() {
            Some(held) => self.send(failure(code).to_message(&held.request)),
            None => Ok(()),
        }
    }

    pub(super) fn connect_turn(&mut self) -> Result<()> {
        Slot::ALL
            .into_iter()
            .try_for_each(|slot| self.held_turn(slot))
    }

    fn held_turn(&mut self, slot: Slot) -> Result<()> {
        let Some(held) = &self.waiting.0[slot as usize] else {
            return Ok(());
        };
        let now = a22x_n084_io::clock().ok().map(|c| c.boot_ns);
        let next = verdict(
            (held.owner, held.until_ns),
            self.backend.line(held.owner.slot).owner,
            now,
            || self.connect_waits(held.owner),
        );
        match next {
            Verdict::Wait => {
                if let (Some(held), Some(now)) = (&mut self.waiting.0[slot as usize], now) {
                    held.checked_ns = now;
                }
                Ok(())
            }
            Verdict::Withdraw => self.withdraw_connect(slot, "WrongState"),
            // The wait can end without the permission. Nothing is written then.
            Verdict::Perform if self.writes_wait() => self.withdraw_connect(slot, "Unauthorized"),
            Verdict::Perform => match self.waiting.0[slot as usize].take() {
                Some(held) => self.perform(held.request),
                None => Ok(()),
            },
        }
    }
}

/// Why a data request for `slot` is refused before the data service sees
/// it, in words for the user. None: the ordinary admission decides.
/// `call` is a SIM with a call which is not over. The caller answers with
/// `not_for_data`, so that NetworkManager stops connecting this SIM on its
/// own: two profiles with automatic connection would otherwise retry the
/// SIM without data every few seconds, for ever.
pub(super) fn connect_refusal(
    slot: Slot,
    data: Option<Slot>,
    moving: Option<Slot>,
    call: Option<Slot>,
) -> Option<String> {
    let (n, other) = (slot.number(), 3 - slot.number());
    if data.is_none_or(|d| d == slot) || moving == Some(slot) {
        return None;
    }
    if call.is_some_and(|c| c != slot) {
        return Some(format!(
            "a call on SIM{other} is in progress, mobile data stays on SIM{other}"
        ));
    }
    // Only the choice of the data SIM in the settings moves the data.
    Some(format!(
        "SIM{n} is not the SIM for mobile data, SIM{other} is; choose SIM{n} for mobile data in the settings"
    ))
}

/// A data request which the data service refused as out of turn while the
/// other SIM carries the data: the same answer as `connect_refusal`. Any
/// other refusal keeps its own error, which NetworkManager may retry.
/// The chosen data SIM keeps the ordinary error: at a start its lane may
/// still be on the other SIM, and NetworkManager has to ask again.
pub(super) fn prepare_refusal(
    slot: Slot,
    error: a22x_telephony::Error,
    carrier: Option<Slot>,
    chosen: Option<Slot>,
) -> Option<String> {
    let (n, other) = (slot.number(), 3 - slot.number());
    (error == a22x_telephony::Error::WrongState
        && carrier.is_some_and(|c| c != slot)
        && chosen != Some(slot))
    .then(|| {
        format!("mobile data is on SIM{other}, SIM{n} connects once it is chosen for mobile data")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: Binding = Binding {
        slot: Slot::Two,
        generation: 4,
    };

    #[test]
    fn a_request_for_the_other_sim_names_why_it_is_refused() {
        use Slot::{One, Two};
        // The data SIM, an unknown choice or a move under way: no refusal here.
        for (data, moving) in [(Some(One), None), (None, None), (Some(Two), Some(One))] {
            assert_eq!(connect_refusal(One, data, moving, Some(Two)), None);
        }
        let reason = connect_refusal(One, Some(Two), None, None).unwrap();
        assert!(reason.starts_with("SIM1 is not the SIM for mobile data, SIM2 is"));
        let reason = connect_refusal(Two, Some(One), Some(One), Some(One)).unwrap();
        assert_eq!(
            reason,
            "a call on SIM1 is in progress, mobile data stays on SIM1"
        );
        // A call on the requested SIM itself is not the reason.
        let reason = connect_refusal(Two, Some(One), None, Some(Two)).unwrap();
        assert!(reason.starts_with("SIM2 is not the SIM for mobile data"));
        assert!(!reason.bytes().any(|b| b.is_ascii_digit() && b > b'2'));
    }

    #[test]
    fn an_out_of_turn_refusal_while_the_other_sim_carries_data_stops_nm() {
        use a22x_telephony::Error::{InProgress, WrongState};
        use Slot::{One, Two};
        // The case of the phone: SIM2 carries the data, NetworkManager asks
        // for SIM1 and the data service refuses it as out of turn.
        let reason = prepare_refusal(One, WrongState, Some(Two), None).unwrap();
        assert_eq!(
            prepare_refusal(One, WrongState, Some(Two), Some(Two)).as_ref(),
            Some(&reason)
        );
        assert_eq!(
            reason,
            "mobile data is on SIM2, SIM1 connects once it is chosen for mobile data"
        );
        // Its own SIM, nobody with data, or a passing condition: unchanged.
        assert_eq!(prepare_refusal(Two, WrongState, Some(Two), None), None);
        assert_eq!(prepare_refusal(One, WrongState, None, None), None);
        assert_eq!(prepare_refusal(One, InProgress, Some(Two), None), None);
        // The chosen SIM while the lane is still on the other one, as at a
        // start: NetworkManager may ask again.
        assert_eq!(prepare_refusal(One, WrongState, Some(Two), Some(One)), None);
        // The error is the one NetworkManager turns into a block of the
        // automatic connection (reason gsm-sim-wrong), not a Core error.
        let mut call = Message::new_method_call(":1.1", &*modem(One), SIMPLE, "Connect").unwrap();
        call.set_serial(7);
        let mut error = crate::bus::not_for_data(&reason).to_message(&call);
        assert_eq!(
            error.as_result().unwrap_err().name(),
            Some("org.freedesktop.ModemManager1.Error.MobileEquipment.SimWrong")
        );
    }

    #[test]
    fn calm_samples_cannot_postpone_a_held_request_until_the_ten_second_turn() {
        use crate::calm::{Calm, Step};
        use crate::source::Mark;
        use std::time::Duration;

        let mut waiting = Waiting::default();
        assert_eq!(waiting.rest_deadline(), None);
        let mut calm = Calm::default();
        let mark = || Some(Mark::fixture(0));
        let long = || Some(Duration::from_secs(60));
        assert_eq!(calm.decide(0, true, long, mark), Step::Turn);
        // No changes in the sampled counters while the data path settles.
        let start = PACE_NS;
        let expiry = start + 10 * PACE_NS;
        let request =
            Message::new_method_call(":1.1", &*modem(Slot::Two), SIMPLE, "Connect").unwrap();
        waiting.0[1] = Some(Held {
            request,
            owner: OWNER,
            until_ns: expiry,
            checked_ns: start,
        });
        let (mut now, mut checked, mut turns) = (start, start, 0);
        let period = 150_000_000;
        while now < expiry {
            let at = waiting.rest_deadline().unwrap();
            assert_eq!(at, expiry.min(checked + PACE_NS));
            match calm.decide(
                now,
                true,
                || Some(Duration::from_nanos(at.saturating_sub(now))),
                mark,
            ) {
                Step::Rest(duration) => now += duration.as_nanos() as u64,
                Step::Turn => {
                    assert!(now - checked <= PACE_NS, "late at {now}");
                    checked = now;
                    turns += 1;
                    waiting.0[1].as_mut().unwrap().checked_ns = now;
                    now += period;
                }
            }
        }
        // Calm wakes up to one 150 ms period early. Avoid full-pace polling.
        assert!((10..=12).contains(&turns), "{turns} turns");
        assert_eq!(waiting.rest_deadline(), Some(expiry));
    }

    #[test]
    fn one_request_waits_for_its_own_sim_only() {
        let held = (OWNER, 100);
        let renewed = Binding {
            generation: 5,
            ..OWNER
        };
        assert_eq!(verdict(held, OWNER, Some(99), || true), Verdict::Wait);
        assert_eq!(verdict(held, OWNER, Some(99), || false), Verdict::Perform);
        assert_eq!(verdict(held, OWNER, Some(100), || true), Verdict::Perform);
        assert_eq!(verdict(held, OWNER, None, || true), Verdict::Perform);
        for now in [None, Some(1), Some(200)] {
            assert_eq!(
                verdict(held, renewed, now, || panic!("another SIM")),
                Verdict::Withdraw
            );
        }
    }

    #[test]
    fn only_the_data_calls_of_the_exact_modem_are_looked_at() {
        let call = |slot, interface: &str, member: &str| {
            Message::new_method_call(":1.1", &*modem(slot), interface, member).unwrap()
        };
        assert!(simple(
            &call(Slot::Two, SIMPLE, "Connect"),
            Slot::Two,
            "Connect"
        ));
        assert!(simple(
            &call(Slot::Two, SIMPLE, "Disconnect"),
            Slot::Two,
            "Disconnect"
        ));
        assert!(!simple(
            &call(Slot::One, SIMPLE, "Connect"),
            Slot::Two,
            "Connect"
        ));
        assert!(!simple(
            &call(Slot::Two, SIMPLE, "GetStatus"),
            Slot::Two,
            "Connect"
        ));
        assert!(!simple(
            &call(Slot::Two, crate::bus::MODEM, "Connect"),
            Slot::Two,
            "Connect"
        ));
    }
}
