//! python.tsv holds the output of the original ims.py functions of both
//! SIMs for synthetic input (test network 001/01, documentation addresses).
use crate::{
    agreement::Client,
    digest::{Challenge, Digest},
    esp::{udp, Esp, Integrity, Window, TCP, UDP},
    identity::{aka, imsi, Answer},
    request::{Identity, Leg, Line, Verify},
    sip,
};

const VECTORS: &str = include_str!("python.tsv");
const LOCAL: &str = "2001:db8:1::1:2";
const PEER: &str = "2001:db8:2::5060";
const BACKUP: &str = "2001:db8:2::2";

fn rows(kind: &str) -> impl Iterator<Item = Vec<&'static str>> + '_ {
    let rows: Vec<_> = VECTORS
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|r| r[0] == kind)
        .collect();
    assert!(rows.len() >= 2, "{kind}");
    rows.into_iter()
}

fn bytes(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn esp_packets_are_identical() {
    for r in rows("esp") {
        let [ik, spi, count, from, to, payload, packet] = r[2..] else {
            panic!()
        };
        let mut esp = Esp::new(
            Integrity::Sha1,
            bytes(ik).first_chunk().unwrap(),
            [1, spi.parse().unwrap()],
        );
        let spi = spi.parse().unwrap();
        for _ in 1..count.parse().unwrap() {
            esp.seal(spi, UDP, b"").unwrap();
        }
        let inner = udp(
            LOCAL.parse().unwrap(),
            PEER.parse().unwrap(),
            (from.parse().unwrap(), to.parse().unwrap()),
            &bytes(payload),
        )
        .unwrap();
        assert_eq!(esp.seal(spi, UDP, &inner).unwrap(), bytes(packet));
        // The same packet is also accepted in the other direction.
        assert!(esp.open(&bytes(packet), |_, _| false).is_some());
    }
    for r in rows("tcp") {
        let mut esp = Esp::new(
            Integrity::Sha1,
            bytes(r[2]).first_chunk().unwrap(),
            [300, 301],
        );
        assert_eq!(esp.seal(9, TCP, &bytes(r[5])).unwrap(), bytes(r[6]));
    }
}

#[test]
fn replay_decisions_are_identical() {
    for r in rows("window") {
        let mut window = Window::default();
        let got: String = r[2]
            .split(',')
            .map(|n| char::from(b'0' + u8::from(window.accept(n.parse().unwrap()))))
            .collect();
        assert_eq!(got, r[3]);
    }
}

#[test]
fn sim_replies_are_identical() {
    for r in rows("aka") {
        match aka(&bytes(r[2])) {
            Ok(Answer::Keys(k)) => {
                assert_eq!(k.res[..], bytes(r[3]));
                assert_eq!(k.ik[..], bytes(r[4]));
            }
            _ => assert_eq!(r[3], "error"),
        }
    }
    for r in rows("imsi") {
        match imsi(&bytes(r[2])) {
            Ok(id) => assert_eq!(id.text(), r[3]),
            Err(_) => assert_eq!(r[3], "error"),
        }
    }
}

#[test]
fn every_register_is_identical() {
    for r in rows("register") {
        let [home, user, access, equipment, nonce, server, res] = r[2..9] else {
            panic!()
        };
        let n = |i: usize| r[9 + i].parse::<u64>().unwrap();
        let expected: Vec<_> = r[20..]
            .iter()
            .map(|s| s.replace("\\r", "\r").replace("\\n", "\n"))
            // The reference still names one distribution.
            .map(|text| text.replace("User-Agent: A22x Debian\r\n", "User-Agent: A22x\r\n"))
            .collect();
        let line = Line {
            registrar: None,
            home: home.into(),
            domain: sip::registration_domain(home).unwrap(),
            policy: sip::VoicePolicy::default(),
        };
        let peer = PEER.parse().unwrap();
        let mut identity = Identity {
            local: LOCAL.parse().unwrap(),
            advertised: vec![peer, BACKUP.parse().unwrap()],
            call: "c0ffee@a22x".into(),
            tag: "1a2b".into(),
            sequence: 0,
        };
        let client = |spi_c: u64, spi_s: u64, port_c| Client {
            spi_c: spi_c as u32,
            spi_s: spi_s as u32,
            port_c,
            port_s: 5062,
            offer: Default::default(),
        };
        let first = client(70000, 70001, 5061);
        let offer = Leg {
            line: &line,
            identity: &mut identity,
            user,
            client: first,
            expires: 7200,
            branch: n(0),
        }
        .offer()
        .unwrap();
        assert_eq!(offer.text().text(), expected[0]);
        let c = Challenge::parse(&format!(
            "Digest realm=\"{}\",nonce=\"{nonce}\"",
            line.domain
        ))
        .unwrap();
        for (count, (client, expires, cnonce, branch)) in [
            (first, 7200, n(1), n(2)),
            (client(n(3), n(4), 5071), 7200, n(5), n(6)),
            (client(n(7), n(8), 5071), 0, n(9), n(10)),
        ]
        .into_iter()
        .enumerate()
        {
            let authorization = Digest {
                user: &line.private(user),
                realm: &c.realm,
                nonce: &c.nonce,
                uri: &line.uri(),
                count: count as u32 + 1,
                client: cnonce,
                version: crate::digest::Version::One,
            }
            .register(&bytes(res), None);
            let mut tx = Leg {
                line: &line,
                identity: &mut identity,
                user,
                client,
                expires,
                branch,
            }
            .build(
                Some(Verify {
                    peer,
                    server,
                    equipment: Some(equipment).filter(|e| !e.is_empty()),
                    smsip: false,
                }),
                authorization,
            )
            .unwrap();
            assert!(tx.access.is_none());
            tx.access = Some(Some(access.to_owned()).filter(|a| !a.is_empty()));
            assert_eq!(tx.text().text(), expected[count + 1]);
            assert_eq!(tx.sequence as usize, count + 2);
            // The correlation copy matches the same final response.
            let answer = tx.local_failure(408, "Request Timeout");
            assert!(tx.matches(&answer) && !offer.matches(&answer));
        }
    }
}
