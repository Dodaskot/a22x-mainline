// SPDX-License-Identifier: GPL-2.0-or-later
//! Published vectors, and values which another implementation computed.
use super::super::{
    keys::{sha256, Hmac, Integrity},
    modp::{Group, Private},
    wire,
};
use crate::{aes::Aes, hash::hex, swu::lab::unhex};

#[test]
fn fips197_and_rfc3602() {
    let mut block: [u8; 16] = std::array::from_fn(|i| i as u8 * 0x11);
    for (size, sum) in [
        (16, "69c4e0d86a7b0430d8cdb78070b4c55a"),
        (32, "8ea2b7ca516745bfeafc49904b496089"),
    ] {
        let key: Vec<u8> = (0..size).collect();
        let aes = Aes::new(&key).unwrap();
        let before = block;
        aes.seal(&[0; 16], &mut block);
        assert_eq!(hex(&block), sum);
        aes.open(&[0; 16], &mut block);
        assert_eq!(block, before);
    }
    // RFC 3602 §4, cases 2 and 4.
    let aes = Aes::new(&unhex("c286696d887c9aa0611bbb3e2025a45a")).unwrap();
    let iv: [u8; 16] = unhex("562e17996d093d28ddb3ba695a2e6f58")
        .try_into()
        .unwrap();
    let mut data: Vec<u8> = (0..32).collect();
    aes.seal(&iv, &mut data);
    assert_eq!(
        hex(&data),
        "d296cd94c2cccf8a3a863028b5e1dc0a7586602d253cfff91b8266bea6d61ab1"
    );
    aes.open(&iv, &mut data);
    assert!(data.iter().copied().eq(0..32));
    let aes = Aes::new(&unhex("56e47a38c5598974bc46903dba290349")).unwrap();
    let iv: [u8; 16] = unhex("8ce82eefbea0da3c44699ed7db51b7d9")
        .try_into()
        .unwrap();
    let mut data: Vec<u8> = (0xa0..0xe0).collect();
    aes.seal(&iv, &mut data);
    assert_eq!(
        hex(&data),
        "c30e32ffedc0774e6aff6af0869f71aa0f3af07a9a31a9c684db207eb0ef8e4e\
         35907aa632c3ffdf868bb7b29d3d46ad83ce9f9a102ee99d49a53e87f4c3da55"
    );
    assert!(Aes::new(&[0; 24]).is_none());
}

