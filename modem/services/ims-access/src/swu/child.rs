// SPDX-License-Identifier: GPL-2.0-or-later
//! The CHILD_SA: ESP in tunnel mode with AES-CBC and HMAC (RFC 4303), for
//! IP only. The phone's kernel has no ESP, so this is the only copy of the
//! keys. The outer UDP socket belongs to the caller.
use super::keys::Lock;
use crate::{esp::Window, secret::Sensitive, Entropy, Error, Result};

const IPV4: u8 = 4;
const IPV6: u8 = 41;

pub(super) struct Child {
    pub(super) inbound: u32,
    pub(super) outbound: u32,
    /// Grows with every replacement of one path.
    pub(super) serial: u32,
    seal: Lock,
    open: Lock,
    sent: u32,
    window: Window,
}

impl Child {
    pub(super) fn new(inbound: u32, outbound: u32, seal: Lock, open: Lock) -> Self {
        Self {
            inbound,
            outbound,
            serial: 0,
            seal,
            open,
            sent: 0,
            window: Window::default(),
        }
    }

    /// Err after 2^32 - 1 packets. The tunnel has to be replaced then.
    pub(super) fn wrap(&mut self, packet: &[u8], entropy: &mut dyn Entropy) -> Result<Vec<u8>> {
        self.sent = self.sent.checked_add(1).ok_or(Error::Stale)?;
        let size = (packet.len() + 2).next_multiple_of(16);
        let mut body = Vec::with_capacity(size);
        body.extend_from_slice(packet);
        let pad = size - packet.len() - 2;
        body.extend((1..=pad).map(|n| n as u8));
        let old = packet.first().is_some_and(|b| b >> 4 == 4);
        body.extend_from_slice(&[pad as u8, if old { IPV4 } else { IPV6 }]);
        let mut out = Vec::with_capacity(8 + 16 + size + self.seal.tag());
        out.extend_from_slice(&self.outbound.to_be_bytes());
        out.extend_from_slice(&self.sent.to_be_bytes());
        self.seal.seal(&mut out, Sensitive::new(body), entropy)?;
        Ok(out)
    }

    /// One inner IP packet. None for everything which is not from the
    /// peer, a replay, or no IP. None of these affects the tunnel.
    pub(super) fn unwrap(&mut self, packet: &[u8]) -> Option<Sensitive> {
        let word = |at: usize| {
            packet
                .get(at..at + 4)?
                .try_into()
                .ok()
                .map(u32::from_be_bytes)
        };
        if word(0)? != self.inbound {
            return None;
        }
        let sequence = word(4)?;
        let plain = self.open.open(packet, 8)?;
        if !self.window.accept(sequence) {
            return None;
        }
        let &[ref data @ .., pad, next] = &plain[..] else {
            return None;
        };
        let end = data.len().checked_sub(usize::from(pad))?;
        // Traffic flow padding can follow the inner packet (§2.7).
        let word = |at: usize| {
            Some(usize::from(u16::from_be_bytes([
                *data.get(at)?,
                *data.get(at + 1)?,
            ])))
        };
        let size = match (next, data.first()? >> 4) {
            (IPV6, 6) => 40 + word(4)?,
            (IPV4, 4) => word(2)?,
            _ => return None,
        };
        (size <= end).then(|| Sensitive::new(data[..size].to_vec()))
    }
}
