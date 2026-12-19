//! D18 disconnect resets the primary MMS request, even after its bearer
//! expired. Data can revoke that request, but only MM owns the Inbox and
//! Backend together. Keep the exact intent until the publication barrier.
use super::Controller;
use crate::engine::Work;
use a22x_data_service::Error;
use a22x_inbox_service::{Backend, Inbox};
use a22x_mms_service::{Action, Binding, Slot};

impl Work {
    /// For data-service Line::mms_present only. Global idle checks also
    /// consider requests without a context and remain separate.
    pub(crate) fn mms_present(&self, owner: Binding) -> bool {
        self.incoming
            .as_ref()
            .is_some_and(|rx| !rx.faulted() && rx.mms.has_context_for(owner))
    }

    /// Only data_service::Update::reset_mms grants this transition. In
    /// particular a held primary or secondary disconnect does not call it.
    pub(crate) fn reset_mms(&mut self, owner: Binding) -> Result<(), Error> {
        if owner.slot != Slot::One || owner.generation == 0 {
            return Err(Error::Stale);
        }
        let Some(rx) = &mut self.incoming else {
            // Guest and startup have no attached collector.
            return Ok(());
        };
        if rx.faulted() {
            return Err(Error::Aborted);
        }
        rx.mms.request_reset(owner)?;
        #[cfg(not(feature = "service"))]
        if rx.mms.reset_pending() {
            rx.mms_registration = None;
        }
        Ok(())
    }
}

impl Controller {
    fn has_context_for(&self, owner: Binding) -> bool {
        owner.slot == Slot::One
            && !self.reset_pending()
            && self
                .state()
                .context()
                .is_some_and(|link| link.request.binding() == owner)
    }

    pub(crate) fn reset_pending(&self) -> bool {
        self.pending_reset.is_some()
    }

    fn request_reset(&mut self, owner: Binding) -> Result<(), Error> {
        let Some(intent) = self.state().intent().or(self.pending_reset) else {
            return Ok(());
        };
        if intent.binding() != owner || self.pending_reset.is_some_and(|old| old != intent) {
            return Err(Error::Stale);
        }
        self.pending_reset = Some(intent);
        Ok(())
    }

    fn take_reset(&mut self, current: Binding) -> Result<Option<(Binding, Vec<Action>)>, Error> {
        let Some(expected) = self.pending_reset else {
            return Ok(None);
        };
        if self.uncertain {
            return Err(Error::Aborted);
        }
        let owner = expected.binding();
        let actions = match self.state().intent() {
            Some(intent) if intent == expected && current == owner => self.interrupt(owner),
            Some(_) => return Err(Error::Stale),
            // Receiver::interrupt already withdrew the original generation.
            // Its marker must not be used to address the replacement card.
            None => Vec::new(),
        };
        self.pending_reset = None;
        Ok(Some((owner, actions)))
    }

    pub(crate) fn flush_reset(
        &mut self,
        backend: &mut Backend,
        inbox: &mut Inbox,
    ) -> Result<Option<Binding>, Error> {
        // MM may publish a registration change before the next Inbox poll.
        // Revoke only the affected request, including an unconfirmed export.
        let line = backend.line(Slot::One);
        if !self.reset_pending() && super::registration::lost(line, self.state()) {
            self.request_reset(line.owner)?;
        }
        let Some((owner, actions)) = self.take_reset(line.owner)? else {
            return Ok(None);
        };
        // Never discard an in-flight archive receipt or retire ordinary SMS.
        // Existing withdraw_mms keeps sources held and stages the removals.
        let _ = self
            .apply(backend, inbox, actions)
            .inspect_err(|_| self.uncertain = true)?;
        Ok(Some(owner))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use a22x_bearer_core as bearer;
    use a22x_mms_service::{
        Action, Context, Database, Event, ExportToken, Family, Registration, Request,
    };

    const SIM1: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };
    const SIM2: Binding = Binding {
        slot: Slot::Two,
        ..SIM1
    };
    const NEW_CARD: Binding = Binding {
        generation: 2,
        ..SIM1
    };
    const APNS: &[u8] = br#"<apns><apn mcc="001" mnc="01" apn="mms.test" type="mms" mmsc="https://mmsc.test/submit"/></apns>"#;

