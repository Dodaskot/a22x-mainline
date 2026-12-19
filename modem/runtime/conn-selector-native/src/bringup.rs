// SPDX-License-Identifier: GPL-2.0-or-later
//! MT6833 connectivity (CONSYS, Wi-Fi, Bluetooth) start, after every check of
//! the files has passed. Nothing is repeated and nothing is taken back.
use crate::{require, Denied, Result};
use a22x_admission_native::sha256;

/// The fixed effects of the start. Names are those of the admitted files.
pub trait Setup {
    fn loaded(&mut self, module: &str) -> Result<bool>;
    fn insert(&mut self, module: &str, options: &str) -> Result<()>;
    /// Load the firmware patches and switch the subsystem on.
    fn firmware(&mut self) -> Result<()>;
    /// Start the service that answers patch requests, and let it open its
    /// device. Its own state shows a failure.
    fn launcher(&mut self);
    fn wifi(&mut self) -> Result<()>;
    /// The address captured from this phone, if BOOT carries one.
    fn address(&mut self) -> Option<String>;
    /// The identity of this phone's own storage chip.
    fn chip(&mut self) -> Option<Vec<u8>>;
}

fn mac(text: &str) -> bool {
    text.len() == 17
        && text.bytes().enumerate().all(|(i, c)| {
            if i % 3 == 2 {
                c == b':'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// A BOOT built for any phone carries no address (or zeros). Then a locally
/// administered one is made from the storage chip, the same at every start.
fn bluetooth(setup: &mut impl Setup) -> Option<String> {
    let own = setup.address().map(|a| a.trim().to_owned());
    if let Some(own) = own.filter(|a| mac(a) && a != "00:00:00:00:00:00") {
        return Some(own);
    }
    let digest = sha256(setup.chip().filter(|chip| !chip.is_empty())?);
    Some(
        digest[..5]
            .iter()
            .fold("02".to_owned(), |s, b| format!("{s}:{b:02x}")),
    )
}

pub fn start(setup: &mut impl Setup) -> Result<()> {
    if setup.loaded("wmt_drv")? {
        return Ok(());
    }
    setup.insert("btif", "")?;
    setup.insert("wmt_drv", "")?;
    setup.firmware()?;
    // The modem waits until this driver has taken its power domain. Only the
    // switch below needs the service that answers the patch requests.
    setup.insert("wmt_chrdev_wifi", "")?;
    setup.insert("wlan_6833_axi", "")?;
    setup.launcher();
    setup.wifi()?;
    // Wi-Fi stays up without Bluetooth. The check after the start reports a
    // missing module.
    let address = bluetooth(setup).ok_or(Denied)?;
    require(mac(&address))?;
    let _ = setup.insert("btmtk_stp", &format!("bdaddr={address}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Phone {
        steps: Vec<String>,
        fail: Option<usize>,
        loaded: bool,
        address: Option<&'static str>,
        chip: Option<&'static str>,
    }
    impl Phone {
        fn step(&mut self, name: String) -> Result<()> {
            self.steps.push(name);
            require(self.fail != Some(self.steps.len() - 1))
        }
    }
    impl Setup for Phone {
        fn loaded(&mut self, module: &str) -> Result<bool> {
            assert_eq!(module, "wmt_drv");
            Ok(self.loaded)
        }
        fn insert(&mut self, module: &str, options: &str) -> Result<()> {
            self.step(format!("{module} {options}").trim_end().to_owned())
        }
        fn firmware(&mut self) -> Result<()> {
            self.step("firmware".into())
        }
        fn launcher(&mut self) {
            let _ = self.step("launcher".into());
        }
        fn wifi(&mut self) -> Result<()> {
            self.step("wifi".into())
        }
        fn address(&mut self) -> Option<String> {
            self.address.map(str::to_owned)
        }
        fn chip(&mut self) -> Option<Vec<u8>> {
            self.chip.map(|c| c.as_bytes().to_vec())
        }
    }

    const ORDER: [&str; 8] = [
        "btif",
        "wmt_drv",
        "firmware",
        "wmt_chrdev_wifi",
        "wlan_6833_axi",
        "launcher",
        "wifi",
        "btmtk_stp bdaddr=a0:27:b6:01:02:03",
    ];

    #[test]
    fn order_and_first_failure() {
        for fail in [
            None,
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(6),
            Some(7),
        ] {
            let mut phone = Phone {
                fail,
                address: Some("a0:27:b6:01:02:03\n"),
                ..Phone::default()
            };
            // A failed launcher or Bluetooth module does not stop the start.
            let terminal = fail.is_some_and(|n| n != 5 && n != 7);
            assert_eq!(start(&mut phone).is_err(), terminal);
            let ran = if terminal { fail.unwrap() + 1 } else { 8 };
            assert_eq!(phone.steps, ORDER[..ran]);
        }
    }

    #[test]
    fn a_running_subsystem_is_left_alone() {
        let mut phone = Phone {
            loaded: true,
            ..Phone::default()
        };
        assert_eq!(start(&mut phone), Ok(()));
        assert!(phone.steps.is_empty());
    }

    #[test]
    fn a_phone_without_an_address_gets_its_own_stable_one() {
        // printf 'card\n' | sha256sum
        let made = "02:ee:5a:8a:eb:f5".to_owned();
        for address in [None, Some(""), Some("00:00:00:00:00:00\n"), Some("x y=1")] {
            let mut phone = Phone {
                address,
                chip: Some("card\n"),
                ..Phone::default()
            };
            assert_eq!(bluetooth(&mut phone), Some(made.clone()));
        }
        for chip in [None, Some("")] {
            assert_eq!(
                bluetooth(&mut Phone {
                    chip,
                    ..Phone::default()
                }),
                None
            );
        }
    }
}
