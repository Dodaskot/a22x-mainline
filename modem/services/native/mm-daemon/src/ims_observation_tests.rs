use super::*;
use a22x_ims_line_native::{Snapshot, Status};

const ALIAS: &[u8] = b"fe80::2 2001:db8:0:1::6 2001:db8:0:1::a\n";
const LOCAL: &str = "fe800000000000000000000000000002 02 40 20 80 a22x2\n";

fn secondary() -> (Binding, ImsSample) {
    let sample = Snapshot::parse(b"version=2 run_ns=100 channel=195 boundary=1 card_event=3 cs_event=4 ps_event=5 epoch=1 events=6 status=READY cs=2 ps=6 cs_act=33 ps_act=33\n").unwrap();
    let owner = Binding {
        slot: Slot::Two,
        generation: 7,
    };
    (
        owner,
        ImsSample {
            radio: Radio::Secondary {
                card: sample.key(),
                sample,
            },
            generation: Some(Generation {
                run_ns: 100,
                epoch: 1,
                card_event: 3,
            }),
            ready: true,
            ps: Some(6),
            act: Some(33),
        },
    )
}

impl Sample {
    /// Matched synthetic ifindex, link-local address and global interface
    /// identifier through the production Link and packet readers.
    pub(in crate::service::ims_live) fn fixture(owner: Binding, peer: u16, backup: u16) -> Self {
        let raw = match owner.slot {
            Slot::One => ImsSample {
                radio: Radio::PrimaryRaw {
                    card: Status::Ready,
                    registered: 8,
                    act: 33,
                },
                generation: None,
                ready: true,
                ps: Some(2),
                act: Some(33),
            },
            Slot::Two => secondary().1,
        };
        let name = match owner.slot {
            Slot::One => "a22x1",
            Slot::Two => "a22x2",
        };
        let rows = format!(
            "fe800000000000000000000000000001 02 40 20 80 {name}\n\
             20010db8000000000000000000000001 02 40 00 00 {name}\n"
        );
        let backup = if backup == 0 {
            "::".to_owned()
        } else {
            format!("2001:db8::{backup:x}")
        };
        let alias = format!("fe80::1 2001:db8::{peer:x} {backup}\n");
        let link = Link::fixture(owner.slot, b"2\n", alias.as_bytes(), rows.as_bytes()).unwrap();
        assert!(link.session().is_some());
        Self {
            packet: Packet::from_sample(owner, &raw).unwrap(),
            radio: raw.radio,
            link: Some(link),
        }
    }
}

fn observe(address: Option<u16>) -> Observation {
    let (b, raw) = secondary();
    let mut rows = LOCAL.to_owned();
    if let Some(prefix) = address {
        rows.push_str(&format!(
            "20010db80000{prefix:04x}0000000000000002 02 40 00 00 a22x2\n"
        ));
    }
    let link = Link::fixture(Slot::Two, b"2\n", ALIAS, rows.as_bytes()).unwrap();
    assert_eq!(link.session().is_some(), address.is_some());
    Packet::from_sample(b, &raw)
        .unwrap()
        .secondary(Some(link))
        .unwrap()
}

