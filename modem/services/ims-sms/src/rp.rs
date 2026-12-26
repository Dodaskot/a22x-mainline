//! RP layer of 3GPP TS 24.011 clause 7.3 and 8.2, as carried in the SIP
//! MESSAGE body (TS 24.341). No RP-SMMA sending and no CM layer.
use crate::Error;

const UD_IEI: u8 = 0x41;
const MAX_TPDU: usize = 232;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// MS to network MTI 0, network to MS MTI 1.
    Data,
    /// 2 / 3.
    Ack,
    /// 4 / 5.
    Error,
}

/// A parsed message. Deliberately no Debug: addresses and TPDU are private.
#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub kind: Kind,
    pub from_network: bool,
    pub reference: u8,
    /// RP-Originator: the SC address of a network RP-DATA (TOA + BCD).
    pub origin: Vec<u8>,
    /// RP-Destination: the SC address of a device RP-DATA.
    pub destination: Vec<u8>,
    pub tpdu: Vec<u8>,
    /// RP-Cause of an RP-ERROR.
    pub cause: Option<u8>,
}

fn take<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let (&length, rest) = input.split_first().ok_or(Error::Malformed)?;
    if rest.len() < usize::from(length) {
        return Err(Error::Malformed);
    }
    let (value, rest) = rest.split_at(usize::from(length));
    *input = rest;
    Ok(value)
}

pub fn parse(body: &[u8]) -> Result<Message, Error> {
    let [mti, reference, rest @ ..] = body else {
        return Err(Error::Malformed);
    };
    if *mti > 5 {
        return Err(Error::Malformed);
    }
    let mut rest = rest;
    let kind = match mti / 2 {
        0 => Kind::Data,
        1 => Kind::Ack,
        _ => Kind::Error,
    };
    let mut message = Message {
        kind,
        from_network: mti % 2 == 1,
        reference: *reference,
        origin: Vec::new(),
        destination: Vec::new(),
        tpdu: Vec::new(),
        cause: None,
    };
    match kind {
        Kind::Data => {
            message.origin = take(&mut rest)?.to_vec();
            message.destination = take(&mut rest)?.to_vec();
            message.tpdu = take(&mut rest)?.to_vec();
            if message.tpdu.is_empty() {
                return Err(Error::Malformed);
            }
        }
        Kind::Ack => {
            if let Some((&UD_IEI, mut tail)) = rest.split_first() {
                message.tpdu = take(&mut tail)?.to_vec();
                rest = tail;
            }
        }
        Kind::Error => {
            let cause = take(&mut rest)?;
            message.cause = Some(*cause.first().ok_or(Error::Malformed)? & 0x7f);
            if let Some((&UD_IEI, mut tail)) = rest.split_first() {
                message.tpdu = take(&mut tail)?.to_vec();
                rest = tail;
            }
        }
    }
    if !rest.is_empty() || message.tpdu.len() > MAX_TPDU {
        return Err(Error::Malformed);
    }
    Ok(message)
}

/// Device RP-DATA around one SMS-SUBMIT. `centre` is TOA + BCD digits.
pub fn submit(reference: u8, centre: &[u8], tpdu: &[u8]) -> Result<Vec<u8>, Error> {
    if !(2..=11).contains(&centre.len()) || tpdu.is_empty() || tpdu.len() > MAX_TPDU {
        return Err(Error::TooLong);
    }
    let mut body = vec![0, reference, 0, centre.len() as u8];
    body.extend_from_slice(centre);
    body.push(tpdu.len() as u8);
    body.extend_from_slice(tpdu);
    Ok(body)
}

/// Device RP-ACK for a network RP-DATA. Send only after durable storage.
pub fn ack(reference: u8) -> Vec<u8> {
    vec![2, reference]
}

/// Device RP-ERROR, e.g. cause 22 (memory capacity exceeded) or 111
/// (protocol error) when the message could not be kept.
pub fn refuse(reference: u8, cause: u8) -> Vec<u8> {
    vec![4, reference, 1, cause & 0x7f]
}

/// The inbox frame for a network RP-DATA, the same layout the modem path
/// writes, so delivery, status reports, replace and class handling are shared.
pub fn inbox_frame(message: &Message) -> Result<Vec<u8>, Error> {
    if message.kind != Kind::Data || !message.from_network {
        return Err(Error::Malformed);
    }
    let length = 1 + message.origin.len() + message.tpdu.len();
    let length = u8::try_from(length).map_err(|_| Error::TooLong)?;
    let mut frame = vec![2, 0, 0, 0, 0, length, message.origin.len() as u8];
    frame.extend_from_slice(&message.origin);
    frame.extend_from_slice(&message.tpdu);
    Ok(frame)
}
