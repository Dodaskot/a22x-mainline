//! What to do with a decoded DELIVER: message class (TS 23.038 4), Type 0
//! (TS 23.040 9.2.3.9, PID 0x40) and replace types 1..7 (PID 0x41..0x47).
//! Pure policy over `Decoded`; the owner decides how to act.
use crate::{Binding, Decoded, Error};
use std::collections::HashMap;

/// Message class 0..=3 or None when the DCS carries no class meaning.
pub fn message_class(dcs: u8) -> Option<u8> {
    match dcs {
        0x00..=0x7f if dcs & 0x10 != 0 => Some(dcs & 3),
        0xf0..=0xff => Some(dcs & 3),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Normal,
    /// Class 0: show at once, do not keep unless the user chooses Save.
    Flash,
    /// Class 2: SIM-specific, needs a store on the card before it is acked.
    SimStore,
    /// Class 3: for the terminal equipment, not a user conversation.
    Terminal,
    /// Type 0: acknowledge, show nothing, store nothing.
    Silent,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Disposition {
    pub kind: Kind,
    /// Create a conversation entry / notification.
    pub show: bool,
    /// Keep in history without a user action.
    pub store: bool,
    /// PID 0x41..=0x47: replaces an earlier message with the same key.
    pub replace: Option<u8>,
    /// Compressed text (DCS bit 5) that the decoder does not expand.
    pub compressed: bool,
}

pub fn classify(m: &Decoded) -> Disposition {
    let compressed = m.dcs & 0xc0 <= 0x40 && m.dcs & 0x20 != 0;
    let replace = (0x41..=0x47).contains(&m.pid).then_some(m.pid);
    let (kind, show, store) = if m.pid == 0x40 {
        (Kind::Silent, false, false)
    } else {
        match message_class(m.dcs) {
            Some(0) => (Kind::Flash, true, false),
            Some(2) => (Kind::SimStore, true, true),
            Some(3) => (Kind::Terminal, false, false),
            _ => (Kind::Normal, true, true),
        }
    };
    Disposition {
        kind,
        show,
        store,
        replace: replace.filter(|_| kind != Kind::Silent),
        compressed,
    }
}

/// Replace table: key is (lane binding, sender, PID).
#[derive(Default)]
pub struct Replacements {
    held: HashMap<(u8, u64, String, u8), u64>,
}

impl Replacements {
    /// Record `id` and return the older id it replaces. Different sender,
    /// PID or lane never match, and text similarity is never consulted.
    pub fn insert(&mut self, owner: Binding, m: &Decoded, id: u64) -> Result<Option<u64>, Error> {
        match classify(m).replace {
            Some(pid) => self.insert_key(owner, &m.sender, pid, id),
            None => Ok(None),
        }
    }

    /// Same as `insert` for a caller that kept only sender and PID.
    pub fn insert_key(
        &mut self,
        owner: Binding,
        sender: &str,
        pid: u8,
        id: u64,
    ) -> Result<Option<u64>, Error> {
        if sender.is_empty() || !(0x41..=0x47).contains(&pid) {
            return Ok(None);
        }
        if self.held.len() >= 1024 {
            return Err(Error::TooMany);
        }
        Ok(self.held.insert(
            (owner.slot as u8, owner.generation, sender.to_owned(), pid),
            id,
        ))
    }

    pub fn forget(&mut self, id: u64) {
        self.held.retain(|_, v| *v != id);
    }

    pub fn retire(&mut self, owner: Binding) {
        self.held
            .retain(|k, _| (k.0, k.1) != (owner.slot as u8, owner.generation));
    }
}
