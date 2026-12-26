use crate::{address, audio_codec, Binding, Error, Slot, RTP};
use std::net::Ipv6Addr;

/// The IP versions of the modem commands.
const V4: u8 = 1;
const V6: u8 = 2;

/// Strings supplied by the owner's already selected, verified profile.
/// No profile files or carrier table are built into this crate.
#[derive(Clone, Copy)]
pub struct Templates<'a> {
    pub call_info: &'a str,
    pub codec: &'a str,
    pub codec_nb: &'a str,
    pub dtmf: &'a str,
    pub rtcp: &'a str,
    pub rtcp_mt: &'a str,
    pub media_reset: &'a str,
    pub media_tail: &'a str,
    pub media_end: &'a str,
}

pub(crate) const fn session(slot: Slot) -> u8 {
    match slot {
        Slot::One => 0,
        Slot::Two => 8,
    }
}

fn substitute_session(slot: Slot, bytes: &mut [u8]) {
    if bytes.first() == Some(&0) {
        bytes[0] = session(slot);
    }
}

fn decode(s: &str) -> Result<Vec<u8>, Error> {
    if s.len() > 2 * u16::MAX as usize || !s.len().is_multiple_of(2) || !s.is_ascii() {
        return Err(Error::InvalidProfile);
    }
    let mut bytes = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let digit = |c: u8| (c as char).to_digit(16).ok_or(Error::InvalidProfile);
        bytes.push((digit(pair[0])? * 16 + digit(pair[1])?) as u8);
    }
    Ok(bytes)
}

fn channel<const N: usize>(text: &str, code: u16) -> Result<[u8; N], Error> {
    let prefix = text.strip_suffix("<mno>").ok_or(Error::InvalidProfile)?;
    if prefix.len() != 2 * (N - 2) || prefix.bytes().any(|c| c.is_ascii_uppercase()) {
        return Err(Error::InvalidProfile);
    }
    let mut result = [0; N];
    result[..N - 2].copy_from_slice(&decode(prefix)?);
    result[N - 2..].copy_from_slice(&code.to_le_bytes());
    Ok(result)
}

/// Address-free channel data is the only profile state needed at stop.
pub struct ChannelProfile {
    pub reset: [u8; 47],
    pub tail: [u8; 3],
    pub end: [u8; 47],
}

/// The lookup key is always the home PLMN. Missing entries use UNDEFINED (0).
pub fn channel_profile(
    templates: Templates<'_>,
    home_plmn: Option<&str>,
    carriers: &[(&str, i64)],
) -> Result<ChannelProfile, Error> {
    let code = home_plmn
        .and_then(|home| carriers.iter().find(|(plmn, _)| *plmn == home))
        .map_or(Ok(0), |(_, n)| {
            u16::try_from(*n).map_err(|_| Error::InvalidProfile)
        })?;
    Ok(ChannelProfile {
        reset: channel(templates.media_reset, code)?,
        tail: channel(templates.media_tail, code)?,
        end: channel(templates.media_end, code)?,
    })
}

/// Immutable, line-bound templates. The owner rebuilds them on card replacement.
pub struct Profile {
    pub(crate) binding: Binding,
    info: Vec<u8>,
    local_at: usize,
    codec: Vec<u8>,
    codec_nb: Vec<u8>,
    dtmf: Vec<u8>,
    rtcp: Vec<u8>,
    rtcp_mt: Vec<u8>,
    bandwidth_at: usize,
    pub(crate) channel: ChannelProfile,
}

