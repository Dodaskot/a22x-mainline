//! The headsets a person can choose between (AUDIO-05, AUDIO-20).
use core::fmt;

/// The Bluetooth address. It tells two headsets of the same name apart and
/// stays the same after a reconnection. Never log it.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Address(pub [u8; 6]);

impl Address {
    /// The form BlueZ and PipeWire use, AA:BB:CC:DD:EE:FF.
    pub fn parse(text: &str) -> Option<Self> {
        let mut out = [0; 6];
        let mut parts = text.split(':');
        for byte in &mut out {
            let part = parts.next()?;
            if part.len() != 2 || !part.bytes().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            *byte = u8::from_str_radix(part, 16).ok()?;
        }
        parts.next().is_none().then_some(Self(out))
    }
}
impl fmt::Display for Address {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, byte) in self.0.iter().enumerate() {
            write!(out, "{}{byte:02X}", if i == 0 { "" } else { ":" })?;
        }
        Ok(())
    }
}
impl fmt::Debug for Address {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("Address(..)")
    }
}

/// Class of Device: major class "wearable", minor class "wrist watch".
pub fn is_watch(class: u32) -> bool {
    (class >> 8) & 0x1f == 7 && (class >> 2) & 0x3f == 1
}

/// A connected device which offers the Hands-Free role.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Headset {
    pub address: Address,
    pub name: String,
    /// A watch takes the voice only when the person chooses it.
    pub watch: bool,
}

/// The one the voice goes to: the choice of the person while it is there,
/// or the only headset. Several without a choice have no answer here.
pub fn target(list: &[Headset], chosen: Option<Address>) -> Option<Address> {
    if let Some(h) = list.iter().find(|h| Some(h.address) == chosen) {
        return Some(h.address);
    }
    let mut own = list.iter().filter(|h| !h.watch);
    own.next()
        .filter(|_| own.next().is_none())
        .map(|h| h.address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_has_one_form() {
        let a = Address::parse("aA:0b:cC:01:02:fF").unwrap();
        assert_eq!(a.to_string(), "AA:0B:CC:01:02:FF");
        assert_eq!(format!("{a:?}"), "Address(..)");
        for bad in [
            "",
            "AA:BB:CC:DD:EE",
            "AA:BB:CC:DD:EE:FF:00",
            "AA_BB_CC_DD_EE_FF",
            "+A:BB:CC:DD:EE:FF",
            "A:BB:CC:DD:EE:FF",
        ] {
            assert_eq!(Address::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_choice_wins_while_it_is_connected_and_a_watch_is_never_guessed() {
        assert!(is_watch(0x24_0704) && !is_watch(0x24_0404) && !is_watch(0x24_0708));
        let item = |n, watch| Headset {
            address: Address([n; 6]),
            name: "Same".into(),
            watch,
        };
        let (a, b, w) = (item(1, false), item(2, false), item(3, true));
        let of = |h: &Headset| Some(h.address);
        assert_eq!(target(&[], of(&a)), None);
        assert_eq!(target(std::slice::from_ref(&w), None), None);
        assert_eq!(target(std::slice::from_ref(&w), of(&w)), of(&w));
        assert_eq!(target(&[w.clone(), a.clone()], None), of(&a));
        let all = [a.clone(), b.clone(), w];
        assert_eq!(target(&all, None), None);
        assert_eq!(target(&all, of(&b)), of(&b));
        // The chosen one left. The remaining one is no guess.
        assert_eq!(target(std::slice::from_ref(&a), of(&b)), of(&a));
    }
}
