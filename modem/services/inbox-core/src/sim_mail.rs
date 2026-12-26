// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only voice indicator for the first subscriber profile.
//! No identifiers, addresses, modem commands, file access or persistence.
use crate::{Error, Voicemail};

/// Only conclusively absent or uninitialised MWIS allows CPHS fallback.
/// No Debug impl: a transport must never log raw records.
#[derive(Clone, Copy)]
pub enum Record<'a> {
    Absent,
    Unavailable,
    Data(&'a [u8]),
}

/// TS 31.102 section 4.2.63, and the Android 13 CPHS low-nibble convention.
/// The caller selects the voice profile and checks line identity independently.
/// None is unknown. A contradictory record is not a request to clear a badge.
pub fn decode_card(mwis: Record<'_>, cphs: Record<'_>) -> Result<Option<Voicemail>, Error> {
    match mwis {
        Record::Absent => {}
        Record::Unavailable => return Err(Error::Aborted),
        Record::Data(bytes) => {
            if !(5..=255).contains(&bytes.len()) {
                return Err(Error::Protocol);
            }
            // The status byte of an unused MWIS record is all ones.
            if bytes[0] != 0xff {
                let active = bytes[0] & 1 != 0;
                let count = bytes[1];
                return match (active, count) {
                    (false, 0) => Ok(Some(Voicemail::Count(0))),
                    (false, _) => Err(Error::Protocol),
                    // Unlike an SMS special indication, 0xff on an active
                    // USIM record denotes an unknown count on this platform.
                    (true, 0 | 0xff) => Ok(Some(Voicemail::Waiting)),
                    (true, n) => Ok(Some(Voicemail::Count(n))),
                };
            }
        }
    }

    match cphs {
        Record::Absent => Ok(None),
        Record::Unavailable => Err(Error::Aborted),
        Record::Data(bytes) if (1..=255).contains(&bytes.len()) => Ok(match bytes[0] & 0x0f {
            0x0a => Some(Voicemail::Waiting),
            0x05 => Some(Voicemail::Count(0)),
            _ => None,
        }),
        Record::Data(_) => Err(Error::Protocol),
    }
}