    pub(crate) fn pending() -> (Controller, Registration<'static>, ExportToken) {
        let registration = Registration {
            present: true,
            session: true,
            identity_received: true,
            ready: true,
            connected: true,
            modem_connected: true,
            unlock_required: 1,
            primary_slot: 1,
            single_slot: true,
            active: true,
            home: "00101",
            operator: "00101",
            packet_service_state: 2,
            registration_state: 1,
            primary_apn: Some("data.test"),
        };
        let mut controller = Controller::default();
        let request = controller
            .prepare(
                SIM1,
                1,
                10,
                Request {
                    registration,
                    providers: Database::Missing,
                    apns: Database::Bytes(APNS),
                    existing: &[],
                },
            )
            .unwrap();
        assert!(!controller.has_context_for(SIM1));
        let actions = controller
            .observe(
                SIM1,
                11,
                Event::Confirm {
                    registration,
                    link: Box::new(Context {
                        request,
                        slot: Slot::One,
                        cid: 4,
                        interface: "mms0".into(),
                        role: "mms".into(),
                        confirmed: true,
                        isolated_routes: true,
                        apn: "mms.test".into(),
                        expires_at_ns: 20,
                        v4: Some(Family {
                            address: "192.0.2.41".into(),
                            prefix: 24,
                            ..Default::default()
                        }),
                        v6: None,
                    }),
                    internet: "data0",
                    ims: "ims0",
                    path_in_use: false,
                },
            )
            .unwrap();
        let [Action::Export { token, .. }] = actions.as_slice() else {
            panic!("missing export")
        };
        assert!(controller.state().staged(*token).is_some());
        assert!(!controller.has_context_for(SIM1));
        (controller, registration, *token)
    }

    pub(crate) fn published() -> (Controller, Registration<'static>) {
        let (mut controller, registration, token) = pending();
        let actions = controller
            .observe(
                SIM1,
                12,
                Event::Exported {
                    registration,
                    token,
                    success: true,
                },
            )
            .unwrap();
        assert!(matches!(actions.as_slice(), [Action::Advertise { .. }]));
        (controller, registration)
    }

    #[test]
    fn absence_and_export_failure_do_not_create_a_context() {
        let work = Work::new(None);
        assert!(!work.mms_present(SIM1));
        assert!(!work.mms_present(SIM2));
        let (mut controller, registration, token) = pending();
        assert!(controller
            .observe(
                SIM1,
                12,
                Event::Exported {
                    registration,
                    token,
                    success: false,
                }
            )
            .is_err());
        assert!(!controller.has_context_for(SIM1));
    }

    #[test]
    fn only_the_published_owner_recognizes_the_reserved_path() {
        let (controller, _) = published();
        for (binding, expected) in [(SIM1, true), (SIM2, false), (NEW_CARD, false)] {
            let mms_present = controller.has_context_for(binding);
            assert_eq!(mms_present, expected);
            let mut state = bearer::State::default();
            let snapshot = bearer::Snapshot {
                mms_present,
                ..Default::default()
            };
            let _ = state
                .observe(binding, 1, bearer::Event::Snapshot(snapshot))
                .unwrap();
            let target = bearer::target(bearer::MMS_BEARER);
            let expected = if expected {
                bearer::Error::Unsupported
            } else {
                bearer::Error::InvalidArgs
            };
            for (id, req) in [
                (1, bearer::Request::DeleteBearer(target)),
                (2, bearer::Request::SimpleDisconnect(target)),
            ] {
                assert_eq!(state.prepare(binding, id, 1, req).err(), Some(expected));
            }
        }
        assert!(controller.has_context_for(SIM1));
    }

    #[test]
    fn expiry_keeps_the_request_but_not_the_context() {
        let (mut controller, registration) = published();
        assert!(controller.check(SIM1, 19, registration).is_empty());
        assert!(controller.has_context_for(SIM1));
        let actions = controller.check(SIM1, 20, registration);
        assert!(matches!(actions.as_slice(), [Action::Withdraw { .. }]));
        assert!(controller.state().intent().is_some());
        assert!(!controller.has_context_for(SIM1));
    }

    #[test]
    fn a_replacement_does_not_inherit_the_previous_context() {
        let (mut controller, registration) = published();
        let _ = controller.check(NEW_CARD, 13, registration);
        assert!(!controller.has_context_for(SIM1));
        assert!(!controller.has_context_for(NEW_CARD));
        assert!(controller.state().intent().is_none());
    }

    #[test]
    fn no_inbox_needs_no_driver_even_in_guest() {
        let mut work = Work::new(None);
        assert_eq!(work.reset_mms(SIM1), Ok(()));
        assert_eq!(work.reset_mms(SIM2), Err(Error::Stale));
        assert_eq!(
            work.reset_mms(Binding {
                generation: 0,
                ..SIM1
            }),
            Err(Error::Stale)
        );
        assert!(work.incoming.is_none());
    }

