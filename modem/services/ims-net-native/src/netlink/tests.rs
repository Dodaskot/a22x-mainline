// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::tests::{global, lease, local, owner, route};
use std::cell::Cell;

fn address(address: Ipv6Addr, flags: u32, proto: Option<u8>, pref: u32, valid: u32) -> Vec<u8> {
    let mut msg = vec![
        V6,
        64,
        0,
        if address.is_unicast_link_local() {
            libc::RT_SCOPE_LINK
        } else {
            libc::RT_SCOPE_UNIVERSE
        },
    ];
    msg.extend_from_slice(&owner(1).iface.index.to_ne_bytes());
    attr(&mut msg, libc::IFA_ADDRESS, &address.octets());
    attr(&mut msg, IFA_FLAGS, &flags.to_ne_bytes());
    if let Some(value) = proto {
        attr(&mut msg, IFA_PROTO, &[value]);
    }
    let mut cache = vec![];
    for v in [pref, valid, 1, 1] {
        cache.extend_from_slice(&v.to_ne_bytes())
    }
    attr(&mut msg, libc::IFA_CACHEINFO, &cache);
    msg
}
fn link() -> Vec<u8> {
    address(local(3), libc::IFA_F_PERMANENT, Some(3), u32::MAX, u32::MAX)
}
fn candidate() -> Vec<u8> {
    address(global(1, 3), 0, Some(IFAPROT_KERNEL_RA), 42, 53)
}
fn pick(rows: &[Vec<u8>]) -> Result<Option<Lease>> {
    let mut selection = Selection::default();
    for row in rows {
        selection.inspect(&owner(1), row)?
    }
    Ok(selection.finish())
}

#[test]
fn unique_usable_ra_requires_current_link_iid_and_bounds_preferred_lifetime() {
    assert!(pick(&[link(), candidate()]).unwrap() == Some(lease(1)));
    assert!(pick(&[candidate(), link()]).unwrap() == Some(lease(1)));
    assert!(pick(&[candidate()]).unwrap().is_none());
    assert!(pick(&[link(), candidate(), candidate()]).unwrap().is_none());
    let older = address(global(1, 3), libc::IFA_F_MANAGETEMPADDR, None, 42, 45);
    assert!(pick(&[link(), older]).unwrap() == Some(lease(1)));
    for rejected in [
        address(global(1, 6), 0, Some(IFAPROT_KERNEL_RA), 42, 60),
        address(global(1, 3), 0, Some(1), 42, 60),
        address(global(1, 3), libc::IFA_F_PERMANENT, None, 42, 60),
        address(global(1, 3), 0, None, 42, 60),
        address(global(1, 3), 0, None, 44, 1),
        address(global(1, 3), 0, None, 1, 3),
        address(global(1, 3), 0, None, 0, 0),
        address(local(3), 0, None, 42, 60),
    ] {
        assert!(pick(&[link(), rejected]).unwrap().is_none())
    }
    let mut wrong = candidate();
    wrong[1] = 128;
    assert!(pick(&[link(), wrong]).unwrap().is_none());
    let mut wrong = link();
    wrong[4..8].copy_from_slice(&77_u32.to_ne_bytes());
    assert!(pick(&[wrong, candidate()]).unwrap().is_none());
    let mut wrong = candidate();
    wrong[4..8].copy_from_slice(&77_u32.to_ne_bytes());
    wrong.truncate(9);
    assert!(pick(&[link(), wrong]).unwrap().is_none());
    let mut different = candidate();
    attr(&mut different, libc::IFA_LOCAL, &global(2, 3).octets());
    assert!(pick(&[link(), different]).is_err());
}

#[test]
fn unusable_address_flags_rejected_in_header_and_extended_attributes() {
    for flag in [
        libc::IFA_F_DADFAILED,
        libc::IFA_F_DEPRECATED,
        libc::IFA_F_TEMPORARY,
        libc::IFA_F_TENTATIVE,
        libc::IFA_F_OPTIMISTIC,
    ] {
        let row = address(global(1, 3), flag, Some(IFAPROT_KERNEL_RA), 42, 42);
        assert!(pick(&[link(), row]).unwrap().is_none());
        let mut row = candidate();
        row[2] = flag as u8;
        assert!(pick(&[link(), row]).unwrap().is_none());
        let mut row = link();
        row[2] = flag as u8;
        assert!(pick(&[row, candidate()]).unwrap().is_none());
    }
}

