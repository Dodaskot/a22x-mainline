// SPDX-License-Identifier: MIT
//! Bind the four public HOME records to the directory selected by the owner.
//! The filesystem adapter already checks process identity, directory and
//! entry metadata, uniqueness and device equality before retaining a Store.
use super::{Binding, Error, Home, Result, Source};
use a22x_profile_home::{inspect, Card, Cut, Receipt, Store};
use std::{fs::File, io};

/// Supply a freshly opened, ancestry-checked directory on *each* call.
/// A second lookup after all four entries have been inspected must still
/// name the pinned directory. No unverified Store escapes on failure.
pub fn open_records(root: impl FnMut() -> io::Result<File>) -> Result<Store> {
    admit(
        || super::sys::Owner::root().map(|_| ()),
        root,
        |fd| Store::open(fd).map_err(|_| Error::Rejected),
        |store, fresh| store.verify_root(fresh).is_ok(),
    )
}

fn admit<Root, Records>(
    owner: impl FnOnce() -> Result<()>,
    mut root: impl FnMut() -> io::Result<Root>,
    open: impl FnOnce(Root) -> Result<Records>,
    matches: impl FnOnce(&mut Records, &Root) -> bool,
) -> Result<Records> {
    // Check the process before even looking up the directory. Store checks
    // it again on admission and on each subsequent descriptor verification.
    owner()?;
    let first = root().map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => Error::NotFound,
        _ => Error::Rejected,
    })?;
    let mut records = open(first)?;
    let fresh = root().map_err(|_| Error::Stale)?;
    if !matches(&mut records, &fresh) {
        return Err(Error::Stale);
    }
    Ok(records)
}

/// Display-only continuity of a HOME already resolved for this line. Never
/// creates a lookup, a transport permit, an APN or a second profile owner.
/// Only the selected card is retained. The peer must still have a complete,
/// consistent public row when it is absent.
pub struct HomeBinding {
    owner: Binding,
    home: Option<Home>,
    run: u64,
    source: u64,
    control: u32,
    head: u32,
    card: Card,
    receipt: Receipt,
    ps: u8,
    ps_event: u64,
}

impl HomeBinding {
    /// Called only with the final cut of the owner's successful resolution.
    /// The caller checks its physical witness independently of dual_v1.
    pub fn confirmed(owner: Binding, home: Home, cut: Cut) -> Result<Self> {
        let i = owner.slot as usize;
        let card = cut.cards[i];
        let receipt = cut.receipts[i];
        if owner.generation == 0
            || cut.run == 0
            || cut.source == 0
            || matches!(cut.control, 0 | u32::MAX)
            || cut.head == u32::MAX
            || card.status != 2
            || card.epoch == 0
            || card.epoch > card.boundary
            || card.boundary > card.card_event
            || card.card_ns < cut.run
            || !matches!(cut.ps, 2 | 6)
            || cut.ps_event <= card.card_event
            || matches!(receipt.serial, 0 | u64::MAX)
            || receipt.phase != 3
            || receipt.event == 0
            || receipt.event > cut.head
            || cut.head - receipt.event >= 8
            || cut.cards[1 - i].status != 2
            || cut.receipts[1 - i].phase == 2
        {
            return Err(Error::Stale);
        }
        Ok(Self {
            owner,
            home: Some(home),
            run: cut.run,
            source: cut.source,
            control: cut.control,
            head: cut.head,
            card,
            receipt,
            ps: cut.ps,
            ps_event: cut.ps_event,
        })
    }

    /// Recheck the public records on both sides of the snapshot. No SEC
    /// access. A missing row is not a CARD_NOT_PRESENT observation. Loss is
    /// permanent, including a failed callback after the last read.
    pub fn read(&mut self, owner: Binding, source: &mut impl Source) -> Option<Home> {
        let home = self.home.take()?;
        if owner != self.owner {
            return None;
        }
        let i = owner.slot as usize;
        let cut = inspect(source, owner.slot).ok()?.cut();
        if cut.run != self.run
            || cut.source != self.source
            || cut.control != self.control
            || cut.cards[i] != self.card
            || cut.receipts[i] != self.receipt
            || cut.cards[1 - i].status != 3
            || cut.receipts[1 - i].phase == 2
            || cut.head < self.head
            || cut.head - self.receipt.event >= 8
            || cut.ps_event < self.ps_event
            || (cut.ps_event == self.ps_event && cut.ps != self.ps)
            || !source.current(&cut)
        {
            return None;
        }
        source.confirm_root().ok()?;
        // The last pathname check is itself a callback. Keep the verdict
        // consumed if its owner changed while that check was in progress.
        if !source.current(&cut) {
            return None;
        }
        self.head = cut.head;
        self.ps = cut.ps;
        self.ps_event = cut.ps_event;
        self.home = Some(home);
        Some(home)
    }
}

#[cfg(test)]
#[path = "tests/record_binding.rs"]
mod binding_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn verify_path_again_after_the_four_pinned_entries() {
        for (case, expected, order) in [
            (0, Ok(7), "owner root entries root verify"),
            (1, Err(Error::NotFound), "owner root"),
            (2, Err(Error::Rejected), "owner root"),
            (3, Err(Error::Rejected), "owner root entries"),
            (4, Err(Error::Stale), "owner root entries root"),
            (5, Err(Error::Stale), "owner root entries root verify"),
            (6, Err(Error::Rejected), "owner"),
        ] {
            let steps = RefCell::new(Vec::new());
            let mut first = true;
            let result = admit(
                || {
                    steps.borrow_mut().push("owner");
                    (case != 6).then_some(()).ok_or(Error::Rejected)
                },
                || {
                    steps.borrow_mut().push("root");
                    match (case, std::mem::take(&mut first)) {
                        (1, true) | (4, false) => Err(io::ErrorKind::NotFound.into()),
                        (2, true) => Err(io::ErrorKind::PermissionDenied.into()),
                        (5, false) => Ok(8),
                        _ => Ok(7),
                    }
                },
                |root| {
                    steps.borrow_mut().push("entries");
                    if case == 3 {
                        return Err(Error::Rejected);
                    }
                    Ok(root)
                },
                |original, fresh| {
                    steps.borrow_mut().push("verify");
                    original == fresh
                },
            );
            assert_eq!(result, expected);
            assert_eq!(steps.into_inner().join(" "), order);
        }
    }
}
