// SPDX-License-Identifier: GPL-2.0-or-later
//! The X.509 half of the proof of an ePDG (TS 33.402 §8.2.2, TS 33.310): a
//! chain to an issuer which this system trusts, validity, a subjectAltName
//! equal to the name which was looked up, and an IKEv2 signature with the
//! certified key. Path building and the algorithms are rustls-webpki's and
//! ring's. There is no switch to accept anything less.
//!
//! Revocation is not checked: before the tunnel is up there is no path for
//! it which would not depend on the network under test.
#![forbid(unsafe_code)]
use a22x_ims_access::swu::{Distrust, Proof, Trust};
use ring::signature::{self, UnparsedPublicKey, VerificationAlgorithm};
use rustls_pki_types::{
    alg_id, pem::PemObject, AlgorithmIdentifier, CertificateDer, InvalidSignature, ServerName,
    SignatureVerificationAlgorithm, TrustAnchor, UnixTime,
};
use std::{fs::File, io::Read, path::Path, time::Duration};
use webpki::{EndEntityCert, Error, ExtendedKeyUsageValidator, KeyPurposeIdIter};

/// Far above every system bundle.
const FILE: u64 = 8 << 20;

pub struct Store {
    anchors: Vec<TrustAnchor<'static>>,
    clock: Box<dyn Fn() -> Option<Duration>>,
}

/// The wall clock since 1970. None before that.
fn now() -> Option<Duration> {
    std::time::SystemTime::UNIX_EPOCH.elapsed().ok()
}

impl Store {
    /// Every issuer of these PEM bundles, for example the one of the system
    /// and one with an operator's own. Unreadable single entries are left
    /// out, but a file without a usable one is an error.
    pub fn open(files: &[&Path]) -> std::io::Result<Self> {
        let mut anchors = Vec::new();
        for file in files {
            let mut text = Vec::new();
            File::open(file)?.take(FILE).read_to_end(&mut text)?;
            let before = anchors.len();
            anchors.extend(parse(&text));
            if anchors.len() == before {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
        }
        Ok(Self {
            anchors,
            clock: Box::new(now),
        })
    }

    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }
}

fn parse(text: &[u8]) -> impl Iterator<Item = TrustAnchor<'static>> + '_ {
    CertificateDer::pem_slice_iter(text)
        .filter_map(Result::ok)
        .filter_map(|der| Some(webpki::anchor_from_trusted_cert(&der).ok()?.to_owned()))
}

/// Without the extension a certificate is for any use. With it one of these
/// has to be there: IKE (RFC 4945 §5.1.3.12), a server, or any.
struct Usage;

const USES: [&[u8]; 3] = [
    &[0x2b, 6, 1, 5, 5, 7, 3, 17],
    &[0x2b, 6, 1, 5, 5, 7, 3, 1],
    &[0x55, 0x1d, 0x25, 0],
];

impl ExtendedKeyUsageValidator for Usage {
    fn validate(&self, uses: KeyPurposeIdIter<'_, '_>) -> Result<(), Error> {
        let known = USES.map(decode);
        let mut present = false;
        for id in uses {
            present = true;
            if known.contains(&id?.to_decoded_oid()) {
                return Ok(());
            }
        }
        if present {
            Err(Error::RequiredEkuNotFoundContext(
                webpki::RequiredEkuNotFoundContext {
                    required: webpki::KeyUsage::server_auth(),
                    present: Vec::new(),
                },
            ))
        } else {
            Ok(())
        }
    }
}

fn decode(oid: &[u8]) -> Vec<usize> {
    let mut out = vec![usize::from(oid[0] / 40), usize::from(oid[0] % 40)];
    let mut part = 0;
    for b in &oid[1..] {
        part = part << 7 | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            out.push(std::mem::take(&mut part));
        }
    }
    out
}

/// The signature forms which only IKEv2 has.
#[derive(Debug)]
struct Ike {
    key: AlgorithmIdentifier,
    /// Never used in a certificate, so it has no identifier of its own.
    algorithm: &'static dyn VerificationAlgorithm,
}

