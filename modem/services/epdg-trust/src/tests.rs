// SPDX-License-Identifier: GPL-2.0-or-later
//! Certificates from tests/make.py, and the unchanged client of ims-access
//! against its ePDG in memory.
use super::*;
use a22x_ims_access::{
    lab::Numbers,
    swu::{
        lab::{settings, Card, Gateway, Quirk, NAME},
        End, Path as Swu,
    },
};
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, RsaKeyPair},
};
use std::rc::Rc;

/// 2026-07-01.
const TODAY: u64 = 1_782_864_000;

macro_rules! data {
    ($name:literal) => {
        include_bytes!(concat!("../tests/data/", $name)).as_slice()
    };
}

const ROOT: &[u8] = data!("root.pem");
const MIDDLE: &[u8] = data!("middle.der");
const GOOD: &[u8] = data!("good.der");

fn store(seconds: Option<u64>) -> Store {
    Store {
        anchors: parse(ROOT).collect(),
        clock: Box::new(move || seconds.map(Duration::from_secs)),
    }
}

fn rsa_key() -> RsaKeyPair {
    RsaKeyPair::from_pkcs8(data!("rsa.pk8")).unwrap()
}

fn rsa_sign(with: &'static dyn signature::RsaEncoding, data: &[u8]) -> Vec<u8> {
    let key = rsa_key();
    let mut out = vec![0; key.public().modulus_len()];
    key.sign(with, &SystemRandom::new(), data, &mut out)
        .unwrap();
    out
}

/// The AUTH data of method 14.
fn with_name(id: AlgorithmIdentifier, signature: &[u8]) -> Vec<u8> {
    let id = id.as_ref();
    let size = id.len() as u8;
    [&[size + 2, 0x30, size], id, signature].concat()
}

fn check(chain: &[&[u8]], name: &str, time: Option<u64>) -> Result<(), Distrust> {
    let signed = b"octets of this exchange";
    let signature = with_name(
        alg_id::RSA_PKCS1_SHA256,
        &rsa_sign(&signature::RSA_PKCS1_SHA256, signed),
    );
    store(time).verify(&Proof {
        chain,
        name,
        method: 14,
        signature: &signature,
        signed,
    })
}

#[test]
fn only_a_current_chain_for_this_name_is_right() {
    let today = Some(TODAY);
    assert_eq!(check(&[GOOD, MIDDLE], NAME, today), Ok(()));
    // Order and extra certificates of the chain do not matter.
    let pretender = data!("pretender.der");
    assert_eq!(check(&[GOOD, pretender, MIDDLE], NAME, today), Ok(()));
    for (leaf, why) in [
        (data!("expired.der"), Distrust::Expired),
        (data!("early.der"), Distrust::Early),
        (data!("name.der"), Distrust::Name),
        (data!("subject.der"), Distrust::Name),
        (data!("usage.der"), Distrust::Usage),
        (data!("foreign.der"), Distrust::Issuer),
        (&GOOD[..GOOD.len() - 1], Distrust::Malformed),
        (&[], Distrust::Malformed),
    ] {
        assert_eq!(check(&[leaf, MIDDLE], NAME, today), Err(why));
    }
    // No issuer, a leaf as issuer, and nothing at all.
    assert_eq!(check(&[GOOD], NAME, today), Err(Distrust::Issuer));
    let forged = [pretender, GOOD, MIDDLE];
    assert_eq!(check(&forged, NAME, today), Err(Distrust::Issuer));
    assert_eq!(check(&[], NAME, today), Err(Distrust::Missing));
    // The name is what was looked up, never what the peer says.
    for name in [
        "epdg.epc.mnc002.mcc001.pub.3gppnetwork.org",
        "pub.3gppnetwork.org",
        "192.0.2.1",
        "",
    ] {
        assert_eq!(check(&[GOOD, MIDDLE], name, today), Err(Distrust::Name));
    }
    // A clock which starts in 1970 or does not exist trusts nobody.
    for time in [Some(0), None] {
        let got = check(&[GOOD, MIDDLE], NAME, time);
        assert_eq!(got, Err(Distrust::Early));
    }
}