impl Profile {
    pub fn from_hex(
        binding: Binding,
        templates: Templates<'_>,
        home_plmn: Option<&str>,
        carriers: &[(&str, i64)],
    ) -> Result<Self, Error> {
        if binding.generation == 0 {
            return Err(Error::Stale);
        }
        let (before, after) = templates
            .call_info
            .split_once("<local>")
            .ok_or(Error::InvalidProfile)?;
        let mut info = decode(before)?;
        let local_at = info.len();
        info.extend_from_slice(&[0; 16]);
        info.extend_from_slice(&decode(after)?);
        let codec = decode(templates.codec)?;
        let codec_nb = decode(templates.codec_nb)?;
        let dtmf = decode(templates.dtmf)?;
        let rtcp = decode(templates.rtcp)?;
        let rtcp_mt = decode(templates.rtcp_mt)?;
        let bandwidth_at = rtcp
            .windows(8)
            .position(|w| w == [0x91, 5, 0, 0, 0xdb, 1, 0, 0])
            .ok_or(Error::InvalidProfile)?;
        if codec.len() < 29
            || codec_nb.len() < 29
            || dtmf.is_empty()
            || rtcp_mt.len() < bandwidth_at + 8
            || info.len() > u16::MAX as usize
        {
            return Err(Error::InvalidProfile);
        }
        let mut channel = channel_profile(templates, home_plmn, carriers)?;
        substitute_session(binding.slot, &mut channel.reset);
        substitute_session(binding.slot, &mut channel.end);
        Ok(Self {
            binding,
            info,
            local_at,
            codec,
            codec_nb,
            dtmf,
            rtcp,
            rtcp_mt,
            bandwidth_at,
            channel,
        })
    }

    pub(crate) fn call_info(&self, local: Ipv6Addr) -> Vec<u8> {
        let mut info = self.info.clone();
        // Stock (OemIPCHandler::ImsSetPdnIp) has the version in front, 1 or
        // 2, and leaves the rest of the field zero behind an IPv4 address.
        let field = &mut info[self.local_at..self.local_at + 16];
        match address::ipv4(local) {
            Some(v4) => {
                field[..4].copy_from_slice(&v4.octets());
                if let Some(version) = self.local_at.checked_sub(1) {
                    info[version] = V4;
                }
            }
            None => field.copy_from_slice(&local.octets()),
        }
        info
    }

    pub(crate) fn endpoint(
        &self,
        local: Ipv6Addr,
        remote: (Ipv6Addr, u16),
    ) -> Result<Vec<u8>, Error> {
        let (peer, port) = remote;
        if !(1..=65534).contains(&port) {
            return Err(Error::InvalidPort);
        }
        // The channel takes one version for both ends.
        if !address::same_version(local, peer) {
            return Err(Error::InvalidAddress);
        }
        // Without the version of the template there is no way to change it.
        let version = self.info[..self.local_at].last();
        if address::ipv4(local).is_some() && version != Some(&V6) {
            return Err(Error::InvalidProfile);
        }
        let mut data = Vec::with_capacity(47);
        data.extend_from_slice(&[session(self.binding.slot), 3]);
        for p in [RTP + 1, port + 1, RTP, port] {
            data.extend_from_slice(&p.to_le_bytes());
        }
        for ip in [peer, local] {
            // As OemIPCHandler::ImsSetChannel packs it.
            match address::ipv4(ip) {
                Some(v4) => {
                    data.push(V4);
                    data.extend_from_slice(&v4.octets());
                    data.extend_from_slice(&[0; 12]);
                }
                None => {
                    data.push(V6);
                    data.extend_from_slice(&ip.octets());
                }
            }
        }
        data.extend_from_slice(&self.channel.tail);
        Ok(data)
    }

    pub(crate) fn default_end(&self) -> [u8; 47] {
        let mut end = self.channel.end;
        end[45..].fill(0);
        end
    }

    pub(crate) fn defaults(&self) -> MediaParameters {
        MediaParameters {
            selection: None,
            codec: self.codec.clone(),
            dtmf: self.dtmf.clone(),
            rtcp: self.rtcp.clone(),
        }
        .with_session(self.binding.slot)
    }
}

/// The negotiated part of the call state. No peer or subscriber data is retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub payload: u8,
    pub rate: u16,
    pub mode_mask: u16,
    pub event: Option<u8>,
}

