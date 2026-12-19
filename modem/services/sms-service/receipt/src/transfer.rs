//! Materialization is a second, independent check after metadata confirmation.
//! Stage every delivery locally. A mismatch exposes no prefix to the caller.
use super::{check, lane, origin, uint, Confirmed, Error, Origin, Receipt, Result, Shared, Token};
use a22x_inbox_core::{decode, Decoded, Slot};
use std::collections::HashMap;

#[derive(Clone)]
pub struct Unit {
    pub token: Token,
    pub origin: Origin,
    pub ticket: u64,
    pub packet: Vec<u8>,
}
#[derive(Clone)]
pub struct Transfer {
    pub receipt: Shared<Receipt>,
    pub units: Vec<Shared<Unit>>,
}

pub trait Witness {
    fn matches(&self, transfer: &Shared<Transfer>) -> bool;
    fn excluded(&self, previous: u64, current: u64, mask: u8) -> bool;
    fn sender(&self, sender: &str) -> Option<Token>;
}

pub struct Message {
    pub slot: Slot,
    pub number: String,
    pub text: String,
    pub timestamp: String,
}

/// D17's private, pre-publication property set. This is never an ownership
/// or storage attestation for a live MM object. The three dynamic values
/// borrow the decoded message and no second payload copy is made.
pub struct StagedProperties<'a> {
    pub state: u32,
    pub pdu_type: u32,
    pub number: &'a str,
    pub text: &'a str,
    pub data: &'a [u8],
    pub smsc: &'a str,
    pub validity: (u32, u32),
    pub class: i32,
    pub teleservice_id: u32,
    pub service_category: u32,
    pub delivery_report_request: bool,
    pub message_reference: u32,
    pub timestamp: &'a str,
    pub discharge_timestamp: &'a str,
    pub delivery_state: u32,
    pub storage: u32,
}

impl Message {
    pub fn staged(&self) -> StagedProperties<'_> {
        StagedProperties {
            state: 3,
            pdu_type: 1,
            number: &self.number,
            text: &self.text,
            data: &[],
            smsc: "",
            validity: (0, 0),
            class: -1,
            teleservice_id: 0,
            service_category: 0,
            delivery_report_request: false,
            message_reference: 0,
            timestamp: &self.timestamp,
            discharge_timestamp: "",
            delivery_state: 0x100,
            storage: 2,
        }
    }
}

pub struct Materialized {
    transfer: Shared<Transfer>,
    pub pending: Vec<Message>,
}
impl Materialized {
    pub fn transfer(&self) -> &Shared<Transfer> {
        &self.transfer
    }
}

fn prefix(proof: &Receipt, transfer: &Transfer, old: &Transfer) -> Result<()> {
    let mut retained = 0;
    for (a, unit) in old.receipt.arrivals.iter().zip(&old.units) {
        if proof.mask & (1 << lane(&old.receipt, a)?) != 0 {
            check(transfer.units.get(retained) == Some(unit))?;
            retained += 1;
        }
    }
    Ok(())
}

pub fn materialize(
    confirmed: &Confirmed,
    transfer: &Shared<Transfer>,
    old: Option<&Materialized>,
    witness: &impl Witness,
) -> Result<Materialized> {
    let proof = confirmed.receipt();
    check(
        &transfer.receipt == proof
            && witness.matches(transfer)
            && transfer.units.len() == proof.arrivals.len(),
    )?;
    if let Some(old) = old {
        prefix(proof, transfer, &old.transfer)?;
    }
    let mut copies = HashMap::new();
    let mut decoded = HashMap::new();
    let mut counts = [0u64; 2];
    let mut last: Option<u64> = None;
    for ((unit, a), part) in transfer
        .units
        .iter()
        .zip(&proof.arrivals)
        .zip(proof.decoded.iter())
    {
        check(unit.token == a.token && uint(unit.ticket))?;
        if let Some(previous) = last {
            check(
                unit.ticket == previous + 1 || witness.excluded(previous, unit.ticket, proof.mask),
            )?;
        }
        last = Some(unit.ticket);
        let i = lane(proof, a)?;
        counts[i] += 1;
        check(unit.origin == origin(&a.lease, proof.owner_epoch, confirmed.floor, counts[i])?)?;
        let packet = unit.packet.as_slice();
        check(
            (8..=261).contains(&packet.len())
                && packet[..5] == [2, 1, 0, 0, 0]
                && packet.len() == 6 + usize::from(packet[5]),
        )?;
        check(*copies.entry((i, &a.equivalent)).or_insert(packet) == packet)?;
        let m = decode(packet).map_err(|_| Error)?.ok_or(Error)?;
        if confirmed.secondary_only {
            check(
                i == 1
                    && m.group.is_none()
                    && packet
                        .get(7 + usize::from(packet[6]))
                        .is_some_and(|flags| flags & 0x43 == 0),
            )?;
        }
        check(
            !m.sender.is_empty()
                && witness.sender(&m.sender).as_ref() == Some(&part.sender)
                && m.group.map(|g| (g.reference, g.total, g.index)) == part.group
                && m.pid == part.pid
                && m.dcs == part.dcs
                && m.ports.is_empty()
                && !m.text.contains('\0'),
        )?;
        check(decoded.insert(&unit.token, (i, m)).is_none())?;
    }
    let mut pending = Vec::new();
    for (i, deliveries) in proof.deliveries.iter().enumerate() {
        if proof.mask & (1 << i) == 0 {
            check(deliveries.is_empty())?;
            continue;
        }
        let before = old.map_or(&[][..], |old| old.transfer.receipt.deliveries[i].as_slice());
        check(deliveries.starts_with(before))?;
        for tokens in &deliveries[before.len()..] {
            pending.push(assemble(&decoded, tokens, i)?);
        }
    }
    Ok(Materialized {
        transfer: transfer.clone(),
        pending,
    })
}

fn assemble(
    decoded: &HashMap<&Token, (usize, Decoded)>,
    tokens: &[Token],
    i: usize,
) -> Result<Message> {
    let (_, first) = decoded.get(tokens.first().ok_or(Error)?).ok_or(Error)?;
    let total = first.group.map_or(1, |g| usize::from(g.total));
    check(tokens.len() == total)?;
    let mut text = String::new();
    for (position, token) in tokens.iter().enumerate() {
        let (actual, m) = decoded.get(token).ok_or(Error)?;
        check(
            *actual == i
                && first.sender == m.sender
                && first.pid == m.pid
                && first.dcs == m.dcs
                && first.group.map(|g| (g.reference, g.total, position + 1))
                    == m.group
                        .map(|g| (g.reference, g.total, usize::from(g.index))),
        )?;
        text.push_str(&m.text);
    }
    Ok(Message {
        slot: Slot::ALL[i],
        number: first.sender.clone(),
        text,
        timestamp: first.timestamp.clone(),
    })
}