#[test]
fn committed_cid6_close_beats_both_address_and_old_witness() {
    let b = secondary().0;
    let mut sample = Sample::fixture(b, 5, 6);
    sample.packet.cid6 = Some(cid6::State::Configured {
        configs: 1,
        losses: 0,
    });
    let live = sample.witness();
    assert!(live.unchanged_for_idle(&sample));
    assert!(!sample.ended(Some(0)));
    assert!(sample.connected());

    sample.packet.cid6 = Some(cid6::State::Closed { configs: 1 });
    assert!(sample.ready());
    assert!(sample.closed() && !sample.connected());
    assert!(!live.unchanged_for_idle(&sample));
    assert!(sample.ended(Some(0)));
    let after = sample.interface().unwrap();
    assert!(after.link.is_none());
    assert_eq!(after.closed, Some(1));

    // Even an identical alias and a prompt new configuration cannot
    // transfer SIP registration to the next packet session.
    sample.packet.cid6 = Some(cid6::State::Configured {
        configs: 2,
        losses: 1,
    });
    assert!(sample.ended(Some(0)));
    assert!(!sample.ended(Some(1)));
    assert!(!live.unchanged_for_idle(&sample));
    assert!(sample.connected());
    let new = sample.interface().unwrap();
    for action in [Action::Define, Action::Activate, Action::Configure] {
        assert!(!sample.follows_release(&after, &new, false, action));
        assert_eq!(
            sample.follows_release(&after, &new, true, action),
            action == Action::Activate
        );
    }
    sample.packet.cid6 = Some(cid6::State::Configured {
        configs: 3,
        losses: 1,
    });
    assert!(!sample.follows_release(&after, &new, true, Action::Activate));
    sample.packet.cid6 = None;
    assert!(!sample.follows_release(&after, &new, true, Action::Activate));
}

#[test]
fn secondary_witness_cannot_mix_events_or_registration_samples() {
    let (b, mut raw) = secondary();
    assert!(Packet::from_sample(b, &raw).is_ok());
    assert!(Packet::from_sample(
        Binding {
            slot: Slot::One,
            ..b
        },
        &raw
    )
    .is_err());
    let original = raw.generation.unwrap();
    for generation in [
        None,
        Some(Generation {
            run_ns: 101,
            ..original
        }),
        Some(Generation {
            epoch: 2,
            ..original
        }),
        Some(Generation {
            card_event: 5,
            ..original
        }),
    ] {
        raw.generation = generation;
        assert!(Packet::from_sample(b, &raw).is_err());
    }
    raw.generation = Some(original);
    for (act, ps) in [(None, None), (Some(33), Some(2)), (Some(3), Some(6))] {
        raw.act = act;
        raw.ps = ps;
        assert!(Packet::from_sample(b, &raw).is_err());
    }
}

#[test]
fn raw_primary_requires_consistent_radio_and_never_owns_an_ims2_helper() {
    let b = Binding {
        slot: Slot::One,
        generation: 1,
    };
    let mut raw = ImsSample {
        radio: Radio::PrimaryRaw {
            card: Status::Ready,
            registered: 12,
            act: 33,
        },
        generation: None,
        ready: true,
        ps: None,
        act: Some(33),
    };
    let packet = Packet::from_sample(b, &raw).unwrap();
    assert!(packet.secondary(None).is_none());
    assert_eq!(packet.primary_mask, Some(12));
    raw.act = Some(3);
    assert!(Packet::from_sample(b, &raw).is_err());
    raw.act = Some(33);
    raw.radio = Radio::PrimaryRaw {
        card: Status::Ready,
        registered: 13,
        act: 33,
    };
    assert!(Packet::from_sample(b, &raw).is_err());
}

#[test]
fn only_activated_pdn_may_acquire_a_link_and_only_on_finish() {
    let mut missing = observe(None);
    missing.link = None;
    let alias = observe(None);
    for action in [Action::Define, Action::Activate] {
        assert!(interface_allowed(&missing, &missing, false, action));
        assert!(!interface_allowed(&missing, &alias, false, action));
        assert!(!interface_allowed(&alias, &alias, false, action));
        assert_eq!(
            interface_allowed(&missing, &alias, true, action),
            action == Action::Activate
        );
        let mut changed = missing.clone();
        changed.ps = 2;
        assert!(!interface_allowed(&missing, &changed, true, action));
        changed = missing.clone();
        changed.generation.card_event += 1;
        assert!(!interface_allowed(&missing, &changed, true, action));
    }
}

