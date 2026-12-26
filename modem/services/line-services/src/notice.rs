// SPDX-License-Identifier: GPL-2.0-or-later
//! Notices about one call (0x0c06, type NOTI). The numbers are those of the
//! stock `IpcRxSsInfo`, which turns them into the CSSI and CSSU codes of
//! 3GPP TS 27.007. A notice is an event of a call and never the state of a
//! service: "some forwarding is active" does not name the active rule.

pub const SUB: u8 = 0x06;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Outgoing call: the called line waits, forwards, refuses or deflects.
    PeerWaiting,
    PeerForwarded,
    PeerDeflected,
    PeerBarred,
    OwnBarred,
    HidingRefused,
    /// Outgoing call: this line itself has forwarding rules.
    OwnForwardAlways,
    OwnForwardSome,
    /// Incoming call which another line forwarded to this one.
    Forwarded,
    Deflected,
    /// The other party of a current call.
    HeldByPeer,
    ResumedByPeer,
    Conference,
    HeldEnded,
    Transferring,
    Transferred,
}

impl Kind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::PeerWaiting => "peer-waiting",
            Self::PeerForwarded => "peer-forwarded",
            Self::PeerDeflected => "peer-deflected",
            Self::PeerBarred => "peer-barred",
            Self::OwnBarred => "own-barred",
            Self::HidingRefused => "hiding-refused",
            Self::OwnForwardAlways => "own-forward-always",
            Self::OwnForwardSome => "own-forward-some",
            Self::Forwarded => "forwarded",
            Self::Deflected => "deflected",
            Self::HeldByPeer => "held-by-peer",
            Self::ResumedByPeer => "resumed-by-peer",
            Self::Conference => "conference",
            Self::HeldEnded => "held-ended",
            Self::Transferring => "transferring",
            Self::Transferred => "transferred",
        }
    }

    /// An incoming call which first rang, or would have rung, elsewhere.
    pub const fn forwarded(self) -> bool {
        matches!(self, Self::Forwarded | Self::Deflected)
    }
}

/// `None` for a code without a meaning for the user or without evidence.
pub fn parse(data: &[u8]) -> Option<Kind> {
    Some(match *data.first()? {
        0x02 => Kind::PeerWaiting,
        0x04 => Kind::PeerForwarded,
        0x05 => Kind::PeerBarred,
        0x06 | 0x0b => Kind::OwnBarred,
        0x07 => Kind::PeerDeflected,
        0x08 => Kind::HidingRefused,
        0x09 => Kind::OwnForwardAlways,
        0x0a => Kind::OwnForwardSome,
        0x33 | 0x36 => Kind::Forwarded,
        0x35 => Kind::Deflected,
        0x61 => Kind::HeldByPeer,
        0x62 => Kind::ResumedByPeer,
        0x63 => Kind::Conference,
        0x64 => Kind::HeldEnded,
        0x65 => Kind::Transferring,
        0x66 => Kind::Transferred,
        _ => return None,
    })
}
