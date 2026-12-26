//! MM is the sole publisher for both SIMs. A client gets Messaging.Added or
//! Deleted through sms_membership, never through an extra desktop helper.
//! The paired .12 profile grants the inbox writer, but no dedicated MMS
//! driver, APN database, route attestation or bearer export authority.
use super::{Binding, Id, Manager, Slot};
use crate::{api::child, bus::ObjectPath};
use a22x_mm_notification::{Change, Event, Kind, Message};
use a22x_telephony::backend::{Backend, Direction, Object, SmsState, State};

fn receipt(change: Change) -> Option<(Binding, Id, Event)> {
    match change {
        Change::Added {
            owner,
            id,
            direction: Direction::Incoming,
            state: State::Sms(SmsState::Received),
        } => Some((owner, id, Event::Added)),
        Change::Removed {
            owner,
            id,
            state: State::Sms(SmsState::Received),
        } => Some((owner, id, Event::Deleted)),
        _ => None,
    }
}

fn permitted(owner: Binding, binary: bool, link: impl FnOnce() -> Option<Binding>) -> bool {
    !binary || owner.slot == Slot::One && link() == Some(owner)
}

fn matches_receipt(grant: Message, expected: (Binding, Id, Event)) -> bool {
    (grant.owner, grant.id, grant.event) == expected
        && (grant.kind != Kind::Mms || grant.owner.slot == Slot::One)
}

/// The local Create path has no incoming receipt. Require the exact draft
/// owner and direction before announcing it. A delete must already have
/// removed the child, even if its parent is retiring in this same batch.
fn local_event(backend: &Backend, current: Option<Binding>, change: Change) -> bool {
    match change {
        Change::Added {
            owner,
            id,
            direction: Direction::Outgoing,
            state: State::Sms(SmsState::Draft),
        } => {
            current == Some(owner)
                && backend.object(id).is_ok_and(|object| {
                    object.owner == owner
                        && object.direction == Direction::Outgoing
                        && object.state == State::Sms(SmsState::Draft)
                })
        }
        Change::Removed {
            id,
            state: State::Sms(state),
            ..
        } => state != SmsState::Received && backend.object(id).is_err(),
        _ => false,
    }
}

