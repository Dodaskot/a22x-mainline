// SPDX-License-Identifier: GPL-2.0-or-later
use super::*;
use crate::{hash::hex, swu::lab::unhex};

/// RFC 4186 appendix A.5. EAP-SIM and EAP-AKA expand MK in the same way.
#[test]
fn rfc4186_key_expansion() {
    let mk = unhex("e576d5ca332e9930018bf1baee2763c795b3c712");
    let all = expand(mk.first_chunk().unwrap());
    assert_eq!(hex(&all[..16]), "536e5ebc4465582aa6a8ec9986ebb620");
    assert_eq!(hex(&all[16..32]), "25af1942efcbf4bc72b3943421f2a974");
    assert_eq!(
        hex(&all[32..96]),
        "39d45aeaf4e30601983e972b6cfd46d1c363773365690d09cd44976b525f47d3\
         a60a985e955c53b090b2e4b73719196a402542968fd14a888f46b9a7886e4488"
    );
    assert_eq!(
        hex(&all[96..]),
        "5949eab0fff69d52315c6c634fd14a7f0d52023d56f79698fa6596abeed4f93f\
         bb48eb534d985414ceed0d9a8ed33c387c9dfdab92ffbdf240fcecf65a2c93b9"
    );
}

const NAME: &str = "0001010123456789@nai.epc.mnc001.mcc001.3gppnetwork.org";

fn peer() -> Peer {
    Peer::new(NAME.to_owned().into())
}

fn answer(auts: bool) -> Answer {
    if auts {
        return Answer::Auts(Secret::new(&[7; 14]));
    }
    Answer::Keys(Keys {
        res: Sensitive::new(vec![5; 8]),
        ik: Secret::new(&[1; 16]),
        ck: Secret::new(&[2; 16]),
    })
}

fn key() -> [u8; 16] {
    let mk = digest::<Sha1>(&[NAME.as_bytes(), &[1; 16], &[2; 16]]);
    *expand(&mk)[16..].first_chunk().unwrap()
}

fn request(id: u8, subtype: u8, attributes: &[&[u8]]) -> Vec<u8> {
    let body = attributes.concat();
    let size = (8 + body.len()) as u16;
    let mut out = vec![1, id, 0, 0, 23, subtype, 0, 0];
    out[2..4].copy_from_slice(&size.to_be_bytes());
    out.extend(body);
    out
}

fn sign(mut packet: Vec<u8>, key: &[u8; 16]) -> Vec<u8> {
    let at = packet.len() - 16;
    packet[at..].fill(0);
    let mac = hmac::<Sha1>(key, &[&packet]);
    packet[at..].copy_from_slice(&mac[..16]);
    packet
}

const RAND: [u8; 20] = [1, 5, 0, 0, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9];
const AUTN: [u8; 20] = [2, 5, 0, 0, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8];
const MAC: [u8; 20] = {
    let mut m = [0; 20];
    (m[0], m[1]) = (11, 5);
    m
};

fn reply(step: Result<Step>) -> Sensitive {
    match step {
        Ok(Step::Reply(r)) => r,
        _ => panic!("no reply"),
    }
}

fn run(p: &mut Peer, packet: &[u8], result: Result<Answer>) -> Sensitive {
    assert!(matches!(
        p.request(packet),
        Ok(Step::Authenticate {
            rand: [9, ..],
            autn: [8, ..]
        })
    ));
    assert!(p.waiting());
    p.answer(result).unwrap()
}

#[test]
fn full_exchange_with_identity_checkcode_and_result() {
    let mut p = peer();
    let ask = request(1, AKA_IDENTITY, &[&[AT_PERMANENT_ID_REQ, 1, 0, 0]]);
    let said = reply(p.request(&ask));
    assert_eq!(said[..8], [2, 1, 0, said.len() as u8, 23, 5, 0, 0]);
    assert_eq!(said[8], AT_IDENTITY);
    assert_eq!(usize::from(said[11]), NAME.len());
    assert_eq!(&said[12..12 + NAME.len()], NAME.as_bytes());
    let mut check = vec![AT_CHECKCODE, 6, 0, 0];
    check.extend(digest::<Sha1>(&[&ask, &said]));
    let challenge = request(2, CHALLENGE, &[&RAND, &AUTN, &check, &MAC]);
    let out = run(&mut p, &sign(challenge, &key()), Ok(answer(false)));
    // AT_RES counts bits, and AT_MAC covers the reply.
    assert_eq!(out[5..12], [CHALLENGE, 0, 0, AT_RES, 3, 0, 64]);
    assert!(authentic(&out, &out[out.len() - 16..], &key()));
    let note = request(3, NOTIFICATION, &[&[AT_NOTIFICATION, 1, 0x80, 0], &MAC]);
    let out = reply(p.request(&sign(note, &key())));
    assert_eq!(out[5], NOTIFICATION);
    assert!(authentic(&out, &out[out.len() - 16..], &key()));
    let Ok(Step::Success(msk)) = p.request(&[3, 3, 0, 4]) else {
        panic!()
    };
    let mk = digest::<Sha1>(&[NAME.as_bytes(), &[1; 16], &[2; 16]]);
    assert_eq!(msk[..], expand(&mk)[32..96]);
}

