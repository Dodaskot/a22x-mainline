//! Exercise the real service boundary with synthetic, non-writing fault ports.
use super::*;
use a22x_ims_reg_event::{Handled, RegistrationEvents};

fn snapshot(service: &RegistrationEvents, io: &Flow, step: &str, handled: Option<&Handled>) {
    let active = u8::from(service.handler_installed());
    let direction = service.direction().map_or("-", Direction::as_str);
    let next = service
        .deadline_ns()
        .map_or_else(|| "-".into(), |ns| ns.to_string());
    let consumed = handled.map_or("-", |h| if h.consumed() { "true" } else { "false" });
    println!(
        "SERVICE\t{}\t{step}\t{active}\t{direction}\t{next}\t{consumed}\t{}\t{}",
        io.owner.slot.number(),
        io.sent.len(),
        io.answers.len()
    );
}

#[cfg_attr(test, test)]
pub fn replay_errors() {
    let response = format!("SIP/2.0 200 OK\r\nP-Associated-URI: <{AOR}>\r\n\r\n");
    for owner in [ONE, TWO] {
        let mut service = RegistrationEvents::new(owner);
        let mut io = Flow::new(owner);
        assert_eq!(
            service.install(&response, "", None),
            Err(Error::InvalidArgs)
        );
        assert!(!service.handler_installed());
        assert_eq!(service.direction(), None);
        snapshot(&service, &io, "cold-setup-fault", None);

        assert_eq!(service.install(&response, CONTACT, None), Ok(true));
        assert_eq!(service.tick(0, &mut io), Ok(true));
        let note = io.notify(1, "deactivated", "active;expires=120");
        assert!(service.handler_installed());
        assert_eq!(io.sent.len(), 1);
        snapshot(&service, &io, "started", None);

        assert_eq!(
            service.install("SIP/2.0 200 OK\r\n\r\n", CONTACT, None),
            Ok(false)
        );
        assert_eq!(
            service.install(&response, "", None),
            Err(Error::InvalidArgs)
        );
        assert_eq!(service.deadline_ns(), Some(SEC / 2));
        snapshot(&service, &io, "replace-fault", None);

        io.error = Some(Error::WrongState);
        let h = service.handle(SEC / 10, &note, &mut io).unwrap();
        assert_eq!(h, Handled::Failed(Error::WrongState));
        assert!(h.consumed());
        assert_eq!(service.direction(), Some(Direction::Unknown));
        assert!(io.answers.is_empty());
        snapshot(&service, &io, "answer-fault", Some(&h));

        io.error = None;
        let next = io.notify(2, "registered", "active;expires=120");
        let h = service.handle(SEC / 5, &next, &mut io).unwrap();
        assert_eq!(
            h,
            Handled::Accepted {
                changed: Some(Direction::Active),
                loss: None
            }
        );
        assert_eq!(io.answers, [200]);
        assert!(!io.log.iter().any(|entry| entry.starts_with("FirstNotify")));
        snapshot(&service, &io, "next-notify", Some(&h));

        io.error = Some(Error::WrongState);
        assert_eq!(service.tick(SEC / 2 - 1, &mut io), Ok(true));
        snapshot(&service, &io, "before-due", None);
        assert_eq!(service.tick(SEC / 2, &mut io), Err(Error::WrongState));
        assert!(service.handler_installed());
        assert_eq!(service.direction(), None);
        assert_eq!(service.deadline_ns(), None);
        snapshot(&service, &io, "tick-fault", None);

        io.error = None;
        let h = service.handle(SEC, &next, &mut io).unwrap();
        assert_eq!(h, Handled::Unrelated);
        assert_eq!(service.tick(2 * SEC, &mut io), Ok(false));
        assert_eq!(io.sent.len(), 1);
        assert_eq!(io.answers, [200]);
        snapshot(&service, &io, "inactive-callback", Some(&h));

        service.close();
        assert!(!service.handler_installed());
        assert_eq!(service.deadline_ns(), None);
        assert_eq!(io.sent.len(), 1);
        snapshot(&service, &io, "closed", None);
    }
}

#[cfg_attr(test, test)]
pub fn service_respects_owner_and_current_identity_while_draining() {
    for (owner, other) in [(ONE, TWO), (TWO, ONE)] {
        let mut service = RegistrationEvents::new(owner);
        let mut io = Flow::new(owner);
        let response = format!("SIP/2.0 200 OK\r\nP-Associated-URI: <{AOR}>\r\n\r\n");
        service.install(&response, CONTACT, None).unwrap();
        service.tick(0, &mut io).unwrap();
        let notice = io.notify(1, "rejected", "active;expires=60");
        let mut wrong = Flow::new(other);
        assert_eq!(service.tick(SEC, &mut wrong), Err(Error::Stale));
        assert_eq!(service.handle(SEC, &notice, &mut wrong), Err(Error::Stale));
        assert!(wrong.answers.is_empty() && wrong.sent.is_empty());
        assert_eq!(service.deadline_ns(), Some(SEC / 2));

        service.refresh("SIP/2.0 200 OK\r\nP-Associated-URI: <sip:other@example.invalid>\r\n\r\n");
        assert_eq!(
            service.handle(1, &notice, &mut io),
            Ok(Handled::Accepted {
                changed: Some(Direction::Lost),
                loss: Some((BindingEvent::Rejected, false))
            })
        );
        assert_eq!(service.deadline_ns(), Some(SEC / 2));
        service.refresh(&response);
        let active = io.notify(2, "registered", "active;expires=60");
        service.handle(2, &active, &mut io).unwrap();
        let removed = io.notify(3, "deactivated", "active;expires=60");
        assert_eq!(
            service.handle(3, &removed, &mut io),
            Ok(Handled::Accepted {
                changed: Some(Direction::Lost),
                loss: Some((BindingEvent::Deactivated, true))
            })
        );
        assert_eq!(service.deadline_ns(), None);
        assert_eq!(service.tick(SEC, &mut io), Ok(false));
        assert_eq!(
            service.handle(SEC, &removed, &mut io),
            Ok(Handled::Accepted {
                changed: None,
                loss: None
            })
        );
        assert_eq!(io.answers, [200, 200, 200, 200]);
        service.close();
        assert_eq!(
            service.handle(SEC, &removed, &mut io),
            Ok(Handled::Unrelated)
        );
        assert_eq!(io.sent.len(), 1);
        assert_eq!(io.answers.len(), 4);
    }
}

#[cfg_attr(test, test)]
pub fn failed_answer_cannot_authorize_loss_or_rearm_the_same_flow() {
    for owner in [ONE, TWO] {
        for err in [
            Error::Rejected,
            Error::Timeout,
            Error::Stale,
            Error::Aborted,
        ] {
            let mut service = RegistrationEvents::new(owner);
            let mut io = Flow::new(owner);
            let response = format!("SIP/2.0 200 OK\r\nP-Associated-URI: <{AOR}>\r\n\r\n");
            service.install(&response, CONTACT, None).unwrap();
            service.tick(0, &mut io).unwrap();
            let notice = io.notify(1, "deactivated", "active;expires=60");
            io.error = Some(err);
            assert_eq!(
                service.handle(1, &notice, &mut io),
                Ok(Handled::Failed(err))
            );
            assert_eq!(service.deadline_ns(), None);
            assert_eq!(service.direction(), None);
            assert_eq!(
                service.install(&response, CONTACT, None),
                Err(Error::WrongState)
            );
            assert_eq!(service.tick(SEC, &mut io), Ok(false));
            assert_eq!(io.answers, [200]);
            assert_eq!(io.sent.len(), 1);
        }
    }
}