pub struct MediaParameters {
    pub selection: Option<Selection>,
    pub codec: Vec<u8>,
    pub dtmf: Vec<u8>,
    pub rtcp: Vec<u8>,
}

impl MediaParameters {
    fn with_session(mut self, slot: Slot) -> Self {
        for bytes in [&mut self.codec, &mut self.dtmf, &mut self.rtcp] {
            substitute_session(slot, bytes);
        }
        self
    }
}

pub(crate) fn mode_mask(fmtp: Option<&str>, wideband: bool) -> Result<u16, Error> {
    let max = if wideband { 8 } else { 7 };
    let text = fmtp.unwrap_or_default();
    let modes = text.match_indices("mode-set=").find_map(|(i, pattern)| {
        let tail = &text[i + pattern.len()..];
        let n = tail
            .bytes()
            .take_while(|c| c.is_ascii_digit() || *c == b',')
            .count();
        (n > 0).then_some(&tail[..n])
    });
    let Some(modes) = modes else {
        return Ok(if wideband { 0x1ff } else { 0xff });
    };
    let mut mask = 0;
    for mode in modes.split(',') {
        match mode.as_bytes() {
            [digit] if (b'0'..=b'0' + max).contains(digit) => mask |= 1 << (digit - b'0'),
            _ => return Err(Error::UnsupportedMode),
        }
    }
    Ok(mask)
}

fn bandwidth(body: &str, prefix: &str) -> Option<u32> {
    let digits = body.lines().find_map(|line| {
        let tail = line.strip_prefix(prefix)?;
        let n = tail.bytes().take_while(u8::is_ascii_digit).count();
        (n > 0).then_some(&tail[..n])
    })?;
    if digits.len() > 10 {
        return None;
    }
    digits.parse().ok()
}

/// The part of an SDP body that decides how the modem channel is set up.
/// Equal selections and an equal endpoint need no new channel.
pub fn selection(body: &str) -> Result<Selection, Error> {
    let chosen = audio_codec(body)?;
    let payload = chosen.pt.parse().map_err(|_| Error::UnsupportedCodec)?;
    let event = chosen
        .dtmf
        .map(str::parse::<u8>)
        .transpose()
        .map_err(|_| Error::UnsupportedCodec)?;
    Ok(Selection {
        payload,
        rate: chosen.rate,
        mode_mask: mode_mask(chosen.fmtp, chosen.rate == 16000)?,
        event,
    })
}

/// Map the selected speech payload, mode set, same-rate telephone events and
/// optional RS/RR bandwidths into a fresh per-session parameter set.
pub fn negotiated(profile: &Profile, body: &str, incoming: bool) -> Result<MediaParameters, Error> {
    let chosen = audio_codec(body)?;
    let wideband = chosen.rate == 16000;
    let selection = selection(body)?;
    let Selection {
        payload,
        mode_mask,
        event,
        ..
    } = selection;
    let mut codec = if wideband {
        &profile.codec
    } else {
        &profile.codec_nb
    }
    .clone();
    codec[6] = payload;
    codec[28] = payload;
    codec[26..28].copy_from_slice(&mode_mask.to_le_bytes());
    let dtmf = match event {
        Some(id) => {
            let [lo, hi] = chosen.rate.to_le_bytes();
            vec![0, id, 0, lo, hi, id]
        }
        None => profile.dtmf.clone(),
    };
    let mut rtcp = if incoming {
        &profile.rtcp_mt
    } else {
        &profile.rtcp
    }
    .clone();
    for (delta, prefix) in [(0, "b=RS:"), (4, "b=RR:")] {
        if let Some(value) = bandwidth(body, prefix) {
            let at = profile.bandwidth_at + delta;
            rtcp[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    Ok(MediaParameters {
        selection: Some(selection),
        codec,
        dtmf,
        rtcp,
    }
    .with_session(profile.binding.slot))
}
