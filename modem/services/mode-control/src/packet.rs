// SPDX-License-Identifier: GPL-2.0-or-later
//! No personal identifiers. Exactly one controller context, settled data lane,
//! two independently observed SIM rows and two passive net_mode receipts.
use super::{Action, Snapshot, Submit};
use a22x_network_core::{
    dds::{
        executor::{Authorization, Preference, Report, Scope},
        Stop, NR,
    },
    Binding, Lane, Slot,
};
use a22x_radio_core::modes::n086::Witness;

pub const MAX_PACKET: usize = 4096;

fn n(field: &str) -> Option<u64> {
    if field.starts_with('0') || field.is_empty() || !field.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    field.parse::<u64>().ok().filter(|v| *v != u64::MAX)
}

pub fn decode(bytes: &[u8], boot_ns: u64, mono_ns: u64) -> Option<Snapshot> {
    if bytes.len() > MAX_PACKET
        || mono_ns == 0
        || mono_ns > boot_ns
        || boot_ns == u64::MAX
        || !bytes.ends_with(b"\n")
        || !bytes.iter().all(|b| *b == 10 || (32..=126).contains(b))
    {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.split_inclusive('\n');
    let mut fields = lines.next()?.strip_suffix('\n')?.split(' ');
    if fields.next()? != "mode1" {
        return None;
    }
    let owner = n(fields.next()?)?;
    let serial = n(fields.next()?)?;
    let run = n(fields.next()?)?;
    if run > mono_ns || serial > boot_ns {
        return None;
    }
    let selected = match fields.next()? {
        "1" => Slot::One,
        "2" => Slot::Two,
        _ => return None,
    };
    let pref = match fields.next()? {
        "-" => None,
        "2" => Some((2, 0)),
        "6" => Some((6, 0)),
        "14" => Some((14, 0)),
        "30" => Some(NR),
        _ => return None,
    };
    let authorization = match fields.next()? {
        "read" => Authorization::Inspect,
        "apply" if pref == Some(NR) => Authorization::Apply,
        _ => return None,
    };
    let cards = [
        Binding {
            slot: Slot::One,
            generation: n(fields.next()?)?,
        },
        Binding {
            slot: Slot::Two,
            generation: n(fields.next()?)?,
        },
    ];
    // The parent ties this grant to a down/absent peer session, idle calls,
    // message queue, active card service and the displayed data preference.
    if fields.next()? != "peer-down" || fields.next().is_some() {
        return None;
    }
    let lane = Lane::parse(lines.next()?)?;
    if lane.slot != selected
        || lane.step != 0
        || lane.want != 0
        || lane.phase != 5
        || lane.fail != 0
    {
        return None;
    }
    let start = text.len() - lines.clone().map(str::len).sum::<usize>();
    let size = lines.next()?.len() + lines.next()?.len();
    let pair = a22x_profile_home::ready_pair(&bytes[start..start + size], run, mono_ns).ok()?;
    let witness = std::array::from_fn(|i| Witness {
        owner: cards[i],
        run_ns: run,
        card_epoch: pair[i].epoch,
        card_event: pair[i].card_event,
    });
    let raw = [
        lines.next()?.as_bytes().to_vec(),
        lines.next()?.as_bytes().to_vec(),
    ];
    if lines.next().is_some() {
        return None;
    }
    let scope = Scope {
        boot: run,
        owner,
        serial,
        cards,
        selected: Some(selected),
        lane,
        previous_down: Some(cards[1 - selected as usize]),
        foreign_pending: false,
        preference: Preference::Known {
            common: pref,
            per_slot: [None; 2],
        },
        authorization,
        now_ns: boot_ns,
    };
    let frame = Snapshot {
        scope,
        witness,
        raw,
    };
    frame.parse()?;
    Some(frame)
}

/// Separate the registration pair from the grant, lane and both CP receipts.
/// The latter must match the validated observation byte for byte.
fn sections(frame: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let mut lines = frame.split_inclusive(|&b| b == b'\n');
    let head = lines.next()?.len() + lines.next()?.len();
    let end = head + lines.next()?.len() + lines.next()?.len();
    Some((&frame[..head], &frame[head..end], &frame[end..]))
}

/// A pending GET immediately following an acknowledged SET may finish its
/// preflight once if only registration advanced. This never grants a SET.
pub(crate) fn release_get(
    intent: &Submit,
    validated: &[u8],
    current: &[u8],
    boot_ns: u64,
    mono_ns: u64,
) -> Option<String> {
    if intent.action != Action::Get || !matches!(intent.ordinal, 4 | 7) {
        return None;
    }
    let (a, before, r) = sections(validated)?;
    let (b, after, s) = sections(current)?;
    if a != b || r != s || before == after {
        return None;
    }
    let fresh = decode(current, boot_ns, mono_ns)?;
    let changed = if intent.ordinal == 4 {
        1 - fresh.scope.selected? as usize
    } else {
        fresh.scope.selected? as usize
    };
    let rows = fresh.parse()?;
    let ack = rows[changed];
    if fresh.scope.serial != intent.serial
        || intent.previous_ids != rows.map(|row| row.id)
        || intent.line == fresh.scope.selected?
        || ack.phase != super::Phase::Reply
        || ack.kind != super::Kind::Set
        || ack.requested != if intent.ordinal == 4 { 11 } else { 75 }
        || ack.value != Some(0x8000)
    {
        return None;
    }
    a22x_profile_home::ready_pair_follows(before, after, fresh.scope.boot, mono_ns).ok()?;
    Some(format!("release {} {}\n", intent.serial, intent.ordinal))
}

/// Only recognized decisions travel from the planner to the owning dispatcher.
/// The dispatcher verifies the exact preceding read and deadline before send.
pub fn command(i: &Submit, deadline: u64) -> String {
    let code = match i.action {
        Action::Get => "get",
        Action::LowerToLte => "lte",
        Action::AllowNr => "nr",
    };
    format!(
        "tx {} {} {} {} {} {} {}\n",
        i.serial,
        i.ordinal,
        i.line.number(),
        code,
        i.previous_ids[0],
        i.previous_ids[1],
        deadline
    )
}

pub fn terminal(report: Option<Report>) -> String {
    let Some(report) = report else {
        return "stop unknown\n".into();
    };
    let name = match report.stop {
        Stop::Complete => "changed",
        Stop::AlreadyCorrect => "same",
        Stop::BothLte => "both-lte",
        Stop::OtherModes => "other",
        Stop::Policy => "policy",
        Stop::Rejected => "rejected",
        Stop::Conflict => "conflict",
        Stop::Unconfirmed => "unconfirmed",
        Stop::TargetRejected => "target-rejected",
        Stop::Uncertain => "uncertain",
        Stop::Restored => "restored",
    };
    if let [Some((a, 0)), Some((b, 0))] = report.verified {
        if matches!(
            report.stop,
            Stop::Complete | Stop::AlreadyCorrect | Stop::BothLte | Stop::Policy | Stop::OtherModes
        ) {
            return format!("verified {name} {a} {b}\n");
        }
    }
    format!("stop {name}\n")
}
