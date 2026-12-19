//! Optional combined-tree tests. The production dependency graph stays acyclic.
#[path = "../../../ims-media/tests/support/mod.rs"]
mod media;
#[allow(dead_code)]
#[path = "../../../ims-registration/tests/common/mod.rs"]
mod registration;
#[path = "../support/mod.rs"]
mod support;

use a22x_ims_incoming::State;
use a22x_ims_media::{Action, Group, Local};
use a22x_ims_outgoing::{Calls, DialPlan};
use a22x_ims_ports::{
    dispatch::{Output, Ports as _},
    *,
};
use registration::{Sim, A, B, HOME};
use std::sync::Arc;
use support::{ready, templates, Random, Recorder};

fn formatter(_: &str, _: &str) -> Option<String> {
    None
}

#[test]
fn actual_registration_profiles_route_two_directions_and_group_handoffs() {
    let dial = Arc::new(DialPlan::default());
    let outgoing = std::array::from_fn(|_| Calls::new(Arc::clone(&dial), formatter, || 123));
    let incoming = std::array::from_fn(|_| State::new());
    let mut sims = [Sim::new(A), Sim::new(B)];
    let mut profiles = Vec::new();
    let mut owners = [A, B].map(|b| media::Synthetic::new(b, 1, 2));
    let mut controls: Vec<_> = owners
        .iter_mut()
        .zip([A, B])
        .map(|((owner, log), binding)| (Local::new(binding, 1, owner).unwrap(), log))
        .collect();
    let mut ports = Ports::with_calls(Random, Recorder::default(), outgoing, incoming)
        .with_groups::<Group<'_>>();
    for sim in &mut sims {
        sim.grant(60);
        let b = sim.owner;
        let view = sim
            .reg
            .profile(b, 1, registration::session(), sim.now)
            .unwrap();
        ports
            .grant(view, sim.now, ready(false), &[(HOME, "online")])
            .unwrap();
        profiles.push(ports.set_voice(b, 1, templates(), &[]).unwrap());
        assert!(ports.registration(b, 1).is_none());
        assert!(ports.endpoint(b, 1).is_some());
    }
    for ((sim, profile), (control, log)) in sims.iter_mut().zip(&profiles).zip(&mut controls) {
        let b = sim.owner;
        sim.confirm();
        ports.availability(b, 1, sim.now, ready(true)).unwrap();
        let path = sim
            .reg
            .view(b, 1, registration::session(), sim.now)
            .unwrap()
            .group_path(0)
            .unwrap()
            .path;
        let pending = control.attach(path, profile.as_ref()).unwrap();
        ports.set_group(b, 1, pending).unwrap();
        let first = ports
            .incoming(
                b,
                1,
                1,
                "INVITE sip:local@example.invalid SIP/2.0\r\n\r\n".into(),
                false,
            )
            .unwrap();
        assert_eq!(first.incoming.owner, b);
        assert!(Arc::ptr_eq(&first.profile, profile));
        assert_eq!(first.incoming.session.sdp_ver, 2);
        assert!(matches!(
            ports.incoming(b, 1, 1, String::new(), false),
            Err(Error::Stale)
        ));
        ports
            .observe(&Output::SdpVersion {
                binding: b,
                dialog: 1,
                version: 4,
            })
            .unwrap();
        assert!(ports.group_config(b, 1, 1, 0).is_err());
        let mo = ports.outgoing(b, 1, 2, "+9990000000", true).unwrap();
        assert!(mo.normalized.is_some() && mo.multi && Arc::ptr_eq(&mo.profile, profile));
        assert_eq!(mo.session.sdp_id, first.incoming.session.sdp_id);
        assert_eq!(dispatch::Ports::outgoing_sdp_version(&ports, b, 1, 2), 4);
        assert_eq!(ports.outgoing_sdp_version(b, 1, 1), 0);
        assert!(ports.group(b, 1, 2).is_none());
        assert_eq!(ports.group_config(b, 1, 2, 6).unwrap().last_serial, 6);
        assert!(ports.group(b, 1, 2).is_some());
        assert!(ports.group(b, 2, 2).is_none());
        assert!(ports.group_config(b, 1, 2, 6).is_err());
        ports
            .observe(&Output::SdpVersion {
                binding: b,
                dialog: 2,
                version: 7,
            })
            .unwrap();
        log.borrow_mut().lost = true;
        ports.availability(b, 1, sim.now, ready(false)).unwrap();
        assert!(ports.registration(b, 1).is_none());
        let cleanup = ports.group(b, 1, 2).unwrap();
        assert!(cleanup.binding_loss());
        assert!(cleanup.release());
        assert!(cleanup.release());
        assert_eq!(log.borrow().keys.len(), 1);
        assert_eq!(log.borrow().keys[0].action, Action::Media);
        assert!(matches!(
            log.borrow().effects.as_slice(),
            [media::Effect::Plan(_)]
        ));
        log.borrow_mut().lost = false;
        ports.availability(b, 1, sim.now, ready(true)).unwrap();
        let next = ports
            .incoming(
                b,
                1,
                3,
                "INVITE sip:local@example.invalid SIP/2.0\r\n\r\n".into(),
                true,
            )
            .unwrap();
        assert_eq!(next.incoming.session.sdp_ver, 7);
        assert!(ports.group(b, 1, 2).is_none());
        dispatch::Ports::voice_setup_failed(&mut ports, b, 1, 3);
        ports.close(b, 1).unwrap();
    }
    assert!(ports.inline_mut().writes.is_empty());
}