fn classify(row: &[u8]) -> Result<Match> {
    let mut seen = Match::Missing;
    inspect_route(route(), row, &mut seen)?;
    Ok(seen)
}

#[test]
fn mutations_are_only_link_up_or_exclusive_host_routes_with_fixed_source_and_index() {
    let r = route();
    let up = up(r.iface.index);
    assert_eq!(u16n(&up.bytes[4..6]), Ok(libc::RTM_NEWLINK));
    assert_eq!(u32n(&up.bytes[20..24]), Ok(r.iface.index));
    for sub in up.bytes[24..].as_chunks::<4>().0 {
        assert_eq!(u32n(sub), Ok(libc::IFF_UP as u32));
    }
    let query = addresses(r.iface.index);
    assert_eq!(u16n(&query.bytes[4..6]), Ok(libc::RTM_GETADDR));
    assert_eq!(u32n(&query.bytes[20..24]), Ok(r.iface.index));
    let query = routes(r.iface.index, r.peer);
    assert_eq!(u16n(&query.bytes[4..6]), Ok(libc::RTM_GETROUTE));
    assert_eq!(
        u32n(find(&query.bytes[28..], libc::RTA_OIF).unwrap().unwrap()),
        Ok(r.iface.index)
    );
    for duration in [Some(19), None] {
        let req = change(r, duration);
        let kind = if duration.is_some() {
            libc::RTM_NEWROUTE
        } else {
            libc::RTM_DELROUTE
        };
        assert_eq!(u16n(&req.bytes[4..6]), Ok(kind));
        let extra = if duration.is_some() {
            libc::NLM_F_CREATE | libc::NLM_F_EXCL
        } else {
            0
        };
        assert_eq!(
            u16n(&req.bytes[6..8]),
            Ok((libc::NLM_F_REQUEST | libc::NLM_F_ACK | extra) as u16)
        );
        assert_eq!(&req.bytes[16..20], &[V6, 128, 0, 0]);
        let attrs = &req.bytes[28..];
        assert!(
            find(attrs, libc::RTA_DST)
                .unwrap()
                .map(ip)
                .unwrap()
                .unwrap()
                == r.peer
        );
        assert!(
            find(attrs, libc::RTA_PREFSRC)
                .unwrap()
                .map(ip)
                .unwrap()
                .unwrap()
                == r.source.address
        );
        assert_eq!(
            u32n(find(attrs, libc::RTA_OIF).unwrap().unwrap()),
            Ok(r.iface.index)
        );
        assert_eq!(
            find(attrs, libc::RTA_EXPIRES)
                .unwrap()
                .map(u32n)
                .transpose()
                .unwrap(),
            duration
        );
        assert!(find(attrs, libc::RTA_GATEWAY).unwrap().is_none());
    }
}

/// 23.12.: two cards of one network got the same proxy. The kernel refused
/// the second route for one destination and metric, and SIM2 had no IMS.
#[test]
fn two_interfaces_have_their_own_route_to_the_same_proxy() {
    for peer in [route().peer, "::ffff:198.51.100.1".parse().unwrap()] {
        let first = Route { peer, ..route() };
        let mut second = first;
        second.iface.index += 1;
        let priority = |r| {
            let request = change(r, Some(3600));
            let row = &request.bytes[HEADER + 12..];
            u32n(find(row, libc::RTA_PRIORITY).unwrap().unwrap()).unwrap()
        };
        assert_ne!(priority(first), priority(second));
        // Neither takes the entry of the other one for its own.
        let row = change(first, Some(42)).bytes[HEADER..].to_vec();
        let mut seen = Match::Missing;
        inspect_route(second, &row, &mut seen).unwrap();
        assert_eq!(seen, Match::Missing);
    }
}

