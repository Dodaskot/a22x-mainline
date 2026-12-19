//! Authority1 must expose exactly the routable part of the MM tree. Never
//! turn a stale path, an unpublished SIM or a hidden call into an operation.
use super::*;
use crate::api::{sms_reply::reply, Action, Command, Completion};
use a22x_telephony::{
    backend::{CallState, Object, SmsState, State},
    Error,
};

#[path = "authority_query.rs"]
mod query;
#[path = "authority_view.rs"]
mod view;
pub(super) use view::View;

#[cfg(test)]
#[path = "authority_cycle.rs"]
mod cycle;
#[cfg(test)]
#[path = "sms_reply_owners.rs"]
mod sms_reply_owners;

type Gate = std::result::Result<(), Error>;

fn require_authority(
    owns_manager: bool,
    allowed: impl FnOnce() -> bool,
) -> std::result::Result<(), MethodErr> {
    if !owns_manager {
        return Err(failure("WrongState"));
    }
    allowed()
        .then_some(())
        .ok_or_else(|| failure("Unauthorized"))
}

// A deferred reply belongs to the authority epoch in the original Invoke,
// even if the physical card never left its slot during a radio outage.
fn reply_matches(view: &View, owner: Binding, request: &Message) -> bool {
    let Ok((path, epoch)) = request.read2::<ObjectPath, u64>() else {
        return false;
    };
    request.path().as_deref() == Some(ROOT)
        && request.interface().as_deref() == Some(EXT)
        && request.member().as_deref() == Some("Invoke")
        && path == modem(owner.slot)
        && view.epoch(owner.slot as usize, owner.generation) == Some(epoch)
}

/// This retains the original invocation and its admission context, never
/// a permission to perform or resubmit work. The queue key is the serial.
pub(super) struct Pending {
    owner: Binding,
    request: Message,
    pair: Option<[u64; 2]>,
}

impl Pending {
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(super) fn direct(&self, owner: Binding) -> Option<&Message> {
        (self.owner == owner && self.pair.is_none()).then_some(&self.request)
    }

    fn capture(
        owner: Binding,
        request: Message,
        paired: bool,
        generations: impl FnOnce() -> [u64; 2],
    ) -> Self {
        let pair = (paired && request.interface().as_deref() == Some(EXT)).then(generations);
        Self {
            owner,
            request,
            pair,
        }
    }

    fn valid(&self, view: &View, current: [u64; 2]) -> bool {
        self.request.interface().as_deref() != Some(EXT)
            || current[self.owner.slot as usize] != 0
                && reply_matches(view, self.owner, &self.request)
                && self
                    .pair
                    .is_none_or(|approved| !approved.contains(&0) && approved == current)
    }

    fn finish(
        self,
        completion: Completion,
        physical: Binding,
        view: &View,
        current: [u64; 2],
    ) -> Result<Message> {
        let valid = self.valid(view, current);
        let Self { owner, request, .. } = self;
        let result = if owner != completion.owner {
            if !api::sms_reply::send(&request) {
                return Err("wrong completion".into());
            }
            // A mismatched receipt cannot prove a refusal or release a
            // payload. Fail only this Send, preserving any timeout fence.
            Err(match completion.result {
                Err(Error::Timeout) => Error::Timeout,
                _ => Error::Aborted,
            })
        } else if physical != owner {
            Err(api::sms_reply::withdrawn_error(&request, completion.result))
        } else {
            match completion.result {
                // Preserve the inner method's failure, including a known
                // SMS uncertainty. Do not turn a late success or private
                // reply body into a result for a new authority epoch.
                error @ (Err(_) | Ok(api::Response::UssdFailure(_))) => error,
                success if valid => success,
                stale => Err(api::sms_reply::withdrawn_error(&request, stale)),
            }
        };
        Ok(reply(&request, result).unwrap_or_else(|e| e.to_message(&request)))
    }
}

fn token(line: Line, status: LineState, unlock: u32) -> Option<Binding> {
    (line.owner.generation != 0
        && line.state == status
        && status.unlocked()
        && matches!(unlock, 1 | 3 | 5))
    .then_some(line.owner)
}

