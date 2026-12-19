mod common;
use a22x_profile_policy::*;
use common::*;

fn ctx() -> Context<'static> {
    Context {
        device: POLICY.device,
        home: POLICY.home,
        roaming: Some(false),
        ..Default::default()
    }
}

fn row(path: &'static str, profile: Profile<'static>) -> Row<'static> {
    Row { path, profile }
}

#[test]
fn operator_wins_without_relying_on_order() {
    let mut rows = [row("r", reserved()), row("o", operator())];
    for _ in 0..2 {
        let c = accepted(&rows, POLICY).unwrap();
        assert_eq!((c.kind, c.path, c.home_only), (Kind::Operator, "o", false));
        rows.reverse();
    }
}

#[test]
fn losing_row_can_veto_acceptance_even_when_it_cannot_rank() {
    for case in 0..4 {
        let mut loser = operator();
        loser.connection.priority = -1;
        match case {
            0 => loser.gsm.sim_id = "0000000000",
            1 => loser.gsm.initial_eps_bearer_configure = true,
            2 => loser.gsm.has_initial_apn = true,
            _ => loser.gsm.network_id = "00102",
        }
        let mut rows = [row("a", operator()), row("b", loser)];
        assert_eq!(prefer(&rows, ctx()).unwrap().path, "a");
        assert!(accepted(&rows, POLICY).is_none());
        rows[1].profile.gsm.device_id = "elsewhere";
        assert!(accepted(&rows, POLICY).is_some());
    }
}

#[test]
fn no_fallback_on_disabled_or_manual_winner() {
    let mut rows = [row("a", operator()), row("r", reserved())];
    for case in 0..10 {
        let mut v = operator();
        match case {
            0 => v.connection.autoconnect = Some(false),
            1 => v.gsm.has_username = true,
            2 => v.gsm.has_password = true,
            3 => v.gsm.has_number = true,
            4 => v.gsm.apn = Apn::classify(Some("")),
            5 => v.gsm.apn = Apn::classify(Some("fixture")),
            6 => v.ipv4.method = "manual",
            7 => v.ipv6.method = "",
            8 => v.ipv4.method = "disabled",
            _ => {
                v.gsm.apn = Apn::Other;
                v.gsm.auto_config = false
            }
        }
        rows[0].profile = v;
        assert_eq!(prefer(&rows, ctx()).unwrap().kind, Kind::Operator);
        assert!(accepted(&rows, POLICY).is_none());
    }
}

#[test]
fn marked_profiles_require_explicitly_disabled_autoconnect() {
    let mut v = reserved();
    assert!(marked(&v) && auto(&v, POLICY.device));
    assert_eq!(accepted(&[row("r", v)], POLICY).unwrap().kind, Kind::Auto);
    v.gsm.has_password = true;
    assert!(auto(&v, POLICY.device));
    assert!(accepted(&[row("r", v)], POLICY).is_none());
    v.connection.autoconnect = None;
    assert_eq!(
        prefer(&[row("r", v), row("o", operator())], ctx()).err(),
        Some(Reject::Malformed)
    );
    assert_eq!(
        prefer(&[row("r", reserved()), row("b", reserved())], ctx()).err(),
        Some(Reject::Duplicate)
    );
    v.marker = Some("unknown");
    assert!(!marked(&v));
    assert_eq!(prefer(&[row("r", v)], ctx()).err(), Some(Reject::None));
}

#[test]
fn ranked_order_breaks_ties_only_by_profile_or_active_handle() {
    let mut a = operator();
    a.connection.priority = i32::MAX;
    let mut b = operator();
    b.gsm.device_id = POLICY.device;
    b.connection.priority = i32::MIN;
    let mut c = operator();
    c.gsm.sim_id = "0000000000";
    c.gsm.sim_operator_id = "";
    let base = [row("a", a), row("b", b), row("c", c), row("d", a)];
    assert_eq!(prefer(&base, ctx()).unwrap().path, "b");
    let card = Context {
        sim: c.gsm.sim_id,
        ..ctx()
    };
    assert_eq!(prefer(&base, card).unwrap().kind, Kind::Sim);
    let tie = [base[0], base[3]];
    assert_eq!(prefer(&tie, ctx()).err(), Some(Reject::Ambiguous));
    let active = Context {
        active: Some("d"),
        ..ctx()
    };
    assert_eq!(prefer(&tie, active).unwrap().kind, Kind::Active);
    assert_eq!(
        prefer(&base[..3], active).err(),
        Some(Reject::UnmatchedActive)
    );
    assert_eq!(
        prefer(&[base[0], base[0]], ctx()).err(),
        Some(Reject::Invalid)
    );
}

#[test]
fn unbound_port_network_apn_or_role_cannot_substitute_for_card_identity() {
    let mut v = operator();
    v.gsm.sim_operator_id = "";
    v.gsm.network_id = "00101";
    v.gsm.apn = Apn::Other;
    v.connection.interface_name = "port";
    let c = Context {
        port: "port",
        network: "00101",
        ..ctx()
    };
    assert_eq!(prefer(&[row("p", v)], c).err(), Some(Reject::None));
    v.gsm.sim_operator_id = c.home;
    assert!(prefer(&[row("p", v)], c).is_ok());
    for name in ["ImS.example", "Sos", "mms.mobile", "xcAP", "EMERGENCY"] {
        v.gsm.apn = Apn::classify(Some(name));
        assert!(prefer(&[row("p", v)], c).is_err());
    }
    v.gsm.apn = Apn::classify(Some("ims2"));
    assert!(prefer(&[row("p", v)], c).is_ok());
    v.role = Some("");
    assert!(prefer(&[row("p", v)], c).is_err());
}

#[test]
fn known_home_required_even_for_active_home_only() {
    let mut v = operator();
    v.gsm.home_only = true;
    for roaming in [None, Some(true)] {
        let c = Context {
            active: Some("a"),
            roaming,
            ..ctx()
        };
        assert_eq!(prefer(&[row("a", v)], c).err(), Some(Reject::HomeOnly));
    }
    assert!(accepted(&[row("a", v)], POLICY).unwrap().home_only);
    assert!(accepted(
        &[row("a", v)],
        DevicePolicy {
            roaming: true,
            ..POLICY
        }
    )
    .is_none());
}

#[test]
fn invalid_inputs_fail_closed() {
    let rows = [row("a", operator())];
    for c in [
        Context {
            device: "",
            ..ctx()
        },
        Context {
            home: "１２３４５",
            ..ctx()
        },
        Context {
            network: "0010",
            ..ctx()
        },
        Context {
            sim: "000000000",
            ..ctx()
        },
        Context {
            sim: "0000000000000000000000000",
            ..ctx()
        },
    ] {
        assert_eq!(prefer(&rows, c).err(), Some(Reject::Invalid));
    }
    assert!(accepted(&[], POLICY).is_none());
    assert!(accepted(&rows, DevicePolicy { home: "", ..POLICY }).is_none());
    assert!(accepted(&[rows[0]; 129], POLICY).is_none());
}
