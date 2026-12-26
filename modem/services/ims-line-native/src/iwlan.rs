// SPDX-License-Identifier: GPL-2.0-or-later
//! Home-operator ePDG discovery inputs. No DNS, sockets, SIM or radio I/O.
use super::{Binding, Error, Line, Result};

impl Line {
    /// 3GPP TS 23.003 §19.4.2.9.2, operator-identifier form only.
    /// The line's HOME reader has resolved the exact MNC length. A visited
    /// network or the device's current data SIM cannot replace that source.
    /// Only call after the carrier policy selects HPLMN discovery.
    pub fn home_epdg(&self, current: Binding) -> Result<String> {
        if current != self.owner {
            return Err(Error::Stale);
        }
        // Line::new guarantees exactly five or six ASCII digits.
        let (mcc, mnc) = self.home.split_at(3);
        if mcc == "000" {
            return Err(Error::InvalidArgs);
        }
        Ok(format!(
            "epdg.epc.mnc{mnc:0>3}.mcc{mcc}.pub.3gppnetwork.org"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Slot;

    const CURRENT: Binding = Binding {
        slot: Slot::One,
        generation: 1,
    };

    #[test]
    fn operator_identifier_names_preserve_digit_boundaries() {
        for (home, wanted) in [
            ("34512", "epdg.epc.mnc012.mcc345.pub.3gppnetwork.org"),
            ("345012", "epdg.epc.mnc012.mcc345.pub.3gppnetwork.org"),
            ("345123", "epdg.epc.mnc123.mcc345.pub.3gppnetwork.org"),
            ("00101", "epdg.epc.mnc001.mcc001.pub.3gppnetwork.org"),
            ("00100", "epdg.epc.mnc000.mcc001.pub.3gppnetwork.org"),
        ] {
            let line = Line::new(CURRENT, home, None).unwrap();
            assert_eq!(line.home_epdg(CURRENT).unwrap(), wanted);
            assert_ne!(line.domain(), wanted);
        }
    }

    #[test]
    fn same_dns_name_does_not_transfer_ownership() {
        let line = Line::new(CURRENT, "34512", None).unwrap();
        for other in [
            Binding {
                slot: Slot::Two,
                ..CURRENT
            },
            Binding {
                generation: 2,
                ..CURRENT
            },
            Binding {
                generation: 0,
                ..CURRENT
            },
        ] {
            assert_eq!(line.home_epdg(other), Err(Error::Stale));
        }
    }

    #[test]
    fn invalid_or_unresolved_home_never_yields_an_endpoint() {
        for home in [
            "", "345", "3451", "3451234", "00001", "345 1", "3451\n", "345.1", "3451a", "345\0a",
            "１２", "345²", "3451-",
        ] {
            assert!(Line::new(CURRENT, home, None)
                .and_then(|line| line.home_epdg(CURRENT))
                .is_err());
        }
    }

    #[test]
    fn all_mnc_widths_and_leading_zeroes() {
        for width in [2, 3] {
            for n in 0..10_u16.pow(width as u32) {
                let home = format!("001{n:0width$}");
                let line = Line::new(CURRENT, &home, None).unwrap();
                let fqdn = line.home_epdg(CURRENT).unwrap();
                let fields: Vec<_> = fqdn.split('.').collect();
                assert_eq!(fields.len(), 7);
                assert_eq!(fields[2].len(), 6);
                assert_eq!(fields[2][3..].parse::<u16>(), Ok(n));
                assert_eq!(fields[3], "mcc001");
            }
        }
    }
}
