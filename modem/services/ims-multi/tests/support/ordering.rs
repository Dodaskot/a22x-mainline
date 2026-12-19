//! Direct checks of the shared selection rule. During a swap both dialogs
//! can be held, and the original position may have been reused.
#[path = "dialog.rs"]
mod dialog;
#[path = "mod.rs"]
mod support;

use super::{Binding, Phase, State};
use a22x_telephony::subscription::Slot;
use support::{config, Fake, OWNER};

#[test]
fn remaining_uses_insertion_order_across_position_reuse() {
    for slot in Slot::ALL {
        let owner = Binding { slot, ..OWNER };
        let mut io = Fake::new();
        let mut g = State::new(owner, config(), 0).unwrap();
        let selected = |g: &State, phase| {
            g.remaining(phase)
                .map(|leg| (leg.key.position, leg.key.serial))
        };
        assert_eq!(selected(&g, Phase::Active), None);
        g.start(owner, 0, dialog::primary(), &mut io).unwrap();
        g.inbound(owner, 0, &dialog::incoming(""), &mut io).unwrap();
        assert_eq!(selected(&g, Phase::Active), Some((1, 1)));
        assert_eq!(selected(&g, Phase::Waiting), Some((2, 2)));
        assert_eq!(selected(&g, Phase::Held), None);

        // Model the transient held pair without sending an extra offer.
        g.release(&mut io).unwrap();
        g.legs[0].phase = Phase::Held;
        g.legs[1].phase = Phase::Held;
        assert_eq!(selected(&g, Phase::Held), Some((1, 1)));
        g.leave(g.legs[0].key, "remote", false, false, &mut io)
            .unwrap();
        assert_eq!(selected(&g, Phase::Held), Some((2, 2)));
        let new = dialog::incoming("")
            .replace("other", "new")
            .replace("Kin", "Knew");
        g.inbound(owner, 1, &new, &mut io).unwrap();
        assert_eq!(selected(&g, Phase::Waiting), Some((1, 3)));
        g.legs[1].phase = Phase::Held;
        assert_eq!(selected(&g, Phase::Held), Some((2, 2)));
        g.stop(owner, 2, &mut io).unwrap();
        assert_eq!(selected(&g, Phase::Held), None);
    }
}
