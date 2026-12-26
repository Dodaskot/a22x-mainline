use super::*;
use crate::engine::ims_signaling::fixture_line;
use a22x_profile_index::media;
use live::{
    dispatch::ussi::Registration, Availability, Binding, Error, Network, ProfileView, Session, Slot,
};
#[path = "ims_media_catalogue_tests.rs"]
mod catalogue;

fn sample(binding: Binding) -> (ProfileView<'static>, Availability) {
    let me = "2001:db8::1";
    let peer = "2001:db8::2";
    let session = Session::new(me.parse().unwrap(), peer.parse().unwrap(), None).unwrap();
    let policy = fixture_line(binding).policy();
    let view = ProfileView {
        binding,
        epoch: 5,
        until_ns: 150,
        registration: Registration {
            identity: "sip:subscriber@ims.invalid",
            me,
            domain: "ims.invalid",
            pcscf: peer,
            server: "synthetic",
            contact: "<sip:fixture@[2001:db8::1]>",
            port: policy.client,
            proxy_port: 5060,
            routes: &[],
        },
        ps: policy.server,
        policy,
        home: if binding.slot == Slot::One {
            "00101"
        } else {
            "001001"
        },
    };
    (
        view,
        Availability {
            network: Network {
                lte: true,
                session: Some(session),
            },
            registered: true,
            cs_return_until_ns: None,
        },
    )
}

fn local(length: usize) -> String {
    format!(
        r#"{{"call_info":"<local>","codec":"{0}","codec_nb":"{0}","dtmf":"00",
            "rtcp":"91050000db010000","rtcp_mt":"0000000000000000",
            "media_reset":"{1}<mno>","media_tail":"00<mno>","media_end":"{1}<mno>",
            "mno_by_plmn":{{"00101":1,"001001":65535}}}}"#,
        "00".repeat(length),
        "00".repeat(45)
    )
}

/// Made-up audio settings for a registration which has been granted.
pub(in crate::service::ims_live::routes) fn install_synthetic(
    ports: &mut Ports,
    view: ProfileView<'_>,
    at: u64,
) -> Result<(), Error> {
    // The writer wants the session of the SIM in front, as in a real one.
    let body = local(29)
        .replace("91050000", "0091050000")
        .replace("\"0000000000000000\"", "\"0000000000000000000000000000\"");
    install_at(ports, view, media(body.as_bytes(), view.home).unwrap(), at)
}

#[test]
fn profiles_are_private_to_one_live_epoch_and_audio_cannot_renew_it() {
    let body = local(29);
    for slot in Slot::ALL {
        let binding = Binding {
            slot,
            generation: 7,
        };
        let (view, available) = sample(binding);
        let mut ports = super::super::Routes::default()
            .ports(&super::super::Routes::default(), Slot::One)
            .unwrap();
        let data = || media(body.as_bytes(), view.home).unwrap();
        assert_eq!(data().carrier, if slot == Slot::One { 1 } else { 65535 });
        assert_eq!(install_at(&mut ports, view, data(), 1), Err(Error::Stale));
        ports.grant(view, 2, available, &[]).unwrap();
        let stale = ProfileView { epoch: 6, ..view };
        assert_eq!(install_at(&mut ports, stale, data(), 3), Err(Error::Stale));
        let bad = local(28);
        assert_eq!(
            install_at(
                &mut ports,
                view,
                media(bad.as_bytes(), view.home).unwrap(),
                4
            ),
            Err(Error::InvalidArgs)
        );
        assert!(ports.usable(binding, view.epoch));
        install_at(&mut ports, view, data(), 5).unwrap();
        assert_eq!(
            install_at(&mut ports, view, data(), 6),
            Err(Error::InProgress)
        );
        assert_eq!(
            install_at(&mut ports, view, data(), 150),
            Err(Error::Timeout)
        );
        ports.close(binding, view.epoch).unwrap();
        assert_eq!(
            install_at(&mut ports, view, data(), 151),
            Err(Error::Timeout)
        );
    }
}

#[test]
fn codec_replacement_requires_the_granted_home_on_both_lines() {
    let mut ports = super::super::Routes::default()
        .ports(&super::super::Routes::default(), Slot::One)
        .unwrap();
    let old = local(29);
    let new = local(30);
    let lines = Slot::ALL.map(|slot| {
        sample(Binding {
            slot,
            generation: 7,
        })
    });
    for (view, available) in lines {
        ports.grant(view, 1, available, &[]).unwrap();
    }
    for (view, available) in lines {
        let replacement = ProfileView {
            home: if view.home == "00101" {
                "001001"
            } else {
                "00101"
            },
            ..view
        };
        let mut policy = view;
        policy.policy.ringing += 1;
        let changed = |home| media(new.as_bytes(), home).unwrap();
        let extended = ProfileView {
            until_ns: 240,
            ..view
        };
        for stale in [
            replacement,
            policy,
            ProfileView { ps: 6200, ..view },
            extended,
        ] {
            let codec = changed(stale.home);
            assert_eq!(install_at(&mut ports, stale, codec, 130), Err(Error::Stale));
        }
        assert_eq!(ports.refresh(replacement, 2, available), Err(Error::Stale));
        // A stale codec must not advance the shared clock or occupy the grant.
        let current = media(old.as_bytes(), view.home).unwrap();
        install_at(&mut ports, view, current, 2).unwrap();
        ports.refresh(extended, 2, available).unwrap();
        assert!(!ports.accepts_voice(view));
        assert!(ports.accepts_voice(extended));
        ports.close(view.binding, view.epoch).unwrap();
        let next = ProfileView {
            epoch: view.epoch + 1,
            ..replacement
        };
        ports.grant(next, 2, available, &[]).unwrap();
        assert!(!ports.accepts_voice(view));
        assert!(ports.accepts_voice(next));
        install_at(&mut ports, next, changed(next.home), 2).unwrap();
    }
}
