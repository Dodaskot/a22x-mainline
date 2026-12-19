use a22x_mm_authority_test::{Availability, Method, Observation, Request, Target};
use a22x_telephony::subscription::{Binding, Line, LineState, Slot};

pub const AVAILABLE: Availability = Availability {
    owns_name: true,
    present: true,
    blocked: false,
    per_sim: true,
};

pub fn sample(slot: Slot, generation: u64) -> Observation {
    let owner = Binding { slot, generation };
    Observation {
        line: Line {
            owner,
            state: LineState::Home,
        },
        witness: Some(owner),
        exported: true,
        sim_matches: true,
        sim_active: true,
        unlock: 1,
    }
}

pub fn initial() -> [Observation; 2] {
    Slot::ALL.map(|slot| sample(slot, 1))
}

pub fn request(slot: Slot, method: Method) -> Request {
    Request {
        slot,
        serial: 1,
        method,
        target: Target::Modem(slot),
    }
}
