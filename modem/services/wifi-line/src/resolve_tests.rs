// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use std::time::Duration;

const NAME: &str = "epdg.epc.mnc001.mcc001.pub.3gppnetwork.org";

fn record(owner: &[u8], kind: u16, value: &[u8]) -> Vec<u8> {
    let mut out = owner.to_vec();
    out.extend(kind.to_be_bytes());
    out.extend([0, 1, 0, 0, 0, 60]);
    out.extend((value.len() as u16).to_be_bytes());
    out.extend(value);
    out
}

/// flags is the fourth octet with the result code.
fn reply(query: &[u8], flags: u8, records: &[Vec<u8>]) -> Vec<u8> {
    let end = read_name(query, 12).unwrap().1 + 4;
    let mut out = query[..end].to_vec();
    out[2..12].copy_from_slice(&[0x81, 0x80 | flags, 0, 1, 0, records.len() as u8, 0, 0, 0, 0]);
    out.extend(records.concat());
    out
}

const OWN: &[u8] = &[0xc0, 12];

#[test]
fn only_an_answer_to_this_question_counts() {
    let q = query(NAME, A).unwrap();
    let four = [198, 51, 100, 7];
    let good = record(OWN, A, &four);
    let ips = |data: &[u8]| match answer(data, &q, A) {
        Answer::Some(all) => Some(all),
        _ => None,
    };
    let expected = Some(vec![IpAddr::from(four)]);
    assert_eq!(ips(&reply(&q, 0, std::slice::from_ref(&good))), expected);
    // An alias of this name, and an address of somebody else.
    let alias = labels("gw.example.org").unwrap();
    let chain = [
        record(&labels("other.example.org").unwrap(), A, &[203, 0, 113, 1]),
        record(OWN, CNAME, &alias),
        record(&alias, A, &four),
        record(&alias, A, &four),
    ];
    assert_eq!(ips(&reply(&q, 0, &chain)), expected);
    // Captive or split answers never lead into the local network.
    for local in [[192, 168, 0, 1], [10, 0, 0, 1], [127, 0, 0, 1], [0; 4]] {
        assert_eq!(ips(&reply(&q, 0, &[record(OWN, A, &local)])), None);
    }
    // Another ID, name, kind, a query, and every damaged length.
    let whole = reply(&q, 0, std::slice::from_ref(&good));
    let other = query("epdg.epc.mnc002.mcc001.pub.3gppnetwork.org", A).unwrap();
    for bad in [
        [&[!q[0]], &whole[1..]].concat(),
        reply(
            &[&q[..2], &other[2..]].concat(),
            0,
            std::slice::from_ref(&good),
        ),
        q.clone(),
    ] {
        assert!(matches!(answer(&bad, &q, A), Answer::Foreign));
    }
    for size in 0..whole.len() {
        assert_eq!(ips(&whole[..size]), None);
    }
    // A name which points to itself.
    let mut endless = whole.clone();
    endless[12..14].copy_from_slice(&[0xc0, 12]);
    assert!(matches!(answer(&endless, &q, A), Answer::Foreign));
    assert!(matches!(answer(&reply(&q, 3, &[]), &q, A), Answer::None));
    assert!(matches!(answer(&reply(&q, 2, &[]), &q, A), Answer::Useless));
}

#[test]
fn a_name_is_only_host_letters() {
    for bad in ["", ".", "a..b", "a b", "a/b", "é.org", &"a".repeat(64)] {
        assert!(labels(bad).is_none(), "{bad}");
    }
    assert!(labels(&["abc"; 80].join(".")).is_none());
}

/// Servers on the loopback interface, each with a fixed behavior.
struct Bench {
    servers: Vec<UdpSocket>,
    lookup: Lookup,
    now: u64,
    asked: Vec<(usize, u16)>,
}

impl Bench {
    fn new(count: usize) -> Self {
        let port = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let ips: Vec<IpAddr> = (1..=count as u8).map(|n| [127, 0, 0, n].into()).collect();
        let servers = ips
            .iter()
            .map(|ip| {
                let s = UdpSocket::bind((*ip, port)).unwrap();
                s.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
                s
            })
            .collect();
        let index = crate::uplink::index("lo").unwrap();
        Self {
            servers,
            lookup: Lookup::to(NAME, &ips, index, 1, port),
            now: 1,
            asked: Vec::new(),
        }
    }

    fn run(
        &mut self,
        serve: impl Fn(usize, u16, &[u8]) -> Option<Vec<u8>>,
    ) -> Result<Vec<IpAddr>, Failure> {
        loop {
            if let Some(done) = self.lookup.poll(self.now) {
                return done;
            }
            let mut quiet = true;
            for (i, s) in self.servers.iter().enumerate() {
                let mut data = [0; 600];
                if let Ok((size, from)) = s.recv_from(&mut data) {
                    let end = read_name(&data, 12).unwrap().1;
                    let kind = u16::from_be_bytes([data[end], data[end + 1]]);
                    self.asked.push((i, kind));
                    if let Some(out) = serve(i, kind, &data[..size]) {
                        s.send_to(&out, from).unwrap();
                        quiet = false;
                    }
                }
            }
            if quiet {
                self.now = self.lookup.deadline_ns();
            }
        }
    }
}

#[test]
fn every_server_of_the_uplink_gets_its_chance() {
    let four = [198, 51, 100, 7];
    let good = |q: &[u8]| Some(reply(q, 0, &[record(OWN, A, &four)]));
    let mut b = Bench::new(1);
    assert_eq!(b.run(|_, _, q| good(q)), Ok(vec![four.into()]));
    assert_eq!(b.asked, [(0, A)]);
    // The first is silent, the second cannot, the third knows it.
    let mut b = Bench::new(3);
    let got = b.run(|i, _, q| match i {
        0 => None,
        1 => Some(reply(q, 2, &[])),
        _ => good(q),
    });
    assert_eq!((got, b.now), (Ok(vec![four.into()]), 1 + TRY_NS));
    // Only IPv6.
    let six = "2001:db8::7".parse::<std::net::Ipv6Addr>().unwrap();
    let mut b = Bench::new(1);
    let got = b.run(|_, kind, q| {
        let all = [record(OWN, AAAA, &six.octets())];
        Some(reply(q, 0, if kind == AAAA { &all } else { &[] }))
    });
    assert_eq!(
        (got, &b.asked[..]),
        (Ok(vec![six.into()]), &[(0, A), (0, AAAA)][..])
    );
}

#[test]
fn every_lookup_ends_in_bounded_time() {
    let mut b = Bench::new(3);
    assert_eq!(b.run(|_, _, _| None), Err(Failure::Silent));
    assert_eq!((b.asked.len(), b.now), (6, 1 + 6 * TRY_NS));
    let mut b = Bench::new(1);
    let none = b.run(|_, _, q| Some(reply(q, 3, &[])));
    assert_eq!(none, Err(Failure::NoName));
    let mut b = Bench::new(1);
    b.servers.clear();
    assert_eq!(b.run(|_, _, _| None), Err(Failure::Silent));
    let index = crate::uplink::index("lo").unwrap();
    let mut none = Lookup::new(NAME, &[], index, 1);
    assert_eq!(none.poll(1), Some(Err(Failure::NoServer)));
}

#[test]
fn another_interface_is_never_used() {
    // The server is reachable, but not over this index.
    let mut b = Bench::new(1);
    b.lookup.index = NonZeroU32::new(0x7fff_0000).unwrap();
    assert!(b.run(|_, _, _| panic!("asked")).is_err());
    assert!(b.asked.is_empty());
}