    #[test]
    fn only_a_nonheld_primary_disconnect_revokes_exactly_one_export() {
        for owner in [SIM1, SIM2] {
            for held in [true, false] {
                for request in [
                    bearer::Request::BearerDisconnect,
                    bearer::Request::SimpleDisconnect(bearer::target("/")),
                ] {
                    let (mut controller, _) = published();
                    let mut data = bearer::State::default();
                    let snapshot = bearer::Snapshot {
                        held,
                        mms_present: controller.has_context_for(owner),
                        ..Default::default()
                    };
                    let _ = data
                        .observe(owner, 13, bearer::Event::Snapshot(snapshot))
                        .unwrap();
                    let update = data.prepare(owner, 1, 14, request).unwrap();
                    assert_eq!(update.reset_mms, owner == SIM1 && !held);
                    if !update.reset_mms {
                        assert!(controller.has_context_for(SIM1));
                        continue;
                    }
                    controller.request_reset(owner).unwrap();
                    controller.request_reset(owner).unwrap();
                    assert!(!controller.has_context_for(SIM1));
                    let (target, actions) = controller.take_reset(SIM1).unwrap().unwrap();
                    assert_eq!(target, SIM1);
                    assert!(matches!(
                        actions.as_slice(),
                        [Action::Withdraw { owner: SIM1 }]
                    ));
                    assert!(controller.state().context().is_none());
                    assert!(controller.state().intent().is_none());
                    controller.request_reset(owner).unwrap();
                    assert!(controller.take_reset(SIM1).unwrap().is_none());
                }
            }
        }
    }

    #[test]
    fn pending_export_and_expired_context_cannot_be_revived_by_old_confirmations() {
        let (mut controller, registration, token) = pending();
        let confirm = || Event::Exported {
            registration,
            token,
            success: true,
        };
        controller.request_reset(SIM1).unwrap();
        assert!(controller.observe(SIM1, 12, confirm()).is_err());
        assert!(controller.take_reset(SIM1).unwrap().unwrap().1.is_empty());
        assert!(controller.state().staged(token).is_none());
        assert!(controller.observe(SIM1, 13, confirm()).is_err());
        assert!(controller.state().intent().is_none());

        let (mut controller, registration) = published();
        assert!(matches!(
            controller.check(SIM1, 20, registration).as_slice(),
            [Action::Withdraw { owner: SIM1 }]
        ));
        assert!(controller.state().intent().is_some());
        controller.request_reset(SIM1).unwrap();
        assert!(controller.take_reset(SIM1).unwrap().unwrap().1.is_empty());
        assert!(controller.state().intent().is_none());
    }

    #[test]
    fn rollover_keeps_the_old_intent_until_interrupt_and_never_withdraws_twice() {
        let (mut controller, registration) = published();
        let active = controller.state().intent();
        assert_eq!(controller.request_reset(SIM2), Err(Error::Stale));
        assert_eq!(controller.request_reset(NEW_CARD), Err(Error::Stale));
        assert!(controller.has_context_for(SIM1));
        controller.request_reset(SIM1).unwrap();
        assert!(controller.check(NEW_CARD, 13, registration).is_empty());
        assert!(matches!(controller.take_reset(NEW_CARD), Err(Error::Stale)));
        assert!(controller.state().intent() == active);
        assert!(controller.reset_pending());
        assert!(matches!(
            controller.interrupt(SIM1).as_slice(),
            [Action::Withdraw { owner: SIM1 }]
        ));
        let request = || Request {
            registration,
            providers: Database::Missing,
            apns: Database::Bytes(APNS),
            existing: &[],
        };
        assert!(controller.prepare(NEW_CARD, 1, 13, request()).is_err());
        let (owner, actions) = controller.take_reset(NEW_CARD).unwrap().unwrap();
        assert_eq!(owner, SIM1);
        assert!(actions.is_empty());
        let successor = controller.prepare(NEW_CARD, 1, 14, request()).unwrap();
        assert_eq!(controller.request_reset(SIM1), Err(Error::Stale));
        assert!(controller.state().intent() == Some(successor));
    }

    #[test]
    fn uncertain_worker_retains_the_original_request_and_never_issues_a_reset_action() {
        let (mut controller, _) = published();
        let active = controller.state().intent();
        controller.request_reset(SIM1).unwrap();
        controller.uncertain = true;
        assert!(matches!(controller.take_reset(SIM1), Err(Error::Aborted)));
        assert!(controller.state().intent() == active && controller.reset_pending());
        assert!(!controller.has_context_for(SIM1));
    }

    #[test]
    fn disconnect_preserves_an_outstanding_archive_receipt_on_either_sim() {
        use a22x_inbox_service::Completion;
        use a22x_telephony::subscription::{Line, LineState};
        use std::num::NonZeroU32;
        for owner in [SIM1, SIM2] {
            let (mut controller, _) = published();
            let mut backend = Backend::new(NonZeroU32::MIN);
            backend
                .update_line(Line {
                    owner,
                    state: LineState::Home,
                })
                .unwrap();
            let id = backend
                .incoming(owner, 1, String::new(), Some("test".into()))
                .unwrap();
            let receipt = || Completion {
                owner,
                serial: 8,
                id,
                files: vec![3],
                result: Ok(()),
            };
            controller.receipt = Some(receipt());
            controller.request_reset(SIM1).unwrap();
            let _ = controller.take_reset(SIM1).unwrap().unwrap();
            assert_eq!(controller.complete(&receipt(), owner, 8, id), Ok(()));
            assert!(controller.receipt.is_none());
            assert!(!controller.uncertain());
        }
    }
}
