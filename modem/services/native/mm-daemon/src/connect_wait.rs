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

impl Waiting {
    pub(super) fn busy(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }
}

struct Held {
    request: Message,
    owner: Binding,
    until_ns: u64,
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
        self.writes_wait() || self.data.as_ref().is_some_and(|d| d.connect_waits(owner))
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
        crate::note(match slot {
            _ if self.writes_wait() => "data request waits until the service may write",
            Slot::One => "SIM1 data request waits for an address",
            Slot::Two => "SIM2 data request waits for the LTE profile",
        });
        self.waiting.0[slot as usize] = Some(Held {
            request: m,
            owner,
            until_ns: now.saturating_add(WAIT_NS),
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
            Verdict::Wait => Ok(()),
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

#[cfg(test)]
mod tests {
    use super::*;

    const OWNER: Binding = Binding {
        slot: Slot::Two,
        generation: 4,
    };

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