#[test]
fn renewal_replaces_only_an_existing_entry_with_a_new_lifetime() {
    let r = route();
    let req = refresh(r, 3600);
    assert_eq!(u16n(&req.bytes[4..6]), Ok(libc::RTM_NEWROUTE));
    // Replace, never create: a lapsed entry is not brought back this way.
    assert_eq!(
        u16n(&req.bytes[6..8]),
        Ok((libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_REPLACE) as u16)
    );
    // The same entry as the one created, apart from the flags.
    let created = change(r, Some(3600));
    assert_eq!(req.bytes[..6], created.bytes[..6]);
    assert_eq!(req.bytes[8..], created.bytes[8..]);
    assert_eq!(
        classify(&req.bytes[HEADER..]),
        Ok(Match::Exact(crate::MAX_ROUTE_SECONDS))
    );
    // The remaining lifetime is read back in whole seconds, rounded up.
    for (ticks, seconds) in [(1, 1), (100, 1), (101, 2), (180_000, 1800)] {
        let mut info = [0; 32];
        info[8..12].copy_from_slice(&(ticks as u32).to_ne_bytes());
        let mut row = change(r, None).bytes[HEADER..].to_vec();
        attr(&mut row, libc::RTA_CACHEINFO, &info);
        assert_eq!(classify(&row), Ok(Match::Exact(seconds)));
    }
}

#[test]
fn readback_distinguishes_exclusive_route_from_foreign_permanent_or_expired_entries() {
    let r = route();
    let row = change(r, Some(42)).bytes[HEADER..].to_vec();
    assert_eq!(classify(&row), Ok(Match::Exact(42)));
    let mut twice = Match::Exact(42);
    inspect_route(r, &row, &mut twice).unwrap();
    assert_eq!(twice, Match::Foreign);
    let mut wrong = row.clone();
    wrong[1] = 0;
    assert_eq!(classify(&wrong), Ok(Match::Missing));
    let mut wrong = r;
    wrong.iface.index += 1;
    assert_eq!(
        classify(&change(wrong, Some(42)).bytes[HEADER..]),
        Ok(Match::Missing)
    );
    let mut wrong = r;
    wrong.source = lease(2).source;
    assert_eq!(
        classify(&change(wrong, Some(42)).bytes[HEADER..]),
        Ok(Match::Foreign)
    );
    // The same entry after its source address went away, and one like it
    // which differs in anything else.
    let without = |row: &[u8]| {
        let mut out = row[..12].to_vec();
        let mut rest = &row[12..];
        while !rest.is_empty() {
            let len = usize::from(u16n(&rest[..2]).unwrap());
            let kind = u16n(&rest[2..4]).unwrap();
            if kind != RTA_PREFSRC {
                attr(&mut out, kind, &rest[4..len]);
            }
            rest = &rest[len.next_multiple_of(4)..];
        }
        out
    };
    let orphan = without(&row);
    assert_eq!(classify(&orphan), Ok(Match::Orphan));
    assert_eq!(
        classify(&without(&change(r, None).bytes[HEADER..])),
        Ok(Match::Foreign)
    );
    for offset in [2, 3, 5, 6, 7, 8] {
        for row in [&row, &orphan] {
            let mut wrong = row.clone();
            wrong[offset] ^= 1;
            assert_eq!(classify(&wrong), Ok(Match::Foreign));
        }
    }
    for kind in [
        libc::RTA_GATEWAY,
        libc::RTA_VIA,
        libc::RTA_ENCAP,
        libc::RTA_MULTIPATH,
        libc::RTA_METRICS,
        31,
    ] {
        let mut wrong = row.clone();
        attr(&mut wrong, kind, &[0; 16]);
        assert_eq!(classify(&wrong), Ok(Match::Foreign));
    }
    for life in [
        None,
        Some(0),
        Some(crate::MAX_ROUTE_SECONDS + 1),
        Some(u32::MAX),
    ] {
        assert_eq!(
            classify(&change(r, life).bytes[HEADER..]),
            Ok(Match::Foreign)
        );
    }
    for ticks in [
        0_u32,
        1,
        100,
        crate::MAX_ROUTE_SECONDS * 100,
        crate::MAX_ROUTE_SECONDS * 100 + 1,
        u32::MAX,
    ] {
        let mut info = [0; 32];
        info[8..12].copy_from_slice(&ticks.to_ne_bytes());
        let mut row = change(r, None).bytes[HEADER..].to_vec();
        attr(&mut row, libc::RTA_CACHEINFO, &info);
        attr(&mut row, libc::RTA_PREF, &[0]);
        let valid = (1..=crate::MAX_ROUTE_SECONDS * 100).contains(&ticks);
        assert_eq!(
            classify(&row),
            Ok(if valid {
                Match::Exact(ticks.div_ceil(100))
            } else {
                Match::Foreign
            })
        );
    }
}

