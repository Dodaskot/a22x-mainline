//! Per-card MM projections. Backend objects carry their immutable owner.
//! Keep the bus view on that same generation without a second path registry.
use super::*;
use a22x_telephony::backend::CallState;
use a22x_voice_service as calls;

#[cfg(test)]
#[path = "per_sim_tests.rs"]
mod tests;

/// Install the live service properties in the modem view used by Get,
/// GetManagedObjects and introspection. The common XML writer already emits
/// each method, signal and property exactly once from these interfaces.
pub(crate) fn overlay(
    slot: Slot,
    out: &mut Interfaces,
    voice: Option<Props>,
    messaging: Props,
    ussd: Props,
) {
    let Some(fields) = out.get_mut(MODEM) else {
        return;
    };
    if slot == Slot::Two {
        fields.insert("Plugin".into(), value("a22x-ipc1".to_owned()));
        // A ready secondary card can have no network registration yet.
        // MM_MODEM_STATE_ENABLED does not assert that it has registered.
        if fields.get("State").and_then(|v| v.0.as_i64()) == Some(0)
            && fields.get("UnlockRequired").and_then(|v| v.0.as_u64()) == Some(1)
        {
            fields.insert("State".into(), value(6i32));
        }
    }
    if let Some(fields) = voice {
        out.insert(VOICE.into(), fields);
    }
    out.insert(MESSAGING.into(), messaging);
    out.insert(USSD.into(), ussd);
}

/// An already queued addition or deletion may outlive its own modem.
/// The caller supplies the published voice binding, not a preferred SIM.
pub(crate) fn call_signal(
    current: Option<Binding>,
    owner: Binding,
    removed: bool,
    path: ObjectPath,
) -> Option<Message> {
    if current != Some(owner) || owner.generation == 0 {
        return None;
    }
    let name = if removed { "CallDeleted" } else { "CallAdded" };
    Some(signal(&modem(owner.slot), VOICE, name).append1(path))
}

/// A pending result may arrive between two periodic SIM samples. Confirm
/// the original owner before releasing a success (particularly USSD text).
/// An action can already have reached the modem. A missing witness must
/// therefore never be reported as a definite pre-dispatch failure.
pub(crate) fn guard_reply(
    owner: Binding,
    request: &Message,
    completion: &mut Completion,
    confirm: impl FnOnce(Binding) -> bool,
) {
    if completion.owner != owner
        || matches!(completion.result, Err(_) | Ok(Response::UssdFailure(_)))
        || !matches!(
            (request.interface().as_deref(), request.member().as_deref()),
            (Some(EXT), Some("Invoke")) | (Some(VOICE | CALL | MESSAGING | SMS | USSD), _)
        )
    {
        return;
    }
    if owner.generation == 0 || !confirm(owner) {
        completion.result = Err(Error::Aborted);
    }
}

/// A private worker can become ready one turn before its Registered notice.
/// Hold the original draft in that gap, including on the primary line where
/// an absent CS registration bit alone would not suppress a CS command.
pub(crate) fn start_call(
    backend: &mut Backend,
    voice: &calls::Service,
    owner: Binding,
    id: Id,
    private_voice: bool,
    check: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    check_dial(backend, owner, id, |number| {
        if voice.pending(id)
            || voice.action_pending(id)
            || private_voice && !voice.ims_start_ready(owner)?
        {
            return Err(Error::InProgress);
        }
        check(number)
    })
}

/// Consume only an already admitted pre-INVITE transfer. Never resolve a
/// number by SIM preference, or use a freshly created object in its place.
pub(crate) fn fallback_dial<'a>(
    backend: &'a Backend,
    voice: &mut calls::Service,
    candidate: calls::Candidate,
    token: calls::Token,
    now: u64,
) -> Result<&'a str> {
    let owner = candidate.binding;
    if token.binding != owner
        || candidate.serial == 0
        || token.serial <= candidate.serial
        || token.operation != calls::Operation::Fallback(candidate)
        || backend.line(owner.slot).owner != owner
    {
        return Err(Error::Stale);
    }
    let object = backend.object(candidate.id)?;
    require(backend, owner.slot, Some(object.owner), Some(owner))?;
    if object.direction != Direction::Outgoing
        || !matches!(object.state, State::Call(CallState::Dialing, _))
        || !backend.line(owner.slot).state.registered()
    {
        return Err(Error::WrongState);
    }
    voice.take_fallback(backend, token, now)
}

/// The transport has a tighter size limit than the public draft. Only a
/// definite local validation failure can terminate an unattempted draft.
/// A pending ticket, a pre-existing claim or a lost reply must stay intact.
pub(crate) fn check_dial(
    backend: &mut Backend,
    owner: Binding,
    id: Id,
    check: impl FnOnce(&str) -> Result<()>,
) -> Result<()> {
    let object = backend.object(id)?;
    require(backend, owner.slot, Some(object.owner), Some(owner))?;
    if !matches!(object.state, State::Call(CallState::Draft, _))
        || object.direction != Direction::Outgoing
    {
        return Err(Error::WrongState);
    }
    if backend.unresolved().is_some() {
        return Err(Error::InProgress);
    }
    let result = check(&object.number);
    if result == Err(Error::InvalidArgs) {
        backend.refuse_draft(owner, id)?;
    }
    result
}

/// The other line may own an invocation before USSD.State changes. USSI is
/// a primary-line dialogue. A ready but unused IMS worker is not a session.
pub(crate) fn ussd_busy(
    slot: Slot,
    other_idle: bool,
    invocation: Option<Slot>,
    ussi_active: bool,
) -> bool {
    !other_idle
        || invocation.is_some_and(|active| active != slot)
        || slot == Slot::Two && ussi_active
}