#[test]
fn fips180_and_rfc4231() {
    assert_eq!(
        hex(&sha256(&[b"abc"])),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&sha256(&[
            b"abcdbcdecdefdefgefghfghighijhi",
            b"jkijkljklmklmnlmnomnopnopq"
        ])),
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    let mac = |k: &[u8], d: &[u8]| hex(&Hmac::Sha256.mac(k, &[d]));
    assert_eq!(
        mac(&[0x0b; 20], b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        mac(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        mac(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        ),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

/// prf+ with HMAC-SHA-256, the first vector of strongSwan's test_vectors.
#[test]
fn prf_plus_of_another_implementation() {
    let seed: [&[u8]; 2] = [b"Hi ", b"There"];
    let out = Hmac::Sha256.plus(&[0x0b; 20], &seed, 122);
    assert_eq!(
        hex(&out),
        "b9bdc08988b4c2b75aa93e596ac84205fa2ddde1bf7a2572067b00e14b237732\
         830509981ad2f94a8c32a47daa2255b660c436347ae756a6edc023477d809590\
         e682f61d9c04b06b4ad971a34c8147fa66792ff1434b93c722b32e12f48832eb\
         c15ce2369ce71fe9b7b81e5704c14d0f5280a6ec626e992d7a9f"
    );
    // Any shorter output is a prefix, also inside of one block.
    for size in [0, 1, 32, 33, 121] {
        assert_eq!(Hmac::Sha256.plus(&[0x0b; 20], &seed, size)[..], out[..size]);
    }
}

/// modp.tsv: Python's pow() over the primes of the formulas in the RFCs,
/// from modp.py. Group, x, g^x and y^x for the row before.
#[test]
fn modp_against_python() {
    let mut before: Option<Vec<u8>> = None;
    let mut groups = Vec::new();
    for row in include_str!("modp.tsv").lines() {
        let fields: Vec<&str> = row.split('\t').collect();
        let group = Group::known(fields[0].parse().unwrap()).unwrap();
        if groups.last() != Some(&group) {
            before = None;
            groups.push(group);
        }
        let [x, y, shared] = [1, 2, 3].map(|i| unhex(fields[i]));
        let private = Private::fixed(group, x.first_chunk().unwrap());
        assert_eq!(private.share()[4..], y);
        assert_eq!(private.share()[..4], [0, group as u8, 0, 0]);
        if let Some(share) = before {
            assert_eq!(private.agree(&share).ok().unwrap()[..], shared);
        }
        before = Some([&[0, group as u8, 0, 0], &y[..]].concat());
    }
    let all = [2, 5, 14, 15, 16].map(|id| Group::known(id).unwrap());
    assert_eq!(groups, all);
}

#[test]
fn modp_rejects_the_ends_of_the_range() {
    for row in include_str!("primes.tsv").lines() {
        let (id, prime) = row.split_once('\t').unwrap();
        let group = Group::known(id.parse().unwrap()).unwrap();
        let private = Private::fixed(group, &[0x81; 40]);
        let prime = unhex(prime);
        let end = prime.len() - 1;
        let share = |y: &[u8]| [&[0, group as u8, 0, 0], y].concat();
        let near = |less: u8| {
            let mut out = prime.clone();
            out[end] -= less;
            out
        };
        let small = |n: u8| {
            let mut out = vec![0; prime.len()];
            out[end] = n;
            out
        };
        for bad in [
            near(1),
            near(0),
            vec![0xff; end + 1],
            small(0),
            small(1),
            vec![2; end],
            Vec::new(),
        ] {
            assert!(private.agree(&share(&bad)).is_err());
        }
        assert!(private.agree(&share(&near(2))).is_ok());
        let two = private.agree(&share(&small(2))).ok().unwrap();
        assert_eq!(two[..], private.share()[4..]);
        let mut other = share(&small(2));
        other[1] ^= 1;
        assert!(private.agree(&other).is_err() && private.agree(&[0]).is_err());
    }
}

/// All of RFC 3566 §4.6, and RFC 4434 §2 with its rule for other key sizes.
#[test]
fn aes_xcbc_mac() {
    let key: [u8; 16] = std::array::from_fn(|i| i as u8);
    let text: Vec<u8> = (0..34).collect();
    let mac = |key: &[u8; 16], data: &[u8]| hex(&Aes::xcbc(key, data).unwrap());
    for (size, expected) in [
        (0, "75f0251d528ac01c4573dfd584d79f29"),
        (3, "5b376580ae2f19afe7219ceef172756f"),
        (16, "d2a246fa349b68a79998a4394ff7a263"),
        (20, "47f51b4564966215b8985c63055ed308"),
        (32, "f54f0ec8d2b9f3d36807734bd5283fd4"),
        (34, "becbb3bccdb518a30677d5481fb6b4d8"),
    ] {
        assert_eq!(mac(&key, &text[..size]), expected, "{size}");
    }
    assert_eq!(mac(&key, &[0; 1000]), "f0dafee895db30253761103b5d84528f");
    let mut short = [0; 16];
    short[..10].copy_from_slice(&key[..10]);
    assert_eq!(mac(&short, &text[..20]), "0fa087af7d866e7653434e602fdde835");
    let long = [&key[..], &[0xed, 0xcb]].concat();
    let long = Aes::xcbc(&[0; 16], &long).unwrap();
    assert_eq!(mac(&long, &text[..20]), "8cd3c93ae598a9803006ffb67c40e9e4");
}

/// Only for ESP, and only if nothing stronger is there.
#[test]
fn xcbc_is_the_last_choice_and_never_for_the_ike_sa() {
    let spi = [7; 4];
    let offer = wire::offer(wire::ESP, &spi, &[]);
    let best = wire::choose(&offer, wire::ESP, None, &[]).unwrap();
    assert_eq!(best.suite.integrity, Integrity::Hmac(Hmac::Sha256));
    // Without its four HMACs, of 8 octets each, behind two ciphers of 12.
    let at = 8 + spi.len() + 2 * 12;
    let mut only = [&offer[..at], &offer[at + 32..]].concat();
    (only[3], only[7]) = (only.len() as u8, only[7] - 4);
    let chosen = wire::choose(&only, wire::ESP, None, &[]).unwrap();
    assert_eq!(chosen.suite.integrity, Integrity::Xcbc);
    let answer = chosen.answer(wire::ESP, &spi);
    let (suite, _) = wire::select(&answer, wire::ESP, None).unwrap();
    assert!(suite == chosen.suite);
    let mut ike = wire::offer(wire::ISAKMP, &[], Group::STRONG);
    let at = 8 + 2 * 12;
    assert_eq!(ike[at + 4..at + 8], [3, 0, 0, 12]);
    for i in 0..4 {
        ike[at + 8 * i + 7] = 5;
    }
    assert!(wire::choose(&ike, wire::ISAKMP, None, Group::STRONG).is_none());
}

/// RFC 4231, cases 2, 6 and 7.
#[test]
fn hmac_sha384_and_sha512() {
    let check = |key: &[u8], data: &[u8], short: &str, long: &str| {
        let short = short.replace(char::is_whitespace, "");
        let long = long.replace(char::is_whitespace, "");
        assert_eq!(hex(&Hmac::Sha384.mac(key, &[data])), short);
        assert_eq!(hex(&Hmac::Sha512.mac(key, &[data])), long);
    };
    check(
        b"Jefe",
        b"what do ya want for nothing?",
        "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47e42ec3736322445e \
             8e2240ca5e69e2c78b3239ecfab21649",
        "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea250554 \
             9758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737",
    );
    check(
        &[0xaa; 131],
        b"Test Using Larger Than Block-Size Key - Hash Key First",
        "4ece084485813e9088d2c63a041bc5b44f9ef1012a2b588f3cd11f05033ac4c6 \
             0c2ef6ab4030fe8296248df163f44952",
        "80b24263c7c1a3ebb71493c1dd7be8b49b46d1f41b4aeec1121b013783f8f352 \
             6b56d037e05f2598bd0fd2215d6a1e5295e64f73f63f0aec8b915a985d786598",
    );
    check(
        &[0xaa; 131],
        b"This is a test using a larger than block-size key and a larger than block-size data. \
          The key needs to be hashed before being used by the HMAC algorithm.",
        "6617178e941f020d351e2f254e8fd32c602420feb0b8fb9adccebb82461e99c5 \
             a678cc31e799176d3860e6110c46523e",
        "e37b6a775dc87dbaa4dfa9f96e5e3ffddebd71f8867289865df5a32d20cdc944 \
             b6022cac3c4982b10d5eeb55c3e4de15134676fb6de0446065c97440fa8c6a58",
    );
}