#[test]
fn nothing_but_a_verified_challenge_can_succeed() {
    assert!(peer().request(&[3, 1, 0, 4]).is_err());
    assert!(matches!(peer().request(&[4, 1, 0, 4]), Err(Error::Refused)));
    // A wrong MAC, although the SIM itself had accepted the AUTN.
    let good = sign(request(1, CHALLENGE, &[&RAND, &AUTN, &MAC]), &key());
    for at in [6, 12, 32, good.len() - 1] {
        let (mut p, mut bad) = (peer(), good.clone());
        bad[at] ^= 1;
        if at == 12 || at == 32 {
            assert!(matches!(p.request(&bad), Ok(Step::Authenticate { .. })));
            assert_eq!(p.answer(Ok(answer(false))).unwrap()[5], CLIENT_ERROR);
        } else {
            assert_eq!(run(&mut p, &bad, Ok(answer(false)))[5], CLIENT_ERROR);
        }
        assert!(p.request(&[3, 2, 0, 4]).is_err());
    }
}

#[test]
fn sim_refusal_and_one_resynchronization() {
    let good = sign(request(1, CHALLENGE, &[&RAND, &AUTN, &MAC]), &key());
    let mut p = peer();
    let out = run(&mut p, &good, Err(Error::Sim));
    assert_eq!(out[..], [2, 1, 0, 8, 23, REJECT, 0, 0]);
    let mut p = peer();
    let out = run(&mut p, &good, Ok(answer(true)));
    assert_eq!(out[..10], [2, 1, 0, 24, 23, SYNC, 0, 0, AT_AUTS, 4]);
    assert_eq!(out[10..], [7; 14]);
    // The second one in a row is a defect of the card or of the network.
    assert_eq!(run(&mut p, &good, Ok(answer(true)))[5], REJECT);
    // No result without a question, and only one question at a time.
    assert!(p.answer(Ok(answer(false))).is_err());
    assert!(p.request(&good).is_ok() && p.request(&good).is_err());
}

#[test]
fn malformed_challenges_never_reach_the_sim() {
    let six = [AT_CHECKCODE, 6]
        .iter()
        .chain(&[0; 22])
        .copied()
        .collect::<Vec<u8>>();
    let cases: [&[&[u8]]; 9] = [
        &[],
        &[&RAND, &AUTN],
        &[&RAND, &MAC],
        &[&AUTN, &MAC],
        &[&RAND, &RAND, &AUTN, &MAC],
        &[&RAND, &AUTN, &[77, 1, 0, 0], &MAC],
        &[&RAND, &AUTN, &MAC, &[AT_MAC, 0, 0, 0]],
        &[&RAND, &AUTN, &MAC, &[AT_MAC, 9, 0, 0]],
        &[&RAND, &AUTN, &six, &MAC],
    ];
    for (i, case) in cases.into_iter().enumerate() {
        let mut p = peer();
        let out = reply(p.request(&request(1, CHALLENGE, case)));
        assert_eq!(out[5], CLIENT_ERROR, "{i}");
        assert!(!p.waiting());
    }
    // A skippable attribute is no error, and neither is an empty checkcode.
    let more: &[&[u8]] = &[
        &RAND,
        &AUTN,
        &[AT_CHECKCODE, 1, 0, 0],
        &[200, 1, 0, 0],
        &MAC,
    ];
    assert!(matches!(
        peer().request(&request(1, CHALLENGE, more)),
        Ok(Step::Authenticate { .. })
    ));
    for bad in [&[][..], &[1, 1, 0, 5], &[1, 1, 0, 4], &[1, 1, 0, 9, 23]] {
        assert!(peer().request(bad).is_err());
    }
    assert_eq!(
        reply(peer().request(&[1, 4, 0, 5, 50]))[..],
        [2, 4, 0, 6, 3, 23]
    );
}

#[test]
fn an_endless_server_is_stopped() {
    let mut p = peer();
    let ask = request(1, 77, &[]);
    for _ in 0..ROUNDS {
        assert!(p.request(&ask).is_ok());
    }
    assert!(p.request(&ask).is_err());
}
