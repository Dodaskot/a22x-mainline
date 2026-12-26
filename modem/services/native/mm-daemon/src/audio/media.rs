//! Consume the route already chosen by the voice service. Neither registration
//! nor a configured IMS preference is evidence of an existing media path.
use a22x_audio_core::{Bearer, Binding, Error, Id, Phase, Signal};
use a22x_telephony::backend::{Backend, Direction};
use a22x_voice_service::{AudioSnapshot, Service};

pub(super) fn roster(b: &Backend, voice: &Service, selected: bool) -> Result<AudioSnapshot, Error> {
    let rows = voice.audio_roster(b)?;
    let calls = rows.calls();
    if selected && voice.owns_ims() && voice.call_management(false) {
        if let Some(owner) = rows.owner.filter(|&o| grouped(b, voice, o, &rows)) {
            return (voice.dialog_lane() == Some(owner))
                .then_some(rows)
                .ok_or(Error::Stale);
        }
    }
    if calls.multi_pending.is_some() || calls.multi_closing || calls.multi_draining {
        return Err(Error::Unsupported);
    }
    if !voice.owns_ims() {
        // Includes unissued CS fallback. Dropping the IMS path must reach the
        // mixer even if the public object remains in Dialing.
        return if calls.volte_path.is_none() && calls.list.iter().all(|c| c.bearer == Bearer::Cs) {
            Ok(rows)
        } else {
            Err(Error::Unsupported)
        };
    }

    // Only the selected service supports a single IMS dialog. Do not promote
    // a grouped leg (even a sole survivor) to a single-party session.
    let [call] = calls.list else {
        return Err(Error::Unsupported);
    };
    if !selected || call.bearer != Bearer::Ims || calls.volte_path != Some(call.id) {
        return Err(Error::Unsupported);
    }
    let owner = voice.voice_lane(b, call.id)?;
    if rows.owner != Some(owner) {
        return Err(Error::Stale);
    }
    // Preserve the committed phase. Draft is still pre-write, and a written
    // Answer leaves RingingIn unchanged until the worker reports Active.
    match (b.object(call.id)?.direction, call.phase) {
        (
            Direction::Outgoing,
            Phase::Draft | Phase::Dialing | Phase::RingingOut | Phase::Active,
        )
        | (Direction::Incoming, Phase::RingingIn | Phase::Active) => Ok(rows),
        _ => Err(Error::Unsupported),
    }
}

/// Two calls of one line share its one media path. The audio state follows
/// the active leg of the complete batch and waits for a pending change. A
/// number that is still being chosen has no part in it.
fn grouped(b: &Backend, voice: &Service, owner: Binding, rows: &AudioSnapshot) -> bool {
    let calls = rows.calls();
    let legs = || calls.list.iter().filter(|c| c.bearer == Bearer::MultiIms);
    (legs().next().is_some() || calls.multi_draining)
        && calls.list.iter().all(|c| {
            voice.voice_lane(b, c.id) == Ok(owner)
                && (c.bearer == Bearer::MultiIms
                    || c.phase == Phase::Draft && voice.is_added_draft(owner, c.id))
        })
        && calls
            .volte_path
            .is_none_or(|id| legs().any(|c| c.id == id) || calls.multi_draining)
}

/// Applied to both the immediate keypad write and delayed digits. The one
/// stop already owed to a CS start must survive the loss of its active leg.
pub(super) fn check_signal(
    rows: AudioSnapshot,
    owner: Binding,
    call: Id,
    signal: Signal,
    selected: bool,
) -> Result<(), Error> {
    if signal == Signal::CsStop {
        return Ok(());
    }
    if rows.owner != Some(owner) {
        return Err(Error::Stale);
    }
    let calls = rows.calls();
    let leg = calls
        .list
        .iter()
        .find(|c| c.id == call && c.phase == Phase::Active)
        .ok_or(Error::WrongState)?;
    if calls.cs_action || calls.cs_closing || leg.closing {
        return Err(Error::InProgress);
    }
    match (signal, leg.bearer, calls.volte_path) {
        (Signal::CsStart { .. }, Bearer::Cs, None) => Ok(()),
        (Signal::Ims { event }, Bearer::Ims, Some(id))
            if selected && id == call && calls.list.len() == 1 =>
        {
            Signal::ims_key(event).map(drop)
        }
        (Signal::Ims { event }, Bearer::MultiIms, Some(id)) if selected && id == call => {
            if calls.multi_pending.is_some() || calls.multi_closing || calls.multi_draining {
                return Err(Error::InProgress);
            }
            Signal::ims_key(event).map(drop)
        }
        _ => Err(Error::Unsupported),
    }
}

#[cfg(test)]
#[path = "media_tests.rs"]
mod tests;
