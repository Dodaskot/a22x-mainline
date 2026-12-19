//! First externally relevant consequences of Manager::new, before either
//! line or any MM bus name has been published on the isolated test bus.
use super::*;

impl Manager<'_> {
    pub(crate) fn check_first_turn(&self, attached: bool) {
        let w = &self.work;
        assert_eq!(w.enabled(), attached);
        assert!(self.policy.is_none() && self.visible().next().is_none());
        assert_eq!(self.generations(), [0; 2]);
        assert!(self.pending.is_empty() && self.calls.is_empty());
        assert!(self.projections.iter().all(Option::is_none));
        assert!(self.backend.objects().next().is_none() && self.backend.unresolved().is_none());
        assert!(self.data.is_none() && self.mms_owner().is_none());
        assert!(w.incoming.is_none() && w.completed.is_empty() && w.announce.is_empty());
        assert!(!w.authority_changed && !w.cs_multi);
        assert!(w.audio.is_none());
        assert_eq!(self.mixer, a22x_audio_core::Properties::default());
        assert!(w.voice.active(&self.backend).is_none());
        assert!(!w.voice.switching() && !w.voice.closing() && !w.voice.owns_ims());
        assert!(w.voice.uncertain().is_none() && w.voice.cs().uncertain().is_none());
        assert!(w.sms.head().is_none() && w.sms.phase().is_none());
        assert!(w.ussd.owner().is_none() && w.ussd.active().is_none());
        assert!(w.ussd.pending().is_none() && w.ussd.fence().is_none());
        assert!(w.ussd.uncertain().is_none() && !w.ussd.ussi_selected());
        assert!(w.ussd.cleanup_due().is_none() && w.ussd.cursor().is_none());
        assert!(w.operation_deadline().is_none());
        for slot in Slot::ALL {
            let line = self.backend.line(slot);
            assert_eq!(line.owner.generation, 0);
            assert_eq!(line.state, LineState::Absent);
            assert!(!w.sms.busy(slot) && !w.sms.uncertain(slot));
            assert!(!w.ussd.bound(line.owner));
            assert_eq!(
                w.ussd.properties(slot).state,
                a22x_ussd_service::Phase::Idle
            );
        }
        #[cfg(not(feature = "guest"))]
        {
            assert!(self.modes.is_none() && w.cb.is_none());
            assert!(w.mms_idle() && w.profile_idle(&self.backend));
            assert!(self.ims.idle(w) && !self.ims.fault());
            assert!(self.ims.deadline_ns(w).is_none() && self.ims_fds().is_empty());
        }
        #[cfg(all(feature = "service", not(feature = "guest")))]
        {
            assert!(self.radio.is_none() && self.live.idle());
            assert!(self.live.deadline().is_none());
            assert!(w.ims_process().unwrap().is_none());
            assert!(!w.ims_voice_pending(&self.backend));
        }
        assert_eq!(self.wait(), Duration::from_millis(150));
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
fn late_secondary_starts_its_full_quiet_window_only_after_the_first_agreement() {
    use crate::startup_tests::first_secondary::{at, waiting, DUE, FIRST};
    use a22x_profile_primary::{
        owner::SecondaryState,
        secondary::{DomainChange, Poll},
    };
    use a22x_profile_service::{Binding, Error, Registration, Service, Slot};
    let owner = Binding {
        slot: Slot::Two,
        generation: 7,
    };
    for received in [false, true] {
        let mut line = SecondaryState::default();
        let mut service = Service::new(true);
        let _ = service.bind(owner).unwrap();
        let mut s = waiting();
        let check = DomainChange::first(at(FIRST), s).unwrap();
        service.interrupt_registration(owner).unwrap();
        assert!(service.card().is_none() && line.deadline_ns().is_none());
        // The confirmation may itself take time. Neither the old kick
        // nor the start of the read can contribute to the quiet period.
        let confirmed = DUE + 5_000_000;
        if received {
            s.evidence.crosscheck = Some(s.current);
        }
        let proof = check.confirm(at(confirmed), s);
        let first = line
            .poll(&mut service, owner, at(confirmed), proof)
            .unwrap();
        assert!(first.profile.ticket.is_none() && first.after.track.is_none());
        if !received {
            assert!(first.plan.detach && service.binding().is_none());
            assert!(matches!(service.bind(owner), Err(Error::Stale)));
            continue;
        }
        assert_eq!(first.plan.poll, Poll::Wait);
        let ready_at = confirmed + 500_000_000;
        assert_eq!(line.deadline_ns(), Some(ready_at));
        assert!(line.objects(&service).is_none() && service.card().is_none());
        let early = line
            .poll(&mut service, owner, at(ready_at - 1), Some(s))
            .unwrap();
        assert_eq!(early.plan.poll, Poll::Wait);
        assert!(early.profile.ticket.is_none() && line.objects(&service).is_none());
        let ready = line
            .poll(&mut service, owner, at(ready_at), Some(s))
            .unwrap();
        assert_eq!(ready.plan.poll, Poll::Settings);
        assert!(line.objects(&service).unwrap().last == Some(s.current));
        assert!(ready.profile.ticket.is_none() && service.pending().is_none());
        assert_eq!(service.registration(), Registration::Wait);
    }
}