#[test]
fn truncated_and_duplicate_attributes_are_never_proof() {
    let row = candidate();
    for n in 0..row.len() {
        let result = pick(&[link(), row[..n].to_vec()]);
        assert!(!matches!(result, Ok(Some(_))));
    }
    let mut row = change(route(), Some(42)).bytes[HEADER..].to_vec();
    for n in 0..row.len() {
        assert!(!matches!(classify(&row[..n]), Ok(Match::Exact(_))))
    }
    attr(&mut row, libc::RTA_OIF, &route().iface.index.to_ne_bytes());
    assert!(classify(&row).is_err());
    for bytes in [
        vec![0],
        vec![0; 4],
        vec![1, 0, 0, 0],
        vec![5, 0, 0, 0, 0],
        vec![8, 0, 0, 0],
    ] {
        assert!(find(&bytes, 1).is_err());
    }
}

fn response(kind: i32, flags: i32, body: &[u8]) -> Vec<u8> {
    let mut msg = request(kind as u16, flags, body, Expect::Ack).bytes;
    msg[6..8].copy_from_slice(&(flags as u16).to_ne_bytes());
    msg[12..16].copy_from_slice(&17_u32.to_ne_bytes());
    msg
}

#[test]
fn only_corresponding_ack_and_complete_kernel_dump_are_accepted() {
    let r = change(route(), Some(42));
    let mut echoed = vec![0; 4];
    echoed.extend_from_slice(&r.bytes[..HEADER]);
    let ack = response(libc::NLMSG_ERROR, 0, &echoed);
    assert_eq!(r.consume(&ack, 17, |_| panic!()), Ok(true));
    for i in [0, 4, 8, 12, 16, 20, 24, 28, 32] {
        let mut wrong = ack.clone();
        wrong[i] ^= 1;
        assert!(r.consume(&wrong, 17, |_| panic!()).is_err());
    }
    for n in 0..ack.len() {
        assert!(r.consume(&ack[..n], 17, |_| panic!()).is_err())
    }
    let q = addresses(route().iface.index);
    assert!(q.consume(&ack, 17, |_| panic!()).is_err());
    let multi = libc::NLM_F_MULTI;
    let mut rows = response(i32::from(libc::RTM_NEWADDR), multi, &candidate());
    let done = response(libc::NLMSG_DONE, multi, &[0; 4]);
    assert!(r.consume(&done, 17, |_| panic!()).is_err());
    assert_eq!(q.consume(&rows, 17, |_| Ok(())), Ok(false));
    rows.extend_from_slice(&done);
    let count = Cell::new(0);
    assert_eq!(
        q.consume(&rows, 17, |_| {
            count.set(count.get() + 1);
            Ok(())
        }),
        Ok(true)
    );
    assert_eq!(count.get(), 1);
    let interrupted = response(libc::NLMSG_DONE, multi | libc::NLM_F_DUMP_INTR, &[0; 4]);
    assert!(q.consume(&interrupted, 17, |_| panic!()).is_err());
    let error = response(libc::NLMSG_DONE, multi, &[1; 4]);
    assert!(q.consume(&error, 17, |_| panic!()).is_err());
    assert!(q.consume(&rows, 17, |_| Err(Fault::Stale)).is_err());
    rows.extend_from_slice(&done);
    assert!(q.consume(&rows, 17, |_| Ok(())).is_err());
}

#[test]
fn cid3_cleanup_has_only_the_old_exact_address_and_primary_interface() {
    let source = lease(1).source;
    let req = retire(owner(1).iface.index, source);
    assert_eq!(req.bytes.len(), HEADER + 8 + 20);
    assert_eq!(u16n(&req.bytes[4..6]), Ok(libc::RTM_DELADDR));
    assert_eq!(
        u16n(&req.bytes[6..8]),
        Ok((libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16)
    );
    let body = &req.bytes[HEADER..];
    assert_eq!(body[..4], [V6, 64, 0, libc::RT_SCOPE_UNIVERSE]);
    assert_eq!(u32n(&body[4..8]), Ok(owner(1).iface.index));
    let raw = find(&body[8..], libc::IFA_ADDRESS).unwrap().unwrap();
    assert!(ip(raw).unwrap() == source.address);
}
