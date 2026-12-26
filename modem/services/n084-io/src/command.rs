// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Error, Slot};

#[path = "command/ims.rs"]
mod ims;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Power {
    On,
    Off,
}

/// The four choices which the settings offer, with the modem's own codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Networks {
    Only2g,
    Upto3g,
    Upto4g,
    Upto5g,
}

impl Networks {
    /// ModemManager's mask of allowed modes.
    pub fn from_mask(mask: u32) -> Option<Self> {
        Some(match mask {
            0x02 => Self::Only2g,
            0x06 => Self::Upto3g,
            0x0e => Self::Upto4g,
            0x1e => Self::Upto5g,
            _ => return None,
        })
    }

    pub fn mask(self) -> u32 {
        match self {
            Self::Only2g => 0x02,
            Self::Upto3g => 0x06,
            Self::Upto4g => 0x0e,
            Self::Upto5g => 0x1e,
        }
    }

    /// The byte of 080A, in a command as in an answer.
    pub fn code(self) -> u8 {
        [0x01, 0x03, 0x0b, 0x4b][self as usize]
    }
}

/// Only MM constructs these from admitted engine intents. There is deliberately
/// no text-command variant and no Debug or serialization of subscriber content.
pub enum Command<'a> {
    VoiceStart {
        number: &'a str,
    },
    /// The same command with the kind of a call for help, for a line without
    /// a network of its own. The modem looks for any cell which takes it.
    VoiceHelp {
        number: &'a str,
        service: HelpService,
    },
    VoiceAnswer,
    VoiceHangup,
    VoiceList,
    VoiceManage(&'a [u8; 85]),
    /// ASCII 0-9, *, #, A-D.
    ToneStart(u8),
    ToneStop,
    /// ASCII as for ToneStart. The encoder converts this to an event index.
    ImsTone(u8),
    /// IMS call-control SET operations from a bound ims-call-out plan.
    /// Media templates must originate from MM's verified local profile.
    /// Publishing the list is different from querying it with VoiceList.
    ImsCallList(&'a [u8]),
    ImsChannel(&'a [u8; 47]),
    ImsCodec(&'a [u8]),
    ImsMedia(&'a [u8; 4]),
    /// Configure telephone events. ImsTone sends a single keypad event.
    ImsDtmf(&'a [u8]),
    ImsRtcp(&'a [u8]),
    ImsCallInfo(&'a [u8]),
    ImsRegistration(&'a [u8; 6]),
    ImsNetwork(&'a [u8; 2]),
    ImsTimestamp(&'a [u8; 10]),
    /// The one IMS notification (type 05).
    ImsStatus(&'a [u8; 1]),
    ImsActivity(&'a [u8; 1]),
    ImsAccess(&'a [u8; 3]),
    /// Read-only queries of the in-process IMS registration owner. Their
    /// answers appear only in the module's root-only reply ring.
    ImsSubscriber,
    /// The module observes this reply on the first port only, for both SIMs.
    ImsEquipment,
    ImsCell,
    /// One read of a SIM file (IPC SEC RSIM ACCESS GET), in the stock RIL's
    /// layout. Only READ BINARY, READ RECORD and GET RESPONSE: nothing that
    /// writes the SIM is representable. The answer is in the reply ring.
    SimRead(&'a [u8; SIM_READ]),
    /// AUTHENTICATE on the SIM, with the network's RAND and AUTN.
    ImsAuthenticate {
        rand: &'a [u8; 16],
        autn: &'a [u8; 16],
    },
    SmsLookup,
    SmsSubmit {
        centre: &'a [u8],
        tpdu: &'a [u8],
        part: u8,
        total: u8,
    },
    Ussd(&'a [u8; 185]),
    /// Read one supplementary service of the line: call waiting (01), caller
    /// id (02) or call forwarding (05), always for voice.
    LineServiceGet {
        sub: u8,
        body: &'a [u8],
    },
    /// Change call waiting or one forwarding rule for voice. The owner needs
    /// a separate permission and a confirmed reading before it builds one.
    LineServiceSet {
        sub: u8,
        body: &'a [u8],
    },
    Radio(Power),
    /// Query the bound slot's current network mode. MM still needs a separate reply.
    ModeGet,
    /// Query the separate NR policy. This is not a registration indication.
    NrConfigGet,
    /// Choose the networks of the bound slot. The modem keeps the choice only
    /// until it restarts. An independent ModeGet has to confirm it.
    ModeSet(Networks),
    /// Only inside the authorized HOME callback, with a separate request fd.
    HomeBegin(&'a [u8; 168]),
    /// Only a diagnostic read for the current SIM2 card, on sim2_settings_v1.
    SecondaryQuery(&'a [u8; 56]),
    /// Only the anonymous dual-stack body borrowed from the authorized permit.
    InitialSubmit(&'a [u8; 320]),
    /// Only for a freshly admitted SIM2 iface::Intent with Action::Define.
    Ims2Define,
    /// Requires a separate SIM2 iface::Intent with Action::Activate.
    Ims2Activate,
    /// Close the IMS session of this SIM, one which carries nothing.
    ImsClose,
}

/// The service of TS 24.008, 10.5.4.33. Without one the network connects its
/// ordinary emergency centre.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum HelpService {
    Any = 0,
    Police = 1,
}

/// Command, a reserved zero, AID length, 16 bytes of AID, file id (little
/// endian), path length in file ids, 12 bytes of path, P1, P2, P3.
pub const SIM_READ: usize = 37;

fn valid_sim_read(body: &[u8; SIM_READ]) -> bool {
    let (aid, path) = (usize::from(body[2]), usize::from(body[21]));
    matches!(body[0], 0xb0 | 0xb2 | 0xc0)
        && body[1] == 0
        && aid <= 16
        && body[3 + aid..19].iter().all(|&b| b == 0)
        && (1..=6).contains(&path)
        && body[22 + 2 * path..34].iter().all(|&b| b == 0)
        // Every path starts at the master file.
        && body[22..24] == [0x00, 0x3f]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Service {
    Messages,
    Calls,
}

/// See `Io::control`.
pub enum Control<'a> {
    /// IPC_SEC_PIN_STATUS of the first card: type, two lengths, two codes.
    Pin(&'a [u8; 19]),
    Radio(Slot, Power),
    Networks(Slot, Networks),
    /// What networks the modem holds for this SIM, see net_mode1_v1.
    ReadNetworks(Slot),
    /// "Ready for messages" and "calls are not barred" of the second SIM.
    /// The module sends both for the first one only.
    SecondService(Service),
    /// SIM2's own identity, to find the profile kept for this card.
    SecondIdentity,
    /// The IMS session of this SIM has no address, or nobody answers there.
    ImsClose(Slot),
    /// The same of the first SIM, for its profile before its radio goes on.
    FirstIdentity,
    /// The LTE profile of the second SIM, before its radio goes on.
    SecondAttach(&'a [u8; 320]),
    /// The LTE profile of the first SIM, after its access point changed.
    Attach(&'a [u8; 320]),
}

impl Command<'_> {
    pub(super) fn profile_on_calls(&self) -> bool {
        matches!(
            self,
            Self::InitialSubmit(_) | Self::Ims2Define | Self::Ims2Activate
        )
    }
}

// D18 ims2_iface. The second SIM's IMS context is fixed. Neither its CID
// nor any payload byte is supplied by the caller.
const IMS2_CID: u8 = 6;
const IMS2_DEFINE: [u8; 142] = {
    let mut body = [0; 142];
    body[0] = 1;
    body[1] = IMS2_CID;
    body[2] = 6;
    body[3] = b'I';
    body[4] = b'M';
    body[5] = b'S';
    body[126] = 3;
    body
};
const IMS2_ACTIVATE: [u8; 241] = {
    let mut body = [0; 241];
    body[0] = 3;
    body[1] = IMS2_CID;
    body
};

/// The module opens the session of SIM1 under this number.
const IMS1_CID: u8 = 3;

const fn ims_close(cid: u8) -> [u8; 241] {
    let mut body = [0; 241];
    body[1] = cid;
    body
}

const TONES: &[u8] = b"0123456789*#ABCD";
const INVALID: Error = Error::InvalidArgs;

// Preserve the exact SMS-SUBMIT subset produced by native/src/sms_submit.rs.
// An untyped body must not change the message type, destination length,
// part order, user data length, or the presence of the concatenation header.
fn valid_submit(tpdu: &[u8], part: u8, total: u8) -> bool {
    let &[flags, 0, digits @ 1..=20, 0x81 | 0x91, ref rest @ ..] = tpdu else {
        return false;
    };
    if flags & !0x70 != 1 || part == 0 || part > total || (flags & 0x40 != 0) != (total > 1) {
        return false;
    }
    let Some((address, rest)) = rest.split_at_checked(usize::from(digits).div_ceil(2)) else {
        return false;
    };
    for (i, &pair) in address.iter().enumerate() {
        let filler = i * 2 + 1 == usize::from(digits);
        if pair & 15 > 9
            || (if filler {
                pair >> 4 != 15
            } else {
                pair >> 4 > 9
            })
        {
            return false;
        }
    }
    let [0, dcs @ (0 | 8), rest @ ..] = rest else {
        return false;
    };
    let Some((&length, body)) = rest
        .get(usize::from(flags & 0x10 != 0)..)
        .and_then(|s| s.split_first())
    else {
        return false;
    };
    let size = usize::from(length);
    let expected = if *dcs == 0 {
        (size * 7).div_ceil(8)
    } else {
        if size % 2 != 0 {
            return false;
        }
        size
    };
    if expected == 0 || expected > 140 || body.len() != expected {
        return false;
    }
    total == 1
        || (size > if *dcs == 0 { 7 } else { 6 }
            && matches!(body, [5, 0, 3, _, n, p, ..] if *n == total && *p == part))
}

fn valid_ussd(frame: &[u8; 185]) -> bool {
    match frame[0] {
        1 | 2 => {
            frame[1] == 15
                && (1..=160).contains(&frame[2])
                && frame[3 + usize::from(frame[2])..].iter().all(|&b| b == 0)
        }
        3 => frame[1..].iter().all(|&b| b == 0),
        _ => false,
    }
}

/// Bodies of the stock RIL's IpcTxSsGet*, for the voice class (0x11) only.
fn valid_service_get(sub: u8, body: &[u8]) -> bool {
    matches!(
        (sub, body),
        (0x01, [0x11]) | (0x02, [1 | 2]) | (0x05, [1..=4, 0x11])
    )
}

/// IpcTxSsSetCallWaiting and IpcTxSsSetCallForward. Barring, passwords, other
/// classes, "all reasons" and erasing a rule are not representable.
fn valid_service_set(sub: u8, body: &[u8]) -> bool {
    match (sub, body) {
        (0x01, [0x11, 3 | 4]) => true,
        (0x05, [4, 1..=4, 0x11, rest @ ..]) => rest.len() == 85 && rest.iter().all(|&b| b == 0),
        (0x05, [1, reason @ 1..=4, 0x11, seconds, length, kind, number @ ..]) => {
            let size = usize::from(*length);
            number.len() == 82
                && (4..=21).contains(&size)
                && number[size..].iter().all(|&b| b == 0)
                && match (*kind, number[0]) {
                    (0x91, b'+') => number[1..size].iter().all(u8::is_ascii_digit),
                    (0x81, _) => number[..size].iter().all(u8::is_ascii_digit),
                    _ => false,
                }
                && if *reason == 3 {
                    matches!(seconds, 5 | 10 | 15 | 20 | 25 | 30)
                } else {
                    *seconds == 0
                }
        }
        _ => false,
    }
}

// The owner has rechecked the SIM2 READY witness and reserved this attempt.
// The n086 submission window is independent of the four-second reply window.
pub(super) fn validate_secondary(slot: Slot, now_ns: u64, packet: &[u8; 56]) -> Result<u64, Error> {
    let mut words = [0; 7];
    for (word, octets) in words.iter_mut().zip(packet.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*octets);
    }
    let [version, run, epoch, event, issued, op, based] = words;
    if slot != Slot::Two
        || version != 1
        || [run, epoch, event, issued]
            .into_iter()
            .any(|id| id == 0 || id == u64::MAX)
        || !matches!(op, 1..=3)
        || based != 0
    {
        return Err(INVALID);
    }
    if now_ns.checked_sub(issued).ok_or(Error::Stale)? >= 500_000_000 {
        return Err(Error::Timeout);
    }
    Ok(issued)
}

// The HOME callback has already rechecked the source records and the claim.
// Validate the full little-endian envelope against this dispatch before it
// can reach the dedicated request node. Never turn this packet into text.
pub(super) fn validate_home(slot: Slot, now_ns: u64, packet: &[u8; 168]) -> Result<(), Error> {
    let mut words = [0; 21];
    for (word, octets) in words.iter_mut().zip(packet.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*octets);
    }
    let [version, channel, run, source, control, head, issued, until, ps, ..] = words;
    if version != 1
        || channel != if slot == Slot::One { 193 } else { 195 }
        || (run / 1_000_000) as u32 == 0
        || source == 0
        || run.max(source) > issued
        || !(1..u64::from(u32::MAX)).contains(&control)
        || head >= u64::from(u32::MAX - 1)
        || issued.checked_add(100_000_000) != Some(until)
        // The kernel compares it with the last report, registered or not.
        || ps > 6
    {
        return Err(INVALID);
    }
    for (i, &[epoch, boundary, event, stamp, status, serial]) in
        words[9..].as_chunks::<6>().0.iter().enumerate()
    {
        if epoch == 0
            || epoch > boundary
            || boundary > event
            || event == u64::MAX
            // The chosen PS observation must be newer than its card event.
            || (i == slot as usize && event == u64::MAX - 1)
            || !(run..=issued).contains(&stamp)
            || !matches!(status, 2 | 3 | 5)
            || (status != 2 && (i == slot as usize || event != boundary))
            || serial >= u64::MAX - 1
        {
            return Err(INVALID);
        }
    }
    if now_ns < issued {
        return Err(Error::Stale);
    }
    if now_ns >= until {
        return Err(Error::Timeout);
    }
    Ok(())
}

/// Anonymous public readback can contain upper-case ASCII. Keep the
/// original bytes for equality, including their case.
pub fn observable_apn(name: &[u8]) -> bool {
    (1..=99).contains(&name.len())
        && name.split(|&b| b == b'.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with(b"-")
                && !label.ends_with(b"-")
                && label
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        })
}

pub(super) fn canonical_apn(name: &[u8]) -> bool {
    observable_apn(name) && !name.iter().any(u8::is_ascii_uppercase)
}

// Exact apn-core::initial_profile layout. The selected name is canonical
// lower-case ASCII and every byte outside the defined fields stays zero.
fn valid_initial(body: &[u8; 320]) -> bool {
    let field = &body[4..105];
    let Some(end) = field.iter().position(|&b| b == 0) else {
        return false;
    };
    body[..4] == [1, 1, 0, 0]
        && body[105..111] == [21, 0, 0, 0, 6, 2]
        && body[111..].iter().all(|&b| b == 0)
        && field[end..].iter().all(|&b| b == 0)
        && canonical_apn(&field[..end])
}

// Longest possible calls envelope. Only the initialized prefix leaves this
// stack frame and no frame survives a submit call.
const CAPACITY: usize = b"raw1 0d2503".len() + 2 * 320;
pub(super) struct Frame {
    data: [u8; CAPACITY],
    size: usize,
}

impl Default for Frame {
    fn default() -> Self {
        Self {
            data: [0; CAPACITY],
            size: 0,
        }
    }
}

impl Drop for Frame {
    // Numbers, texts and SIM codes must not stay in freed memory.
    fn drop(&mut self) {
        self.data.fill(0);
        std::hint::black_box(&self.data);
    }
}

fn valid_pin(body: &[u8; 19]) -> bool {
    let [3, a, b, rest @ ..] = body else {
        return false;
    };
    let code = |part: &[u8], size: u8| {
        part.iter().enumerate().all(|(i, &c)| {
            if i < usize::from(size) {
                c.is_ascii_digit()
            } else {
                c == 0
            }
        })
    };
    // A PIN alone, or the eight digits of a PUK with a new PIN.
    (matches!((a, b), (4..=8, 0)) || matches!((a, b), (8, 4..=8)))
        && code(&rest[..8], *a)
        && code(&rest[8..], *b)
}

impl Frame {
    pub fn control(request: Control<'_>) -> Result<Self, Error> {
        let slot = match request {
            Control::Pin(_) | Control::Attach(_) | Control::FirstIdentity => Slot::One,
            Control::Radio(slot, _)
            | Control::Networks(slot, _)
            | Control::ReadNetworks(slot)
            | Control::ImsClose(slot) => slot,
            Control::SecondService(_) | Control::SecondIdentity | Control::SecondAttach(_) => {
                Slot::Two
            }
        };
        let command = match request {
            Control::Pin(body) => {
                if !valid_pin(body) {
                    return Err(INVALID);
                }
                let mut out = Self::default();
                out.put(b"raw 050103")?;
                out.hex(body)?;
                return Ok(out);
            }
            Control::SecondService(service) => {
                let mut out = Self::default();
                out.put(match service {
                    Service::Messages => b"raw1 040703".as_slice(),
                    Service::Calls => b"raw1 02180300",
                })?;
                return Ok(out);
            }
            Control::Radio(_, power) => Command::Radio(power),
            Control::Networks(_, networks) => Command::ModeSet(networks),
            Control::ReadNetworks(_) => Command::ModeGet,
            Control::SecondIdentity | Control::FirstIdentity => Command::ImsSubscriber,
            Control::ImsClose(_) => Command::ImsClose,
            Control::Attach(body) | Control::SecondAttach(body) => Command::InitialSubmit(body),
        };
        Self::encode(slot, command)
    }

    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.size]
    }

    fn put(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.data[self.size..]
            .get_mut(..bytes.len())
            .ok_or(INVALID)?
            .copy_from_slice(bytes);
        self.size += bytes.len();
        Ok(())
    }

    fn hex(&mut self, bytes: &[u8]) -> Result<(), Error> {
        const DIGITS: &[u8] = b"0123456789abcdef";
        for &byte in bytes {
            self.put(&[
                DIGITS[usize::from(byte >> 4)],
                DIGITS[usize::from(byte & 15)],
            ])?;
        }
        Ok(())
    }

    pub fn ack(mut sequence: u32) -> Self {
        let mut frame = Self::default();
        loop {
            frame.data[frame.size] = b'0' + (sequence % 10) as u8;
            frame.size += 1;
            sequence /= 10;
            if sequence == 0 {
                break;
            }
        }
        frame.data[..frame.size].reverse();
        frame.data[frame.size] = b'\n';
        frame.size += 1;
        frame
    }

    pub fn encode(slot: Slot, op: Command<'_>) -> Result<Self, Error> {
        let mut out = Self::default();
        let second = slot == Slot::Two && !matches!(op, Command::ImsEquipment);
        if !matches!(
            op,
            Command::VoiceStart { .. } | Command::VoiceAnswer | Command::VoiceHangup
        ) {
            out.put(if second { b"raw1 " } else { b"raw " })?;
        }
        match op {
            Command::VoiceStart { number } => {
                let digits = number.strip_prefix('+').unwrap_or(number).as_bytes();
                if !(1..=80).contains(&digits.len())
                    || !digits
                        .iter()
                        .all(|c| c.is_ascii_digit() || matches!(c, b'*' | b'#'))
                {
                    return Err(INVALID);
                }
                out.put(if second { b"dial1 " } else { b"dial " })?;
                out.put(number.as_bytes())?;
            }
            Command::VoiceHelp { number, service } => {
                if !(2..=6).contains(&number.len())
                    || !number.bytes().all(|c| c.is_ascii_digit())
                {
                    return Err(INVALID);
                }
                // Kind, privacy, length, type of the number, the number in 82
                // places, and in the last byte who is called.
                let mut body = [0; 92];
                body[1] = 7;
                body[3] = number.len() as u8;
                body[4] = 0x21;
                body[5..5 + number.len()].copy_from_slice(number.as_bytes());
                body[91] = service as u8;
                out.put(b"020101")?;
                out.hex(&body)?;
            }
            Command::VoiceAnswer => out.put(if second { b"answer1" } else { b"answer" })?,
            Command::VoiceHangup => out.put(if second { b"hangup1" } else { b"hangup" })?,
            Command::VoiceList => out.put(b"020602")?,
            Command::VoiceManage(body) => {
                if !matches!((body[0], body[1]), (1 | 2 | 4, 255) | (3, 0..=254))
                    || body[2..].iter().any(|&v| v != 0)
                {
                    return Err(INVALID);
                }
                out.put(b"0c0703")?;
                out.hex(body)?;
            }
            Command::ToneStart(c) => {
                if !TONES.contains(&c) {
                    return Err(INVALID);
                }
                out.put(b"02080301")?;
                out.hex(&[c])?;
            }
            Command::ToneStop => out.put(b"0208030200")?,
            Command::ImsTone(c) => {
                let pos = TONES.iter().position(|&x| x == c).ok_or(INVALID)?;
                out.put(b"160401")?;
                out.hex(&[0, pos as u8, 0, 0])?;
            }
            Command::ImsCallList(_)
            | Command::ImsChannel(_)
            | Command::ImsCodec(_)
            | Command::ImsMedia(_)
            | Command::ImsDtmf(_)
            | Command::ImsRtcp(_)
            | Command::ImsCallInfo(_)
            | Command::ImsRegistration(_)
            | Command::ImsNetwork(_)
            | Command::ImsTimestamp(_)
            | Command::ImsStatus(_)
            | Command::ImsActivity(_)
            | Command::ImsAccess(_) => out.ims(slot, op)?,
            Command::ImsSubscriber => out.put(b"0a0202")?,
            Command::ImsEquipment => out.put(b"0a030201")?,
            Command::ImsCell => out.put(b"16180201")?,
            Command::SimRead(body) => {
                if !valid_sim_read(body) {
                    return Err(INVALID);
                }
                out.put(b"050502")?;
                out.hex(body)?;
            }
            Command::ImsAuthenticate { rand, autn } => {
                out.put(b"0509020210")?;
                out.hex(rand)?;
                out.put(b"10")?;
                out.hex(autn)?;
            }
            Command::SmsLookup => out.put(b"040a02")?,
            Command::SmsSubmit {
                centre,
                tpdu,
                part,
                total,
            } => {
                if !(2..=12).contains(&centre.len())
                    || usize::from(centre[0]) + 1 != centre.len()
                    || !valid_submit(tpdu, part, total)
                {
                    return Err(INVALID);
                }
                let length = u8::try_from(centre.len() + tpdu.len()).map_err(|_| INVALID)?;
                out.put(b"040101")?;
                out.hex(&[2, if part == total { 2 } else { 1 }, 2, length])?;
                out.hex(centre)?;
                out.hex(tpdu)?;
            }
            Command::Ussd(frame) => {
                if !valid_ussd(frame) {
                    return Err(INVALID);
                }
                out.put(b"0c0801")?;
                out.hex(frame)?;
            }
            Command::LineServiceGet { sub, body } => {
                if !valid_service_get(sub, body) {
                    return Err(INVALID);
                }
                out.hex(&[0x0c, sub, 2])?;
                out.hex(body)?;
            }
            Command::LineServiceSet { sub, body } => {
                if !valid_service_set(sub, body) {
                    return Err(INVALID);
                }
                out.hex(&[0x0c, sub, 3])?;
                out.hex(body)?;
            }
            Command::Radio(Power::On) => out.put(b"0107010202")?,
            Command::Radio(Power::Off) => out.put(b"0107010100")?,
            Command::ModeGet => out.put(b"080a02")?,
            Command::NrConfigGet => out.put(b"083a02")?,
            Command::ModeSet(networks) => {
                out.put(b"080a03")?;
                out.hex(&[networks.code()])?;
            }
            Command::Ims2Define if second => {
                out.put(b"0d0103")?;
                out.hex(&IMS2_DEFINE)?;
            }
            Command::Ims2Activate if second => {
                out.put(b"0d0403")?;
                out.hex(&IMS2_ACTIVATE)?;
            }
            Command::ImsClose => {
                out.put(b"0d0403")?;
                out.hex(&ims_close(if second { IMS2_CID } else { IMS1_CID }))?;
            }
            Command::Ims2Define | Command::Ims2Activate => return Err(INVALID),
            Command::HomeBegin(_) | Command::SecondaryQuery(_) => return Err(INVALID),
            Command::InitialSubmit(body) => {
                if !valid_initial(body) {
                    return Err(INVALID);
                }
                out.put(b"0d2503")?;
                out.hex(body)?;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::{backend::SmsOptions, sms_submit};

    fn forward(mode: u8, reason: u8, seconds: u8, kind: u8, number: &[u8]) -> Vec<u8> {
        let mut body = vec![mode, reason, 0x11, seconds, number.len() as u8, kind];
        body.extend(number);
        body.resize(88, 0);
        body
    }

    #[test]
    fn line_services_have_only_the_stock_voice_bodies() {
        let get = |slot, sub, body: &[u8]| {
            Frame::encode(slot, Command::LineServiceGet { sub, body }).map(|f| f.bytes().to_vec())
        };
        assert_eq!(get(Slot::One, 1, &[0x11]).unwrap(), b"raw 0c010211");
        assert_eq!(get(Slot::Two, 5, &[3, 0x11]).unwrap(), b"raw1 0c05020311");
        assert_eq!(get(Slot::Two, 2, &[2]).unwrap(), b"raw1 0c020202");
        for (sub, body) in [
            (1, &[0x10][..]),
            (1, &[]),
            (2, &[3]),
            (3, &[0x11]),
            (4, &[0x11]),
            (5, &[0, 0x11]),
            (5, &[5, 0x11]),
            (5, &[1, 0xff]),
            (7, &[0x11]),
            (8, &[0x11]),
        ] {
            assert!(get(Slot::One, sub, body).is_err());
        }

        let set =
            |sub, body: &[u8]| Frame::encode(Slot::One, Command::LineServiceSet { sub, body });
        assert_eq!(set(1, &[0x11, 3]).unwrap().bytes(), b"raw 0c01031103");
        let on = forward(1, 3, 20, 0x91, b"+000123456");
        let out = set(5, &on).unwrap();
        assert!(out
            .bytes()
            .starts_with(b"raw 0c0503010311140a912b303030313233343536"));
        assert_eq!(out.bytes().len(), b"raw 0c0503".len() + 2 * 88);
        assert!(set(5, &forward(4, 1, 0, 0, b"")).is_ok());
        for bad in [
            forward(1, 3, 21, 0x91, b"+000123456"),
            forward(1, 1, 20, 0x91, b"+000123456"),
            forward(1, 1, 0, 0x91, b"000123456"),
            forward(1, 1, 0, 0x81, b"+000123456"),
            forward(1, 1, 0, 0x81, b"*21#"),
            forward(1, 1, 0, 0x81, b"000"),
            forward(1, 1, 0, 0x81, b""),
            forward(4, 1, 0, 0x81, b"000123"),
            forward(2, 1, 0, 0, b""),
            forward(3, 1, 0, 0, b""),
            forward(4, 5, 0, 0, b""),
            forward(1, 1, 0, 0x81, b"000123")[..87].to_vec(),
        ] {
            assert!(set(5, &bad).is_err());
        }
        for (sub, body) in [
            (1, &[0x11, 1][..]),
            (1, &[0x12, 3]),
            (2, &[2, 3]),
            (3, &[0x11, 3]),
        ] {
            assert!(set(sub, body).is_err());
        }
    }

    #[test]
    fn only_dial_characters_and_controlled_voice_actions_are_representable() {
        for number in [
            "",
            "+",
            "++00",
            "0 1",
            "0\nanswer",
            "0\0",
            "raw 00",
            "１２",
            &"1".repeat(81),
        ] {
            assert!(Frame::encode(Slot::One, Command::VoiceStart { number }).is_err());
        }
        let number = format!("+{}", "0".repeat(80));
        let out = Frame::encode(Slot::Two, Command::VoiceStart { number: &number }).unwrap();
        assert!(out.bytes().starts_with(b"dial1 +"));
        assert_eq!(out.bytes().len(), 87);
        assert!(Frame::encode(Slot::Two, Command::ToneStart(b'X')).is_err());
        assert!(Frame::encode(Slot::One, Command::ImsTone(b'\n')).is_err());
        let mut manage = [0; 85];
        manage[..2].copy_from_slice(&[4, 255]);
        assert!(Frame::encode(Slot::One, Command::VoiceManage(&manage)).is_ok());
        manage[84] = 1;
        assert!(Frame::encode(Slot::One, Command::VoiceManage(&manage)).is_err());
    }

    #[test]
    fn malformed_payloads_are_rejected_before_encoding() {
        let t = sms_submit::encode("+000", "a", 7, SmsOptions::default()).unwrap();
        let unit = &t.units()[0];
        let bad = |centre: &[u8], tpdu: &[u8], part, total| {
            assert!(Frame::encode(
                Slot::One,
                Command::SmsSubmit {
                    centre,
                    tpdu,
                    part,
                    total
                }
            )
            .is_err());
        };
        bad(&[], unit, 1, 1);
        bad(&[0], unit, 1, 1);
        bad(&[2, 0], unit, 1, 1);
        bad(&[12; 13], unit, 1, 1);
        bad(&[1, 0], unit, 0, 1);
        bad(&[1, 0], unit, 2, 1);
        bad(&[1, 0], unit, 1, 2);
        for n in 0..unit.len() {
            bad(&[1, 0], &unit[..n], 1, 1);
        }
        for pos in [0, 1, 2, 3, 4, 5, 6, 7, 8] {
            let mut mutated = unit.clone();
            mutated[pos] = if pos == 5 { 0 } else { 255 };
            bad(&[1, 0], &mutated, 1, 1);
        }
        let mut frame = [0; 185];
        for (kind, dcs, n) in [
            (0, 15, 1),
            (1, 0, 1),
            (1, 15, 0),
            (2, 15, 161),
            (3, 0, 1),
            (3, 15, 0),
        ] {
            frame[..3].copy_from_slice(&[kind, dcs, n]);
            assert!(Frame::encode(Slot::One, Command::Ussd(&frame)).is_err());
        }
        frame[..3].copy_from_slice(&[1, 15, 1]);
        frame[184] = 1;
        assert!(Frame::encode(Slot::Two, Command::Ussd(&frame)).is_err());
    }

    #[test]
    fn native_sms_parts_stay_bound_to_their_order_and_length() {
        let centre = [1, 0x81];
        for number in ["0", "+000", "01234567890123456789"] {
            for text in [
                "A".into(),
                "X".repeat(161),
                "^".repeat(100),
                "Щ".repeat(71),
                "🙂".repeat(36),
            ] {
                for options in [
                    SmsOptions::default(),
                    SmsOptions::new(Some(15), true).unwrap(),
                ] {
                    let sms = sms_submit::encode(number, &text, 7, options).unwrap();
                    let total = sms.units().len() as u8;
                    for (i, tpdu) in sms.units().iter().enumerate() {
                        let part = (i + 1) as u8;
                        let command = Command::SmsSubmit {
                            centre: &centre,
                            tpdu,
                            part,
                            total,
                        };
                        let encoded = Frame::encode(Slot::Two, command).unwrap();
                        let header = if part == total {
                            b"raw1 040101020202"
                        } else {
                            b"raw1 040101020102"
                        };
                        assert!(encoded.bytes().starts_with(header));
                        assert_eq!(encoded.bytes().len(), 19 + 2 * (centre.len() + tpdu.len()));
                        if total > 1 {
                            let different = part % total + 1;
                            assert!(Frame::encode(
                                Slot::Two,
                                Command::SmsSubmit {
                                    centre: &centre,
                                    tpdu,
                                    part: different,
                                    total
                                }
                            )
                            .is_err());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_sim_read_is_the_stock_frame_and_cannot_write() {
        // The layout of the stock RIL's READ BINARY of EF_IMSI, with a
        // made-up AID of the same length.
        let mut body = [0u8; SIM_READ];
        body[..3].copy_from_slice(&[0xb0, 0, 16]);
        body[3..19].copy_from_slice(&[0xa0, 0, 0, 0, 0x87, 0x10, 0x02, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        body[19..26].copy_from_slice(&[0x07, 0x6f, 2, 0x00, 0x3f, 0xff, 0x7f]);
        body[36] = 9;
        for (slot, port) in [(Slot::One, "raw "), (Slot::Two, "raw1 ")] {
            let frame = Frame::encode(slot, Command::SimRead(&body)).unwrap();
            let text = std::str::from_utf8(frame.bytes()).unwrap();
            assert_eq!(text.len(), port.len() + 6 + 2 * SIM_READ);
            assert!(text.starts_with(&format!("{port}050502b00010a000000087100201")));
            assert!(text.ends_with(&format!("076f02003fff7f{}09", "00".repeat(10))));
        }
        let bad = |change: fn(&mut [u8; SIM_READ])| {
            let mut b = body;
            change(&mut b);
            Frame::encode(Slot::One, Command::SimRead(&b)).is_err()
        };
        // UPDATE BINARY, UPDATE RECORD and other commands.
        assert!(bad(|b| b[0] = 0xd6));
        assert!(bad(|b| b[0] = 0xdc));
        assert!(bad(|b| b[0] = 0x88));
        assert!(bad(|b| b[1] = 1));
        assert!(bad(|b| b[2] = 17));
        assert!(bad(|b| b[2] = 4));
        assert!(bad(|b| b[21] = 0));
        assert!(bad(|b| b[21] = 7));
        assert!(bad(|b| b[21] = 1));
        assert!(bad(|b| b[22] = 0x10));
        for ok in [0xb2, 0xc0] {
            let mut b = body;
            b[0] = ok;
            assert!(Frame::encode(Slot::Two, Command::SimRead(&b)).is_ok());
        }
    }

    #[test]
    fn ims_queries_are_the_exact_stock_commands() {
        let (rand, autn) = ([0x1a; 16], [0x2b; 16]);
        for (slot, port) in [(Slot::One, "raw "), (Slot::Two, "raw1 ")] {
            for (op, port, body) in [
                (Command::ImsSubscriber, port, "0a0202".to_owned()),
                (Command::ImsEquipment, "raw ", "0a030201".to_owned()),
                (Command::ImsCell, port, "16180201".to_owned()),
                (
                    Command::ImsAuthenticate {
                        rand: &rand,
                        autn: &autn,
                    },
                    port,
                    format!("0509020210{}10{}", "1a".repeat(16), "2b".repeat(16)),
                ),
            ] {
                let frame = Frame::encode(slot, op).unwrap();
                assert_eq!(frame.bytes(), format!("{port}{body}").as_bytes());
            }
        }
    }

    #[test]
    fn each_sim_closes_its_own_ims_session() {
        for (slot, head) in [
            (Slot::One, "raw 0d04030003"),
            (Slot::Two, "raw1 0d04030006"),
        ] {
            let frame = Frame::control(Control::ImsClose(slot)).unwrap();
            let text = format!("{head}{}", "00".repeat(239));
            assert_eq!(frame.bytes(), text.as_bytes());
        }
    }

    /// Bytes only, for a model. Nothing here has ever been sent.
    #[test]
    fn a_call_for_help_differs_from_a_dial_in_two_bytes() {
        for (slot, head) in [(Slot::One, "raw 020101"), (Slot::Two, "raw1 020101")] {
            for (number, service, last) in [
                ("112", HelpService::Any, "00"),
                ("110", HelpService::Police, "01"),
            ] {
                let frame = Frame::encode(slot, Command::VoiceHelp { number, service }).unwrap();
                let digits: String = number.bytes().map(|b| format!("{b:02x}")).collect();
                let zeros = "00".repeat(82 - 2 + 6 - number.len());
                let text = format!("{head}0007000321{digits}{zeros}{last}");
                assert_eq!(frame.bytes(), text.as_bytes());
                assert_eq!(text.len(), head.len() + 2 * 92);
            }
        }
        for number in ["", "1", "+112", "1a2", "1234567", "11*"] {
            let service = HelpService::Any;
            assert!(Frame::encode(Slot::One, Command::VoiceHelp { number, service }).is_err());
        }
    }

    #[test]
    fn routing_and_framing_are_bound_to_the_slot() {
        for slot in Slot::ALL {
            let prefix = if slot == Slot::One { "raw " } else { "raw1 " };
            let mut ussd = [0; 185];
            ussd[0] = 3;
            let cancellation = Frame::encode(slot, Command::Ussd(&ussd)).unwrap();
            assert!(cancellation
                .bytes()
                .starts_with(format!("{prefix}0c080103").as_bytes()));
            assert_eq!(cancellation.bytes().len(), prefix.len() + 6 + 370);
            for (op, suffix) in [
                (Command::SmsLookup, "040a02"),
                (Command::VoiceList, "020602"),
                (Command::ToneStart(b'D'), "0208030144"),
                (Command::ToneStop, "0208030200"),
                (Command::ImsTone(b'#'), "160401000b0000"),
                (Command::Radio(Power::On), "0107010202"),
                (Command::Radio(Power::Off), "0107010100"),
            ] {
                let frame = Frame::encode(slot, op).unwrap();
                assert_eq!(frame.bytes(), format!("{prefix}{suffix}").as_bytes());
            }
        }
    }
}