#[test]
fn only_configuration_completion_can_gain_an_address_for_the_same_interface() {
    let before = observe(None);
    let after = observe(Some(2));
    assert!(same_interface(&before, &before, false));
    assert!(!same_interface(&before, &after, false));
    assert!(same_interface(&before, &after, true));
    assert!(same_interface(&after, &after, true));
    assert!(!same_interface(&after, &before, true));
    assert!(!same_interface(&after, &observe(Some(3)), true));
    // The advisory route proof changes none of these comparisons: neither
    // its appearance nor its absence may move or refuse a step.
    let mut routed = after.clone();
    routed.link = routed.link.map(Link::with_routes);
    for finishing in [false, true] {
        assert!(same_interface(&after, &routed, finishing));
        assert!(same_interface(&routed, &after, finishing));
    }
    assert!(same_interface(&before, &routed, true));
    let mut other = observe(Some(3));
    other.link = other.link.map(Link::with_routes);
    assert!(!same_interface(&after, &other, true));
    for n in 0..10 {
        let mut changed = after.clone();
        match n {
            0 => changed.binding.slot = Slot::One,
            1 => changed.binding.generation += 1,
            2 => changed.generation.card_event += 1,
            3 => changed.generation.run_ns += 1,
            4 => changed.generation.epoch += 1,
            5 => changed.link = None,
            6 => changed.ps = 2,
            7 => changed.ps_act = 3,
            8 => changed.sim_ready = false,
            _ => {
                changed.link = Some(
                    Link::fixture(
                        Slot::Two,
                        b"2\n",
                        b"fe80::2 2001:db8::4 ::\n",
                        LOCAL.as_bytes(),
                    )
                    .unwrap(),
                )
            }
        }
        assert!(!same_interface(&before, &changed, true));
        assert!(!same_interface(&after, &changed, false));
    }
}

#[test]
fn an_unchanged_modem_marker_alone_cannot_cover_a_changed_ims_network() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        let observed = || Sample::fixture(owner, 2, 0);
        let before = observed().witness();
        assert!(before.unchanged_for_idle(&observed()));
        assert!(!before.unchanged_for_idle(&Sample::fixture(owner, 3, 0)));
        assert!(!before.unchanged_for_idle(&Sample::fixture(owner, 2, 3)));
        for case in 0..5 {
            let mut fresh = observed();
            match case {
                0 => fresh.link = None,
                1 => fresh.packet.ready = false,
                2 => fresh.packet.owner.generation += 1,
                3 => fresh.packet.act = None,
                _ => fresh.packet.code = None,
            }
            assert!(!before.unchanged_for_idle(&fresh));
        }
    }
}

#[test]
fn ps1_lte_veto_also_reaches_the_volte_and_ussi_inputs() {
    use a22x_ussd_service::{Availability, Mode};
    let owner = Binding {
        slot: Slot::One,
        generation: 1,
    };
    for (registered, act, ps, admit) in [
        (4, 33, Some(2), false), // PS33 with a later CS36. Legacy veto retained.
        (4, 33, Some(0), false),
        (0, 33, Some(1), false),
        (8, 36, Some(2), false),
        (12, 36, Some(6), false),
        (12, 33, Some(2), true),
        (8, 33, Some(6), true),
        (12, 33, None, true), // Existing mixed-report module.
    ] {
        let raw = ImsSample {
            radio: Radio::PrimaryRaw {
                card: Status::Ready,
                registered,
                act,
            },
            generation: None,
            ready: true,
            ps,
            act: Some(act),
        };
        let observed = Sample {
            packet: Packet::from_sample(owner, &raw).unwrap(),
            radio: raw.radio,
            link: None,
        };
        // The confirmation retains the observed ACT even when admission was vetoed.
        assert_eq!(observed.packet.act, Some(act));
        let radio = observed.act().map(|n| (observed.owner(), n));
        assert_eq!(radio == Some((owner, 33)), admit);
        let availability = Availability {
            registered: true,
            worker_available: true,
            in_call: false,
            connected: true,
            switching: false,
            act: observed.act(),
        };
        for mode in [Mode::Online, Mode::Exempt] {
            assert_eq!(availability.usable(mode), admit);
        }
    }
    let peer = Sample::fixture(secondary().0, 5, 6);
    assert_eq!(peer.act(), Some(33));
}
