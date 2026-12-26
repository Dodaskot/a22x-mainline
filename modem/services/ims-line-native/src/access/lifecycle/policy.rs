// SPDX-License-Identifier: GPL-2.0-or-later
//! Resolved, subscription-specific policy. The owner chooses the active
//! profile and validates its authority. There is no SIM, operator-name or
//! default-data-slot lookup here.

use super::super::Uplink;
use super::Lease;
use std::num::NonZeroU64;

/// The reporting owner identifies voice and SMS independently. A missing
/// answer, SMS or a video-only profile cannot grant an ordinary voice path.
#[derive(Clone, Copy)]
pub struct Services {
    pub mmtel: Option<bool>,
    pub smsip: Option<bool>,
}

impl Services {
    pub fn voice(self) -> bool {
        self.mmtel == Some(true)
    }
}

/// Both roaming decisions must be specific to Wi-Fi calling. The mobile
/// data roaming switch and the country of the access point are insufficient.
#[derive(Clone, Copy)]
pub enum Usage {
    Unknown,
    Home,
    Roaming {
        user_allowed: Option<bool>,
        carrier_allowed: Option<bool>,
    },
}

/// Effective Wi-Fi row of a current profile, after operator overrides. Its
/// service list describes capability and cannot prove registration.
#[derive(Clone, Copy)]
pub struct WifiProfile {
    pub ims_pdn: Option<bool>,
    pub wifi_enabled: Option<bool>,
    pub wifi_services: Services,
    pub usage: Usage,
}

impl WifiProfile {
    pub fn allows_voice(self) -> bool {
        self.ims_pdn == Some(true)
            && self.wifi_enabled == Some(true)
            && self.wifi_services.voice()
            && matches!(
                self.usage,
                Usage::Home
                    | Usage::Roaming {
                        user_allowed: Some(true),
                        carrier_allowed: Some(true)
                    }
            )
    }
}

/// Effective access reported by the registration owner. A phone can report
/// IWLAN for a call using mobile data on the other SIM. Only a confirmed
/// local Wi-Fi uplink can enter this policy. No data-SIM inference.
#[derive(Clone, Copy)]
pub enum Access {
    Wifi(Uplink),
    Cellular,
    CrossSim,
    Switching,
    Unknown,
}

/// The service set actually published for this lease, distinct from a
/// static profile, an up tunnel, a generic SIP grant or a media receipt.
#[derive(Clone, Copy)]
pub struct Publication {
    pub lease: Lease,
    pub sequence: NonZeroU64,
    pub until_ns: u64,
    pub access: Access,
    pub epdg_connected: Option<bool>,
    pub services: Services,
}

impl Publication {
    pub(super) fn current(self, lease: Lease, sequence: NonZeroU64, now: u64) -> bool {
        self.lease == lease
            && self.sequence == sequence
            && self.until_ns > now
            && self.epdg_connected == Some(true)
            && self.services.voice()
            && matches!(self.access, Access::Wifi(link) if link == lease.ticket().network())
    }
}
