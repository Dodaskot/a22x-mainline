//! Only a completed D17 deferral may restart the continuity observation.
//! Nothing here can publish a RAT or admit an operation.
use super::{
    clock, healthy_run, packet::Evidence, primary_card, state_field, Node, Patience, Primary,
    Snapshot, Source, Status,
};

#[derive(PartialEq, Eq)]
struct Cut {
    defer: u32,
    cards: [u32; 2],
    registrations: [u32; 2],
    radio: [u32; 5],
}

impl Cut {
    // All four rows have already passed healthy_run, including uniqueness.
    fn parse(raw: &[u8], pending: bool) -> Option<Self> {
        let row = std::str::from_utf8(raw).ok()?;
        if pending
            && row
                .strip_suffix("\nps1_v=1 ps1_valid=0\n")?
                .contains("ps1_")
        {
            return None;
        }
        let count = |key| super::packet::counter(state_field(row, key)?);
        let defer = count("d17q_defer")?;
        if defer == 0
            || count("d17q_resume")?.checked_add(u32::from(pending))? != defer
            || count("d17q_discard")? != 0
            || count("d17q_expired")? != 0
        {
            return None;
        }
        let cut = Self {
            defer,
            cards: [count("d17q_card0")?, count("d17q_card1")?],
            registrations: [count("d17q_reg0")?, count("d17q_reg1")?],
            radio: [
                count("registered")?,
                count("domain")?,
                count("state")?,
                count("act")?,
                count("scg")?,
            ],
        };
        (cut.radio[0] & 8 != 0 && !cut.cards.contains(&0) && cut.registrations[0] != 0)
            .then_some(cut)
    }
}

pub(super) struct Restart {
    cut: Cut,
    first: Evidence,
    tries: usize,
}

impl Restart {
    fn open(window: &Patience, now: Option<u64>) -> bool {
        window.tries != 0
            && now
                .zip(window.until)
                .is_some_and(|(t, until)| t < until && until - t <= Patience::WINDOW_NS)
    }

    pub(super) fn begin(
        source: &Source,
        window: &Patience,
        start: &[u8],
        card: Option<Primary>,
        peer: Option<&[u8]>,
    ) -> Option<Self> {
        if window.tries == 0
            || source.withhold != [false; 2]
            || !Self::open(window, clock().ok().map(|t| t.boot_ns))
        {
            return None;
        }
        let cut = Cut::parse(start, true)?;
        let card = card?;
        let peer = peer?;
        let previous = source.profile_sample?.sample();
        if card.card != Status::Ready
            || previous.status() != Status::Ready
            || Snapshot::parse(peer).ok()? != previous
        {
            return None;
        }
        // Repeat the full prefix once. Do not retry a second interruption.
        let raw = source.read(Node::State).ok()?;
        if healthy_run(&raw, source.first).ok()? != source.run? || Cut::parse(&raw, false)? != cut {
            return None;
        }
        let first = Evidence::from_bytes(&raw);
        if !source.packet_history.unchanged(first, card)
            || primary_card(&source.read(Node::Card).ok()?).ok()? != card
            || source.read(Node::Secondary).ok()? != peer
        {
            return None;
        }
        Some(Self {
            cut,
            first,
            tries: window.tries,
        })
    }

    // The usual middle and last reads must complete the new prefix. These
    // are three *observed* proofs, never a copy of the previous registration.
    pub(super) fn finish(self, window: &Patience, middle: &[u8], end: &[u8]) -> Option<Evidence> {
        (self.tries == window.tries
            && Self::open(window, clock().ok().map(|t| t.boot_ns))
            && [middle, end].into_iter().all(|raw| {
                Cut::parse(raw, false).as_ref() == Some(&self.cut)
                    && Evidence::from_bytes(raw) == self.first
            }))
        .then_some(self.first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_proven_wait_within_the_original_window_can_restart() {
        let until = 2 * Patience::WINDOW_NS;
        let mut window = Patience {
            tries: 0,
            until: Some(until),
        };
        assert!(!Restart::open(&window, Some(until - 1)));
        for tries in 1..=4 {
            window.tries = tries;
            assert!(Restart::open(&window, Some(until - 1)));
            for time in [None, Some(0), Some(until), Some(until + 1)] {
                assert!(!Restart::open(&window, time));
            }
        }
        window.until = None;
        assert!(!Restart::open(&window, Some(until - 1)));
    }
}
