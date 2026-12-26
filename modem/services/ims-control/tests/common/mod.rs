#![allow(dead_code)]
use a22x_ims_control::*;
use a22x_telephony::{
    backend::Backend,
    subscription::{Line, LineState, Selection},
};
use std::num::NonZeroU32;

pub const ONE: Binding = Binding {
    slot: service::Slot::One,
    generation: 3,
};
pub const TWO: Binding = Binding {
    slot: service::Slot::Two,
    generation: 3,
};

pub fn candidate(owner: Binding, serial: u64, reason: client::Fallback) -> fallback::Candidate {
    fallback::Candidate {
        binding: owner,
        id: object(owner, 7),
        serial,
        reason,
    }
}

pub fn object(owner: Binding, incarnation: u32) -> fallback::Id {
    let mut backend = Backend::new(NonZeroU32::new(incarnation).unwrap());
    backend
        .update_line(Line {
            owner,
            state: LineState::Home,
        })
        .unwrap();
    backend
        .create_call(Selection::Explicit(owner.slot), "+000".to_owned())
        .unwrap()
}

pub fn profile(owner: Binding) -> cp::Profile {
    cp::Profile::from_hex(
        owner,
        cp::Templates {
            call_info: "fa<local>bb",
            codec: &"ac".repeat(32),
            codec_nb: &"bc".repeat(32),
            dtmf: "000102030405",
            rtcp: "000091050000db010000aa",
            rtcp_mt: "0033445566778899aabbff",
            media_reset: &format!("00{}<mno>", "11".repeat(44)),
            media_tail: "0a<mno>",
            media_end: &format!("00{}<mno>", "22".repeat(44)),
        },
        None,
        &[],
    )
    .unwrap()
}

pub fn incoming(owner: Binding) -> cp::Plan {
    cp::incoming_prepare(&profile(owner), "2001:db8::1".parse().unwrap(), true)
}

pub fn started(owner: Binding) -> cp::Plan {
    let ip = |s: &str| s.parse().unwrap();
    let peer = (ip("2001:db8::2"), 4800);
    cp::media_start(&profile(owner), ip("2001:db8::1"), peer, None, false, false).unwrap()
}

pub fn route(c: fallback::Candidate) -> fallback::Route {
    fallback::Route {
        binding: c.binding,
        id: c.id,
        serial: c.serial,
        state: fallback::CallState::Dialing,
        present: true,
        ims_enabled: true,
        stopping: false,
        pending_end: false,
        before_invite: true,
        authorized: true,
        uncertain: false,
    }
}

pub fn public(owner: Binding, kind: NoticeKind) -> Notice {
    Notice {
        binding: owner,
        serial: None,
        operation: None,
        kind,
    }
}

pub fn voice(owner: Binding, dial: u64, event: client::CallEvent) -> Notice {
    Notice {
        binding: owner,
        serial: Some(dial),
        operation: None,
        kind: NoticeKind::Voice(service::EventKind::Outgoing { dial, event }),
    }
}

pub fn action(owner: Binding, output: Output) -> Notice {
    let operation = match &output {
        Output::Cp(i) => Some(Operation::Cp {
            key: Key {
                binding: owner,
                serial: i.token.serial,
            },
            step: i.token.step,
        }),
        Output::ControlReceipt { key, .. } => Some(Operation::Dispatch(*key)),
        Output::Declined(f) => Some(Operation::Dispatch(f.key)),
        _ => None,
    };
    Notice {
        binding: owner,
        serial: None,
        operation,
        kind: NoticeKind::Action(output),
    }
}

pub fn plan(owner: Binding, serial: u64, request: cp::Plan) -> Notice {
    let intent = cp::State::new(owner)
        .prepare(owner, serial, 0, request)
        .unwrap();
    action(owner, Output::Cp(intent))
}

pub fn reserve(c: &mut Control, now: u64, n: Notice) -> Step {
    let Effect::Reserve(r) = c.accept(now, n).unwrap() else {
        panic!("no reservation")
    };
    r.step
}

pub fn receipt(step: Step, command: cp::Command, verdict: cp::Verdict) -> Notice {
    let mut report = cp::Report {
        receipts: Box::new([None; cp::MAX_STEPS]),
        failure: None,
    };
    report.receipts[step.step as usize] = Some(cp::Receipt {
        token: step.token(),
        command,
        verdict,
    });
    if verdict == cp::Verdict::SendFailed {
        report.failure = report.receipts[step.step as usize];
    }
    action(
        step.key.binding,
        Output::ControlReceipt {
            key: step.key,
            report,
        },
    )
}

pub fn ack(i: &cp::Intent, seq: u64, yes: bool) -> String {
    let status = if yes { "0080" } else { "0001" };
    format!(
        "{seq} test ipc{} 8001/2 {:04x}03{status}",
        i.binding.slot.number() - 1,
        i.command as u16
    )
}