impl SignatureVerificationAlgorithm for Ike {
    fn verify_signature(
        &self,
        key: &[u8],
        data: &[u8],
        tag: &[u8],
    ) -> Result<(), InvalidSignature> {
        UnparsedPublicKey::new(self.algorithm, key)
            .verify(data, tag)
            .map_err(|_| InvalidSignature)
    }
    fn public_key_alg_id(&self) -> AlgorithmIdentifier {
        self.key
    }
    fn signature_alg_id(&self) -> AlgorithmIdentifier {
        AlgorithmIdentifier::from_slice(&[])
    }
}

const fn rsa(algorithm: &'static dyn VerificationAlgorithm) -> Ike {
    Ike {
        key: alg_id::RSA_ENCRYPTION,
        algorithm,
    }
}

/// Method 1 (RFC 7296 §3.8). SHA-1 is its default, and the signed octets have
/// our fresh nonce. The hash of the certificate is used by some as well.
static RSA: [Ike; 4] = [
    rsa(&signature::RSA_PKCS1_2048_8192_SHA1_FOR_LEGACY_USE_ONLY),
    rsa(&signature::RSA_PKCS1_2048_8192_SHA256),
    rsa(&signature::RSA_PKCS1_2048_8192_SHA384),
    rsa(&signature::RSA_PKCS1_2048_8192_SHA512),
];

/// Methods 9 and 10 (RFC 4754): r and s without ASN.1.
static P256: [Ike; 1] = [Ike {
    key: alg_id::ECDSA_P256,
    algorithm: &signature::ECDSA_P256_SHA256_FIXED,
}];
static P384: [Ike; 1] = [Ike {
    key: alg_id::ECDSA_P384,
    algorithm: &signature::ECDSA_P384_SHA384_FIXED,
}];

/// The AlgorithmIdentifier of method 14 (RFC 7427 §3) without its SEQUENCE.
fn named(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&size, rest) = data.split_first()?;
    let (name, signature) = rest.split_at_checked(size.into())?;
    match name {
        [0x30, size @ 0..0x80, id @ ..] if usize::from(*size) == id.len() => Some((id, signature)),
        _ => None,
    }
}

fn signed(leaf: &EndEntityCert<'_>, proof: &Proof<'_>) -> bool {
    let old = |list: &[Ike]| {
        list.iter().any(|a| {
            leaf.verify_signature(a, proof.signed, proof.signature)
                .is_ok()
        })
    };
    match proof.method {
        1 => old(&RSA),
        9 => old(&P256),
        10 => old(&P384),
        14 => named(proof.signature).is_some_and(|(id, signature)| {
            webpki::ALL_VERIFICATION_ALGS
                .iter()
                .filter(|a| a.signature_alg_id().as_ref() == id)
                .any(|a| leaf.verify_signature(*a, proof.signed, signature).is_ok())
        }),
        _ => false,
    }
}

fn why(error: Error) -> Distrust {
    match error {
        Error::CertExpired { .. } => Distrust::Expired,
        Error::CertNotValidYet { .. } => Distrust::Early,
        Error::CertNotValidForName(_) => Distrust::Name,
        Error::RequiredEkuNotFoundContext(_) => Distrust::Usage,
        Error::BadDer | Error::BadDerTime | Error::TrailingData(_) => Distrust::Malformed,
        // Everything else means that no path to an anchor holds.
        _ => Distrust::Issuer,
    }
}

impl Trust for Store {
    fn verify(&self, proof: &Proof<'_>) -> Result<(), Distrust> {
        let ders: Vec<_> = proof
            .chain
            .iter()
            .map(|d| CertificateDer::from(*d))
            .collect();
        let (leaf, issuers) = ders.split_first().ok_or(Distrust::Missing)?;
        let leaf = EndEntityCert::try_from(leaf).map_err(|_| Distrust::Malformed)?;
        let name = ServerName::try_from(proof.name).map_err(|_| Distrust::Name)?;
        if !matches!(name, ServerName::DnsName(_)) {
            return Err(Distrust::Name);
        }
        let time = UnixTime::since_unix_epoch((self.clock)().ok_or(Distrust::Early)?);
        leaf.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            &self.anchors,
            issuers,
            time,
            Usage,
            None,
            None,
        )
        .map_err(why)?;
        leaf.verify_is_valid_for_subject_name(&name).map_err(why)?;
        if !signed(&leaf, proof) {
            return Err(Distrust::Signature);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