impl Manager<'_> {
    /// Before announce_data and backend.drain, so the existing publication
    /// site sends the corresponding deletions before the disconnect reply.
    pub(super) fn flush_mms_reset(&mut self) -> crate::Result<()> {
        let Some(rx) = &mut self.work.incoming else {
            return Ok(());
        };
        let reset = rx
            .mms
            .flush_reset(&mut self.backend, &mut rx.inbox)
            .map_err(|_| "MMS reset")?;
        #[cfg(not(feature = "service"))]
        if let Some(owner) = reset {
            rx.mms_registration = None;
            self.release_mms_export(owner)?;
        }
        #[cfg(feature = "service")]
        let _ = reset;
        Ok(())
    }

    /// Called only after checking the projected line and the durable
    /// Inbox snapshot. Local drafts and read-only replays have no Inbox.
    pub(super) fn message_visible(&self, object: &Object) -> bool {
        if object.direction == Direction::Outgoing {
            return true;
        }
        let Some(rx) = &self.work.incoming else {
            return !cfg!(feature = "service") && self.policy.is_none();
        };
        !rx.faulted()
            && permitted(object.owner, rx.inbox.data(object.id).is_some(), || {
                self.mms_owner()
            })
    }

    /// Recheck the exclusive writer once per incoming batch, after disk
    /// completion. Periodic empty polls and outgoing sends incur no bus IO.
    pub(super) fn check_message_batch(&self, changes: &[Change]) -> crate::Result<()> {
        if self.work.incoming.is_some()
            && changes
                .iter()
                .copied()
                .filter_map(receipt)
                .any(|(owner, _, _)| self.backend.line(owner.slot).owner == owner)
        {
            self.policy
                .ok_or("inbox owner")?
                .verify_writer(self.connection)?;
        }
        Ok(())
    }

    /// Consume the original backend event once. A removal on a retired
    /// generation still has to prune sms_membership's old cache silently.
    pub(super) fn message_event(
        &mut self,
        change: Change,
        current: Option<Binding>,
        paths: &[ObjectPath],
    ) -> crate::Result<bool> {
        let Some(expected @ (owner, id, event)) = receipt(change) else {
            return Ok(local_event(&self.backend, current, change));
        };
        if self.backend.is_status_report(id) {
            // Made by this owner from a matched report: no spool receipt.
            let listed = paths.contains(&child(id, State::Sms(SmsState::Received)));
            return Ok(match event {
                Event::Added => current == Some(owner) && listed,
                Event::Deleted => !listed,
            });
        }
        let Some(rx) = &mut self.work.incoming else {
            return Ok(!cfg!(feature = "service") && self.policy.is_none());
        };
        let listed = paths.contains(&child(id, State::Sms(SmsState::Received)));
        let visible = current == Some(owner)
            && !rx.faulted()
            && match event {
                Event::Added => listed,
                Event::Deleted => !listed && rx.inbox.snapshot(&self.backend, owner).is_ok(),
            };
        let now_ns = a22x_n084_io::clock().map_err(|_| "inbox clock")?.boot_ns;
        let grant = rx
            .mms
            .notification(&self.backend, &rx.inbox, change, now_ns, |witness| {
                visible && witness == owner
            })
            .map_err(|_| "inbox notification")?;
        Ok(event == Event::Deleted && current != Some(owner)
            || grant.is_some_and(|g| matches_receipt(g, expected)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bus::{modem, MESSAGING, PROPS},
        incoming::mms_adapter::Controller,
        service::sms_publication::Published,
    };
    use a22x_telephony::{
        subscription::{Line, LineState},
        Error,
    };
    use std::num::NonZeroU32;

    fn line(slot: Slot) -> Binding {
        Binding {
            slot,
            generation: 1,
        }
    }

    #[test]
    fn local_drafts_cannot_substitute_for_an_incoming_receipt_or_another_generation() {
        let mut backend = Backend::new(NonZeroU32::MIN);
        for slot in Slot::ALL {
            let owner = line(slot);
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            let id = backend
                .draft_sms(owner, "00".into(), "x".into(), Default::default())
                .unwrap();
            let add = Change::Added {
                owner,
                id,
                direction: Direction::Outgoing,
                state: State::Sms(SmsState::Draft),
            };
            let delete = Change::Removed {
                owner,
                id,
                state: State::Sms(SmsState::Draft),
            };
            let successor = Binding {
                generation: 2,
                ..owner
            };
            assert!(local_event(&backend, Some(owner), add));
            assert!(!local_event(&backend, Some(successor), add));
            assert!(!local_event(&backend, None, add));
            assert!(!local_event(&backend, Some(owner), delete));
            let incoming = backend
                .incoming(owner, 1, String::new(), Some("x".into()))
                .unwrap();
            assert!(!local_event(
                &backend,
                Some(owner),
                Change::Added {
                    owner,
                    id: incoming,
                    direction: Direction::Outgoing,
                    state: State::Sms(SmsState::Draft),
                }
            ));
            let mut queue = a22x_sms_core::State::default();
            queue.prepare(&mut backend, owner, 1, 1, id).unwrap();
            assert!(!local_event(&backend, Some(owner), add));
            let ticket = queue.next(&mut backend, 2).unwrap().unwrap();
            queue.refuse(&mut backend, ticket, 3).unwrap();
            assert!(!local_event(&backend, Some(owner), add));
            queue.delete(&mut backend, owner, id).unwrap();
            assert!(local_event(&backend, Some(owner), delete));
            assert!(!local_event(&backend, Some(owner), add));
            assert!(!local_event(
                &backend,
                Some(owner),
                Change::Removed {
                    owner,
                    id,
                    state: State::Sms(SmsState::Received),
                }
            ));
        }
    }

    #[test]
    fn ordinary_arrivals_do_not_require_a_data_session_or_inherit_an_mms_route() {
        for slot in Slot::ALL {
            let owner = line(slot);
            assert!(permitted(owner, false, || panic!("ordinary SMS")));
            assert!(!permitted(owner, true, || None));
            assert!(!permitted(owner, true, || Some(Binding {
                generation: 2,
                ..owner
            })));
            assert_eq!(permitted(owner, true, || Some(owner)), slot == Slot::One);
        }
        assert!(!permitted(line(Slot::Two), true, || Some(line(Slot::One))));
    }

    #[test]
    fn writer_is_verified_before_arming_and_each_card_retires_separately() {
        let mut controller = Controller::default();
        assert_eq!(
            controller.admit_notifications(|| Err(Error::Aborted)),
            Err(Error::Aborted)
        );
        assert!(controller.uncertain());
        assert_eq!(
            controller.admit_notifications(|| panic!("must not retry")),
            Err(Error::Aborted)
        );
        let mut accepted = Controller::default();
        accepted.admit_notifications(|| Ok(())).unwrap();
        accepted
            .admit_notifications(|| panic!("already admitted"))
            .unwrap();
        for slot in Slot::ALL {
            accepted.retire_notifications(line(slot)).unwrap();
            assert_eq!(accepted.retire_notifications(line(slot)), Err(Error::Stale));
        }
    }

    #[test]
    fn receipt_and_single_signal_site_preserve_the_real_modem() {
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        let mut signals = Published::default();
        for slot in Slot::ALL {
            let owner = line(slot);
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            let id = backend
                .incoming(owner, 1, String::new(), Some("test".into()))
                .unwrap();
            let path = child(id, State::Sms(SmsState::Received));
            let arrived = backend.drain().filter_map(receipt).collect::<Vec<_>>();
            assert_eq!(arrived, [(owner, id, Event::Added)]);
            let grant = |owner, kind, event| Message {
                owner,
                id,
                kind,
                event,
            };
            assert!(matches_receipt(
                grant(owner, Kind::Sms, Event::Added),
                arrived[0]
            ));
            assert!(!matches_receipt(
                grant(owner, Kind::Sms, Event::Deleted),
                arrived[0]
            ));
            assert!(!matches_receipt(
                grant(
                    Binding {
                        generation: 2,
                        ..owner
                    },
                    Kind::Sms,
                    Event::Added
                ),
                arrived[0]
            ));
            assert_eq!(
                matches_receipt(grant(owner, Kind::Mms, Event::Added), arrived[0]),
                slot == Slot::One
            );
            let added = |cache: &mut Published| {
                cache.membership(
                    Some(owner),
                    owner,
                    id,
                    Some(Direction::Incoming),
                    vec![path.clone()],
                )
            };
            let added_signals = added(&mut signals).unwrap();
            let [properties, event] = added_signals.as_slice() else {
                panic!("expected Messages then Added");
            };
            assert_eq!(properties.interface().as_deref(), Some(PROPS));
            assert_eq!(event.path().unwrap(), modem(slot));
            assert_eq!(event.interface().as_deref(), Some(MESSAGING));
            assert_eq!(event.member().as_deref(), Some("Added"));
            assert_eq!(
                event.read2::<ObjectPath, bool>().unwrap(),
                (path.clone(), true)
            );
            assert!(added(&mut signals).is_none());
            backend.delete(owner, id).unwrap();
            let removed = backend.drain().filter_map(receipt).collect::<Vec<_>>();
            assert_eq!(removed, [(owner, id, Event::Deleted)]);
            let deleted_signals = signals
                .membership(Some(owner), owner, id, None, vec![])
                .unwrap();
            let [_, event] = deleted_signals.as_slice() else {
                panic!("expected Messages then Deleted");
            };
            assert_eq!(event.path().unwrap(), modem(slot));
            assert_eq!(event.member().as_deref(), Some("Deleted"));
            assert_eq!(event.read1::<ObjectPath>().unwrap(), path);
            assert!(signals
                .membership(Some(owner), owner, id, None, vec![])
                .is_none());
            backend
                .draft_sms(owner, "00001".into(), "test".into(), Default::default())
                .unwrap();
            assert!(backend.drain().all(|change| receipt(change).is_none()));
        }
    }

    #[test]
    fn card_rollover_is_silent_and_does_not_consume_the_other_lines_receipt() {
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        let mut signals = Published::default();
        let [first, second] = Slot::ALL.map(|slot| {
            let owner = line(slot);
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            let id = backend
                .incoming(owner, 1, String::new(), Some("test".into()))
                .unwrap();
            let path = child(id, State::Sms(SmsState::Received));
            assert!(signals
                .membership(
                    Some(owner),
                    owner,
                    id,
                    Some(Direction::Incoming),
                    vec![path]
                )
                .is_some());
            (owner, id)
        });
        let next = Binding {
            generation: 2,
            ..first.0
        };
        assert!(signals
            .membership(Some(next), first.0, first.1, None, vec![])
            .is_none());
        assert!(signals
            .membership(Some(first.0), first.0, first.1, None, vec![])
            .is_none());
        let deleted_signals = signals
            .membership(Some(second.0), second.0, second.1, None, vec![])
            .unwrap();
        let [_, event] = deleted_signals.as_slice() else {
            panic!("expected other SIM's Messages then Deleted");
        };
        assert_eq!(event.path().unwrap(), modem(second.0.slot));
        assert_eq!(event.member().as_deref(), Some("Deleted"));
    }
}
