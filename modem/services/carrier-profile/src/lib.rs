// SPDX-License-Identifier: GPL-2.0-or-later
//! The IMS settings of the home operator as data instead of conditions in
//! the code. The table is one text file outside the service. A missing or
//! damaged table is a reason in the journal and the default profile, never
//! a service without telephony.
#![forbid(unsafe_code)]

mod apn;
mod card;
mod profile;
mod rows;
mod table;
mod value;

pub use apn::{ApnMatch, ApnTable, Family, Internet, Messages};
pub use card::Card;
pub use profile::{Limit, Profile};
pub use rows::{Digest, Fault, MAX_BYTES};
pub use table::{base, Found, Match, Table};
pub use value::{
    Aka, Apn, ApnType, Cipher, Codec, Codes, Domain, Exchange, Factory, Forbidden, Gateway,
    Integrity, Ip, Modes, Naming, Number, Numbers, Proof, ReferUri, Refresh, Refresher, Transport,
    Value, Watch,
};
