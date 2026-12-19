//! A completed, owner-approved serving-network read for a single call.
//! Uncorrelated reads, including draining a late one before starting another,
//! belong to the producer. This consumer never starts a read or retries it.

use super::{sip, Access, AccessHeader, Binding, Calls, ConfirmedHome, Error};
use a22x_ims_ports::ProfileView;

/// One dispatch turn, using the same clock as the registration owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AccessRequest {
    pub binding: Binding,
    pub epoch: u64,
    pub dialog: u64,
    pub now_ns: u64,
}

/// Borrowed projection of an already filtered network-info reply. The
/// producer must preserve receive order and include malformed matching rows.
/// A malformed body can be represented by an empty slice.
pub struct AccessReply<'a> {
    pub binding: Binding,
    pub epoch: u64,
    pub dialog: u64,
    pub sequence: u64,
    pub observed_ns: u64,
    pub lte: bool,
    pub body: &'a [u8],
}

/// Supply a handle to an existing snapshot, never a command or a data
/// buffer to cache. Visit its rows synchronously, without I/O or waiting.
pub type AccessReplies = Box<dyn FnOnce(&mut dyn FnMut(AccessReply<'_>))>;

pub struct AccessSource {
    pub started_ns: u64,
    pub watermark: u64,
    pub lte: bool,
    pub replies: AccessReplies,
}

/// Each live dispatcher owns one of these per slot. There is no global
/// serving-cell cache or fallback from one registration to another.
#[derive(Default)]
pub struct LiveAccess {
    owner: Option<(Binding, u64)>,
    since_ns: u64,
    sequence: u64,
    last_offer: u64,
    offer: Option<(AccessRequest, AccessSource)>,
}

impl<F> Calls<F, LiveAccess> {
    /// Called only after the dispatcher has accepted this exact grant.
    pub fn accepted(&mut self, view: ProfileView<'_>, now_ns: u64) {
        let binding = view.binding;
        if let Some(homes) = &mut self.homes {
            homes[binding.slot as usize] = ((5..=6).contains(&view.home.len())
                && view.home.bytes().all(|b| b.is_ascii_digit()))
            .then(|| ConfirmedHome {
                binding,
                epoch: view.epoch,
                plmn: view.home.into(),
            });
        }
        self.access = LiveAccess {
            owner: Some((binding, view.epoch)),
            since_ns: now_ns,
            ..LiveAccess::default()
        };
    }

    /// Clear the registration only after an accepted close. Dialog and
    /// generation cursors in Calls are deliberately left in place.
    pub fn released(&mut self, binding: Binding, epoch: u64) {
        if self.access.owner == Some((binding, epoch)) {
            self.access = LiveAccess::default();
            if let Some(homes) = &mut self.homes {
                homes[binding.slot as usize] = None;
            }
        }
    }

    pub fn revoke_access(&mut self, discontinuity_ns: Option<u64>) {
        self.access.discard();
        if let Some(at) = discontinuity_ns {
            self.access.since_ns = self.access.since_ns.max(at);
        }
    }

    pub fn offer_access(
        &mut self,
        key: AccessRequest,
        source: Option<AccessSource>,
    ) -> Result<(), Error> {
        let access = &mut self.access;
        if access.owner != Some((key.binding, key.epoch)) {
            return Err(Error::Stale);
        }
        let Some(source) = source else {
            self.revoke_access(Some(key.now_ns));
            return Ok(());
        };
        if key.dialog <= access.last_offer || key.now_ns < access.since_ns {
            return Err(Error::Stale);
        }
        access.last_offer = key.dialog;
        access.offer = Some((key, source));
        Ok(())
    }
}

impl Access for LiveAccess {
    fn discard(&mut self) {
        self.offer = None;
    }

    fn observe(&mut self, request: AccessRequest) -> Option<AccessHeader> {
        let (key, source) = self.offer.take()?;
        if request != key
            || self.owner != Some((key.binding, key.epoch))
            || source.started_ns < self.since_ns
            || source.started_ns > key.now_ns
            || source.watermark < self.sequence
        {
            return None;
        }
        let mut read = sip::AccessObservation::default();
        read.begin(source.lte, source.watermark, source.started_ns)
            .ok()?;
        let deadline = read.deadline_ns()?;
        if key.now_ns >= deadline {
            return None;
        }
        let mut first = None;
        let mut consumed = false;
        (source.replies)(&mut |row| {
            if consumed
                || (row.binding, row.epoch, row.dialog) != (key.binding, key.epoch, key.dialog)
                || row.sequence <= source.watermark
            {
                return;
            }
            // The first newer reply spends this read, even if malformed,
            // no longer on LTE, or outside the authorized interval.
            consumed = true;
            self.sequence = row.sequence;
            if row.observed_ns <= key.now_ns {
                first = read.observe(row.lte, row.sequence, row.observed_ns, row.body);
            }
        });
        first.map(AccessHeader)
    }
}
