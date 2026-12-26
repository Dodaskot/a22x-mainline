// SPDX-License-Identifier: GPL-2.0-or-later
//! What an ePDG has to prove before it learns who calls. The X.509 rules and
//! the signature algorithms are not in this crate. Its user supplies them,
//! and a path cannot be created without them.

/// Why a certificate proves nothing.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Distrust {
    /// No certificate, or no signature.
    Missing,
    /// Not readable, or too many of them.
    Malformed,
    /// No path to a trusted issuer.
    Issuer,
    /// Not valid anymore.
    Expired,
    /// Not valid yet. The clock of this phone may be wrong, too.
    Early,
    /// Valid, but for another name.
    Name,
    /// Not made for this use.
    Usage,
    /// The answer is not signed with the certified key.
    Signature,
}

/// One answer of an ePDG.
pub struct Proof<'a> {
    /// DER. The certificate of the ePDG is the first one.
    pub chain: &'a [&'a [u8]],
    /// The host name whose lookup gave the address.
    pub name: &'a str,
    /// The method of the AUTH payload, and its data.
    pub method: u8,
    pub signature: &'a [u8],
    /// The octets of RFC 7296 §2.15.
    pub signed: &'a [u8],
}

pub trait Trust {
    /// Ok only if chain, validity, name, use and signature are all right.
    fn verify(&self, proof: &Proof<'_>) -> Result<(), Distrust>;
}