#[test]
fn every_signature_form_needs_the_certified_key() {
    let signed = b"octets of this exchange";
    let random = SystemRandom::new();
    let ec = |with, key| {
        let key = EcdsaKeyPair::from_pkcs8(with, key, &random).unwrap();
        key.sign(&random, signed).unwrap().as_ref().to_vec()
    };
    let (p256, p384) = (data!("p256.pk8"), data!("p384.pk8"));
    let (good256, good384) = (data!("good256.der"), data!("good384.der"));
    let der256 = ec(&signature::ECDSA_P256_SHA256_ASN1_SIGNING, p256);
    let cases = [
        (GOOD, 1, rsa_sign(&signature::RSA_PKCS1_SHA256, signed)),
        (GOOD, 1, rsa_sign(&signature::RSA_PKCS1_SHA512, signed)),
        (
            GOOD,
            14,
            with_name(
                alg_id::RSA_PSS_SHA256,
                &rsa_sign(&signature::RSA_PSS_SHA256, signed),
            ),
        ),
        (
            good256,
            9,
            ec(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, p256),
        ),
        (
            good384,
            10,
            ec(&signature::ECDSA_P384_SHA384_FIXED_SIGNING, p384),
        ),
        (good256, 14, with_name(alg_id::ECDSA_SHA256, &der256)),
    ];
    let store = store(Some(TODAY));
    let verify = |leaf: &[u8], method, signature: &[u8], signed: &[u8]| {
        store.verify(&Proof {
            chain: &[leaf, MIDDLE],
            name: NAME,
            method,
            signature,
            signed,
        })
    };
    let bad = Err(Distrust::Signature);
    for (i, (leaf, method, signature)) in cases.iter().enumerate() {
        assert_eq!(verify(leaf, *method, signature, signed), Ok(()), "{i}");
        assert_eq!(verify(leaf, *method, signature, b"others"), bad);
        assert_eq!(verify(leaf, *method, &[], signed), bad);
        // Shared key and null methods, and the forms of other keys.
        for other in [0, 2, 3, 9, 10, 11, 13, 14, 255] {
            if other != *method {
                assert_eq!(verify(leaf, other, signature, signed), bad);
            }
        }
        for wrong in [GOOD, good256, good384] {
            if wrong != *leaf {
                assert_eq!(verify(wrong, *method, signature, signed), bad);
            }
        }
    }
}

/// The complete setup, with a real chain in CERT payloads.
#[test]
fn the_client_uses_the_sim_only_after_a_right_certificate() {
    for (leaf, why) in [
        (GOOD, None),
        (data!("expired.der"), Some(Distrust::Expired)),
        (data!("name.der"), Some(Distrust::Name)),
        (data!("foreign.der"), Some(Distrust::Issuer)),
        (data!("good384.der"), Some(Distrust::Signature)),
    ] {
        let mut gateway = Gateway::new(Quirk::None);
        gateway.chain = vec![leaf.to_vec(), MIDDLE.to_vec()];
        gateway.signer = Box::new(|signed| {
            let tag = rsa_sign(&signature::RSA_PSS_SHA256, signed);
            (14, with_name(alg_id::RSA_PSS_SHA256, &tag))
        });
        let mut asked = settings();
        asked.trust = Rc::new(store(Some(TODAY)));
        let mut path = Swu::new(asked, gateway.link(), Box::new(Numbers(7)), 1);
        let mut card = Card::new();
        for i in 0..40 {
            path.poll(1 + i * 1_000_000, &mut card);
            gateway.poll();
        }
        assert_eq!(path.ended(), why.map(End::Certificate));
        assert_eq!(path.assignment().is_some(), why.is_none());
        assert!(!gateway.named);
        let used = card.queries.contains(&"challenge");
        assert_eq!(used, why.is_none());
    }
}

#[test]
fn a_bundle_without_an_issuer_is_an_error() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    let root = dir.join("root.pem");
    let store = Store::open(&[&root]).unwrap();
    assert!(store.len() == 1 && !store.is_empty());
    for bad in ["middle.der", "none.pem"] {
        assert!(Store::open(&[&root, &dir.join(bad)]).is_err());
    }
}
