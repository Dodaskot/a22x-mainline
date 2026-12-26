use super::{Address, Error, Id};
use core::fmt;

/// Bluetooth Hands-Free role advertised by the remote device.
pub const HFP_HF: &str = "0000111e-0000-1000-8000-00805f9b34fb";
pub const HFP_PROBE_MS: u32 = 1_000;
pub const HFP_RESCAN_NS: u64 = 3_000_000_000;
/// Longer than the helper needs for the whole way: 12.5 s until the headset has
/// left its music, 4.5 s until its link carries sound, and the handover.
const BT_TIMEOUT_NS: u64 = 20_000_000_000;

pub fn hands_free(connected: bool, uuids: &[&str]) -> bool {
    connected && uuids.iter().any(|u| u.eq_ignore_ascii_case(HFP_HF))
}

#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Properties {
    pub speaker: bool,
    pub mute: bool,
    pub bluetooth_requested: bool,
    pub bluetooth_active: bool,
    pub bluetooth_blocked: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Route {
    Earpiece,
    Speaker,
    Bluetooth,
}

/// File body for atomic publication. None at the effect boundary means unlink.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Control {
    pub route: Route,
    pub mute: bool,
    pub bt: Option<u64>,
    pub bt_release: Option<u64>,
    /// Only with bt: the headset the person chose among several.
    pub headset: Option<Address>,
}

impl fmt::Display for Control {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let route = match self.route {
            Route::Earpiece => "earpiece",
            Route::Speaker => "speaker",
            Route::Bluetooth => "bluetooth",
        };
        writeln!(out, "route={route}")?;
        writeln!(out, "mute={}", self.mute as u8)?;
        if let Some(token) = self.bt {
            writeln!(out, "bt={token}")?;
            if let Some(address) = self.headset {
                writeln!(out, "headset={address}")?;
            }
        } else if let Some(token) = self.bt_release {
            writeln!(out, "bt_release={token}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) enum Bluetooth {
    #[default]
    Local,
    Requested {
        token: u64,
        call: Id,
        since: u64,
        active: bool,
    },
    Releasing {
        token: u64,
        since: u64,
        confirming: bool,
    },
    /// Nobody has said that the voice is at the phone again. The helper which
    /// had it goes, and the next one cleans up and says so for this token.
    Blocked { token: u64 },
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct Mixer {
    pub speaker: bool,
    pub mute: bool,
    pub bt: Bluetooth,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Poll {
    None,
    Clear,
    Confirm,
}

impl Mixer {
    pub fn properties(self) -> Properties {
        use Bluetooth::*;
        Properties {
            speaker: self.speaker,
            mute: self.mute,
            bluetooth_requested: matches!(self.bt, Requested { .. }),
            bluetooth_active: matches!(self.bt, Requested { active: true, .. }),
            bluetooth_blocked: matches!(self.bt, Blocked { .. }),
        }
    }

    /// A peer that holds the call silences the microphone in the file only.
    /// The user's own choice stays in the properties and returns with it.
    pub fn control(self, peer_hold: bool) -> Option<Control> {
        let mute = self.mute || peer_hold;
        use Bluetooth::*;
        let (bt, bt_release) = match self.bt {
            Requested { token, .. } => (Some(token), None),
            Releasing {
                token,
                confirming: true,
                ..
            } => (None, Some(token)),
            _ => (None, None),
        };
        let route = if self.speaker {
            Route::Speaker
        } else if bt.is_some() {
            Route::Bluetooth
        } else if mute || bt_release.is_some() {
            Route::Earpiece
        } else {
            return None;
        };
        Some(Control {
            route,
            mute,
            bt,
            bt_release,
            headset: None,
        })
    }

    pub fn release(&mut self, now: u64) {
        if let Bluetooth::Requested { token, .. } = self.bt {
            self.bt = Bluetooth::Releasing {
                token,
                since: now,
                confirming: false,
            };
        }
    }

    pub fn deadline(self) -> Option<u64> {
        use Bluetooth::*;
        let since = match self.bt {
            Requested {
                since,
                active: false,
                ..
            }
            | Releasing { since, .. } => since,
            _ => return None,
        };
        // Elapsed must be greater than the limit, not equal.
        since.checked_add(BT_TIMEOUT_NS + 1)
    }

    pub fn poll(&mut self, now: u64, status: Option<&str>, exited: bool) -> Poll {
        use Bluetooth::*;
        let (token, since) = match self.bt {
            Requested { token, since, .. } | Releasing { token, since, .. } => (token, since),
            Blocked { token } => (token, now),
            Local => return Poll::None,
        };
        let value = status.and_then(|s| ack(token, s).ok());
        let expired = now.saturating_sub(since) > BT_TIMEOUT_NS;
        if value == Some("reverted") {
            self.bt = Local;
            return Poll::Clear;
        }
        if matches!(self.bt, Blocked { .. }) {
            return Poll::None;
        }
        // A dead owner cannot confirm local routing by its exit alone.
        if exited || value == Some("blocked") || (matches!(self.bt, Releasing { .. }) && expired) {
            self.bt = Blocked { token };
            return Poll::Clear;
        }
        if let Requested { active, .. } = &mut self.bt {
            if value == Some("active") {
                *active = true;
                return Poll::None;
            }
            if expired {
                self.release(now);
            }
        }
        // Both controller edges can precede the helper's first read.
        if let Releasing {
            confirming: false, ..
        } = self.bt
        {
            return Poll::Confirm;
        }
        Poll::None
    }

    pub fn confirming(mut self) -> Self {
        if let Bluetooth::Releasing { confirming, .. } = &mut self.bt {
            *confirming = true;
        }
        self
    }
}

// Require the canonical token, exactly one space and one complete word.
// Malformed and missing inputs cannot prove either activation or release.
fn ack(token: u64, input: &str) -> Result<&str, Error> {
    let (raw, word) = input.trim().split_once(' ').ok_or(Error::Protocol)?;
    if raw.starts_with('0') || raw.starts_with('+') || raw.parse::<u64>() != Ok(token) {
        return Err(Error::Protocol);
    }
    Ok(word)
}