fn route(action: &Action, flags: u32, child: impl Fn(Id) -> Gate) -> Gate {
    let required = match action {
        Action::CreateCall(_) => 1,
        Action::Start(id) | Action::Answer(id) | Action::Hangup(id) | Action::SendDtmf(id, _) => {
            child(*id)?;
            1
        }
        #[cfg(not(feature = "service"))]
        Action::Switch {
            active, waiting, ..
        } => {
            child(*active)?;
            child(*waiting)?;
            1
        }
        Action::Create(..) => 2,
        Action::Send(id) => {
            child(*id)?;
            2
        }
        Action::Initiate(_) => 4,
        Action::Respond(_) | Action::Cancel => {
            if flags & 8 == 0 {
                return Err(Error::WrongState);
            }
            4
        }
        // Keep ordinary MM-only actions off Authority1.
        _ => return Err(Error::Unsupported),
    };
    (flags & required != 0)
        .then_some(())
        .ok_or(Error::Unsupported)
}

impl Manager<'_> {
    fn visible_token(&self, slot: Slot) -> Option<Binding> {
        // published_radio checks the exact SIM registration. The card
        // object and Modem.Sim are projected together from that same row.
        let radio = self.published_radio(slot)?;
        token(self.backend.line(slot), radio.status, radio.unlock)
    }

    pub(super) fn refresh_authority(&mut self) -> Result<bool> {
        let current = Slot::ALL.map(|slot| self.visible_token(slot).map_or(0, |b| b.generation));
        // A selected service must have an affirmative sample. Read-only
        // discovery and isolated transports do not own a data controller.
        #[cfg(not(feature = "guest"))]
        let radio_on = match self.data.as_ref() {
            Some(data) => data.radio_on(),
            None if self.policy.is_none() => Some(true),
            None => None,
        };
        #[cfg(feature = "guest")]
        let radio_on = self.policy.is_none().then_some(true);
        let backend = &self.backend;
        Ok(self.authority.update(current, radio_on, || {
            backend.objects().map(|o| o.id.raw()).max().unwrap_or(0)
        })?)
    }

    // The local MM tree remains readable during radio suspension. Data
    // availability alone cannot remove a SIM or change its backend owner.
    pub(super) fn projected_binding(&self, slot: Slot) -> Option<Binding> {
        self.visible_token(slot).filter(|owner| {
            owner.slot == slot && self.authority.accepts(slot as usize, owner.generation)
        })
    }

    pub(super) fn authority_binding(&self, slot: Slot) -> Option<Binding> {
        self.projected_binding(slot)
            .filter(|b| self.authority.epoch(slot as usize, b.generation).is_some())
    }

    pub(super) fn authority_matches(&self, owner: Binding, epoch: u64) -> bool {
        self.authority_binding(owner.slot) == Some(owner)
            && self.authority.epoch(owner.slot as usize, owner.generation) == Some(epoch)
    }

    pub(super) fn authority_child_epoch(&self, object: &Object) -> Option<u64> {
        let owner = object.owner;
        self.authority
            .child(owner.slot as usize, owner.generation, object.id.raw())
    }

    pub(super) fn retain_reply(&self, owner: Binding, request: Message) -> Pending {
        Pending::capture(owner, request, self.policy.is_some(), || self.generations())
    }

    pub(super) fn finish_reply(
        &mut self,
        pending: Pending,
        mut completion: Completion,
    ) -> Result<Message> {
        if let Ok(api::Response::SmsSent { id, reference }) = completion.result {
            if !self
                .sent_states
                .sent(
                    pending.owner,
                    &pending.request,
                    id,
                    reference,
                    &self.backend,
                    &self.work.sms,
                )
                .is_some_and(|object| self.published_child(object))
            {
                completion.result = Err(Error::Aborted);
            }
        }
        let physical = self.backend.line(pending.owner.slot).owner;
        let current = self.generations();
        if physical == pending.owner && pending.valid(&self.authority, current) {
            api::per_sim::guard_reply(pending.owner, &pending.request, &mut completion, |owner| {
                if self.projected_binding(owner.slot) != Some(owner)
                    || self.confirm_transport_owner().is_err()
                {
                    return false;
                }
                let Ok(io) = self.work.io() else {
                    return false;
                };
                #[cfg(not(feature = "service"))]
                if io.private_datagram() {
                    // Private synthetic transport has no hardware witness.
                    return true;
                }
                io.confirm_line(owner).is_ok()
            });
        }
        pending.finish(completion, physical, &self.authority, current)
    }

    /// Only Authority1 and its paired adapter use these serials. SIM and
    /// transport receipts always refer to the unchanged backend owner.
    pub fn generations(&self) -> [u64; 2] {
        let current = self.authority.generations();
        Slot::ALL.map(|slot| {
            self.authority_binding(slot)
                .map_or(0, |_| current[slot as usize])
        })
    }

    fn service_flags(&self, owner: Binding) -> u32 {
        view::dialogue_flags(
            self.work.flags(owner),
            self.work.ussd.properties(owner.slot).state.mm(),
        )
    }

    /// Compare and publish the same effective bits. A backend Send can
    /// outlive the queue entry that originally made SMS busy.
    fn snapshot_flags(&self) -> [u32; 2] {
        let mut flags = Slot::ALL.map(|slot| {
            self.authority_binding(slot)
                .map_or(0, |owner| self.service_flags(owner))
        });
        for object in self.backend.objects() {
            let i = object.owner.slot as usize;
            if object.state == State::Sms(SmsState::Sending)
                && flags[i] & 16 == 0
                && self.authority_binding(object.owner.slot) == Some(object.owner)
                && self.published_child(object)
            {
                flags[i] = view::sms_flags(flags[i], true);
            }
        }
        flags
    }

    pub(super) fn rights_changed(&mut self) -> bool {
        let flags = self.snapshot_flags();
        self.authority.observe_flags(flags)
    }

    pub(super) fn snapshot(&self) -> (Bound, Children) {
        let flags = self.snapshot_flags();
        let bindings = Slot::ALL
            .into_iter()
            .filter_map(|slot| {
                let owner = self.authority_binding(slot)?;
                let epoch = self.authority.epoch(slot as usize, owner.generation)?;
                let flags = flags[slot as usize];
                Some((
                    modem(slot),
                    (sim(slot), u32::from(slot.number()), epoch, flags),
                ))
            })
            .collect();
        (
            bindings,
            self.children_with(|o| self.authority_child_epoch(o)),
        )
    }

    pub(super) fn authority_request(
        &self,
        request: &Message,
        mutating: bool,
    ) -> std::result::Result<(), MethodErr> {
        require_authority(query::owns_manager(self.connection), || {
            self.authorize_adapter(request, mutating)
        })
    }

    pub(super) fn authorize_adapter(&self, request: &Message, mutating: bool) -> bool {
        view::authorize(
            request.sender().as_deref(),
            self.uid,
            mutating,
            |sender| query::uid(self.connection, sender),
            |sender| {
                if let Some(policy) = self.policy {
                    return policy
                        .permit_write(self.connection, Some((sender, self.generations())));
                }
                query::owns_adapter(self.connection, sender)
            },
        )
    }

    pub(super) fn published_child(&self, object: &Object) -> bool {
        self.published_in(object, &super::publish::InboxView::default())
    }

    pub(super) fn published_in(&self, object: &Object, view: &super::publish::InboxView) -> bool {
        let owner = object.owner;
        if self.projected_binding(owner.slot) != Some(owner) {
            return false;
        }
        match object.state {
            State::Call(..) => self.work.voice.visible(&self.backend, owner, object.id),
            State::Sms(..) => self.inbox_visible(object, view) && self.message_visible(object),
        }
    }

    pub(super) fn check_request(&mut self, command: &Command, wrapped: bool) -> Gate {
        let owner = command.owner;
        if self.authority_binding(owner.slot) != Some(owner) {
            return Err(Error::WrongState);
        }
        let child = |id| {
            let object = self.backend.object(id)?;
            if object.owner != owner
                || !self.published_child(object)
                || wrapped && self.authority_child_epoch(object).is_none()
            {
                return Err(Error::WrongState);
            }
            Ok(())
        };
        if wrapped {
            route(&command.action, self.service_flags(owner), child)?;
        } else if let Action::DeleteCall(id) | Action::Delete(id) = command.action {
            // These direct methods target the modem. Unlike a method on
            // the child itself, its discover() did not check the argument.
            child(id)?;
            return Ok(());
        }
        if let Action::CreateCall(number) = &command.action {
            // D18 voice_modem rejects a second call on this shared radio
            // only after checking the destination. A pending action on
            // an existing object still has its own InProgress semantics.
            if self.work.voice.owns_ims()
                || self
                    .backend
                    .objects()
                    .any(|o| matches!(o.state, State::Call(phase, _) if phase != CallState::Ended))
            {
                a22x_voice_service::cs::wire::normalize(number)?;
                return Err(Error::Rejected);
            }
        }
        if let Action::Send(id) = command.action {
            let state = self.work.sms.state(&self.backend, id)?;
            if state == SmsState::Sending {
                return Err(Error::InProgress);
            }
            crate::api::require_unsent(&self.backend, owner, id, state)?;
        }
        // The serialized dispatcher holds &mut Manager for this call. No
        // adapter guard survives dispatch or spans a deferred reply.
        let io = self.work.io()?;
        #[cfg(not(feature = "service"))]
        if io.private_datagram() {
            // The test transport has no independent device witness.
            return Ok(());
        }
        // Direct MM and Authority1 both cross the sender/UID round trips.
        // Reconfirm the same physical line, including for new drafts.
        io.confirm_line(owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::backend::SmsOptions;

    #[test]
    fn delayed_reply_stays_with_its_original_grant_even_without_a_sim_change() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let mut view = View::default();
            let envelope = |slot, epoch: u64| {
                Message::new_method_call(MM, ROOT, EXT, "Invoke")
                    .unwrap()
                    .append3(modem(slot), epoch, modem(slot))
                    .append2("Cancel", Vec::<dbus::arg::Variant<String>>::new())
            };
            let first = envelope(slot, 1);
            let other = if slot == Slot::One {
                Slot::Two
            } else {
                Slot::One
            };
            view.update([1, 1], Some(true), || 0).unwrap();
            assert!(reply_matches(&view, owner, &first));
            assert!(!reply_matches(&view, owner, &envelope(other, 1)));
            view.update([1, 1], None, || 0).unwrap();
            assert!(!reply_matches(&view, owner, &first));
            view.update([1, 1], Some(true), || 0).unwrap();
            assert!(!reply_matches(&view, owner, &first));
            assert!(reply_matches(&view, owner, &envelope(slot, 2)));
            assert!(!reply_matches(&view, owner, &envelope(slot, 0)));
            view.update([2, 2], Some(true), || 0).unwrap();
            assert!(!reply_matches(&view, owner, &envelope(slot, 3)));
        }
    }

    #[test]
    fn wrapped_errors_keep_the_inner_name_message_and_reply_serial() {
        for (path, interface, member) in [
            (ROOT.into(), EXT, "Invoke"),
            (modem(Slot::Two), USSD, "Respond"),
        ] {
            let mut request = Message::new_method_call(MM, path, interface, member).unwrap();
            request.set_serial(89);
            for (response, code, diagnostic) in [
                (Err(Error::WrongState), "WrongState", "operation refused"),
                (
                    Ok(api::Response::UssdFailure("dialogue expired".into())),
                    "Failed",
                    "dialogue expired",
                ),
            ] {
                let mut message = api::reply(&request, response)
                    .unwrap_err()
                    .to_message(&request);
                assert_eq!(message.get_reply_serial(), Some(89));
                let error = message.as_result().unwrap_err();
                let expected = format!("{MM}.Error.Core.{code}");
                assert_eq!(error.name(), Some(expected.as_str()));
                assert_eq!(error.message(), Some(diagnostic));
            }
        }
    }

    #[test]
    fn only_a_current_unlocked_line_has_authority() {
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let mut line = Line {
                owner,
                state: LineState::Home,
            };
            for unlock in 0..=7 {
                let expected = matches!(unlock, 1 | 3 | 5).then_some(owner);
                assert_eq!(token(line, line.state, unlock), expected);
            }
            for state in [LineState::Pin, LineState::Puk, LineState::Absent] {
                assert_eq!(token(line, state, 1), None);
                line.state = state;
                assert_eq!(token(line, state, 1), None);
            }
            line.state = LineState::Searching;
            assert_eq!(token(line, line.state, 1), Some(owner));
            line.owner.generation = 0;
            assert_eq!(token(line, line.state, 1), None);
        }
    }

    #[test]
    fn gate_requires_the_exact_published_capability() {
        let never = |_| panic!("no child expected");
        let draft = Action::Create(String::new(), String::new(), SmsOptions::default());
        let dial = Action::CreateCall(String::new());
        assert_eq!(route(&draft, 0x45, never), Err(Error::Unsupported));
        assert_eq!(route(&draft, 0x47, never), Ok(()));
        assert_eq!(route(&dial, 0x06, never), Err(Error::Unsupported));
        assert_eq!(route(&dial, 0x47, never), Ok(()));
        for action in [Action::Cancel, Action::Respond(String::new())] {
            assert_eq!(route(&action, 0x47, never), Err(Error::WrongState));
            assert_eq!(route(&action, 0x08, never), Err(Error::Unsupported));
            assert_eq!(route(&action, 0x4f, never), Ok(()));
        }
        assert_eq!(
            route(&Action::HangupAll, u32::MAX, never),
            Err(Error::Unsupported)
        );
    }
}
