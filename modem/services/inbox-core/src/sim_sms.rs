//! SMS stored on the SIM (EF-SMS, TS 51.011 10.5.3 / TS 31.102 4.2.25).
//! View and copy are read-only. Delete is a plan executed only through a
//! caller-supplied `SimWrite`; nothing here owns a device.
use crate::{decode, Binding, Decoded, Error};

pub const RECORD: usize = 176;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Free,
    ReceivedRead,
    ReceivedUnread,
    Sent,
    Unsent,
    /// Status byte with bits this code does not understand.
    Other(u8),
}

pub enum Content {
    Received(Decoded),
    /// Present but not a DELIVER (submitted, status report, undecodable).
    Opaque,
}

pub struct Item {
    pub index: u8,
    pub status: Status,
    pub content: Content,
}

fn status(b: u8) -> Status {
    match b {
        0 => Status::Free,
        1 => Status::ReceivedRead,
        3 => Status::ReceivedUnread,
        5 => Status::Sent,
        7 => Status::Unsent,
        o => Status::Other(o),
    }
}

/// Parse record `index` (1-based). Garbage never becomes text.
pub fn parse(index: u8, record: &[u8]) -> Result<Item, Error> {
    if record.len() != RECORD || index == 0 {
        return Err(Error::Protocol);
    }
    let st = status(record[0]);
    let content = match st {
        Status::ReceivedRead | Status::ReceivedUnread => {
            let centre = usize::from(record[1]);
            let tpdu = record.get(2 + centre..).ok_or(Error::Protocol)?;
            let mut frame = vec![2, 0, 0, 0, 0, 0, record[1]];
            frame.extend(&record[2..2 + centre]);
            frame.extend(tpdu);
            frame[5] = u8::try_from(frame.len() - 6).map_err(|_| Error::Protocol)?;
            match decode(&frame) {
                Ok(Some(m)) => Content::Received(m),
                _ => Content::Opaque,
            }
        }
        _ => Content::Opaque,
    };
    Ok(Item {
        index,
        status: st,
        content,
    })
}

/// Everything on the card that is in use, in index order.
pub fn view(records: &[&[u8]]) -> Vec<Item> {
    records
        .iter()
        .enumerate()
        .filter_map(|(i, r)| parse(u8::try_from(i + 1).ok()?, r).ok())
        .filter(|i| i.status != Status::Free)
        .collect()
}

/// Copy to phone history: only a decoded DELIVER qualifies.
pub fn copy_to_phone(item: &Item) -> Option<(&str, &str, &str)> {
    match &item.content {
        Content::Received(m) => Some((&m.sender, &m.timestamp, &m.text)),
        Content::Opaque => None,
    }
}

pub trait SimWrite {
    fn erase(&mut self, owner: Binding, index: u8) -> Result<(), Error>;
}

#[must_use]
pub struct DeletePlan {
    owner: Binding,
    index: u8,
}

/// Plan removal of one record. Nothing is erased until `execute`.
pub fn plan_delete(owner: Binding, item: &Item) -> Result<DeletePlan, Error> {
    if item.status == Status::Free {
        return Err(Error::NotFound);
    }
    Ok(DeletePlan {
        owner,
        index: item.index,
    })
}

impl DeletePlan {
    /// The caller must have shown a confirmation; there is no default action.
    pub fn execute(self, user_confirmed: bool, sim: &mut impl SimWrite) -> Result<(), Error> {
        if !user_confirmed {
            return Err(Error::Aborted);
        }
        sim.erase(self.owner, self.index)
    }
}
