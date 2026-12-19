//! SIM1 is configured by the persistent ims-net service. MM may observe
//! its link and check the pinned pair. It may neither run another helper,
//! discard global addresses nor remove the persistent registration mark.
use super::{rt, Binding, Link, Profile, Result, Slot};
use crate::{admission::Fail, sha::digest};
use rt::iface::primary::{Persistent, Snapshot, Unavailable};
use std::fs::File;

#[derive(Default)]
pub(crate) struct Monitor {
    policy: Persistent,
    header: Option<Header>,
}

// A digest distinguishes proxy changes for throttling. Retain neither
// the alias nor an address and never use this key to validate a session.
#[derive(PartialEq, Eq)]
struct Header {
    dir: (u64, u64),
    index: u32,
    alias_digest: String,
}

fn volte_address(link: &Link) -> Option<Header> {
    // Link::sample has matched the interface directory, index, local
    // address, IID, flags and proxy set. A global /proc row cannot do so.
    if link.slot() != Slot::One || link.session().is_none() {
        return None;
    }
    Some(Header {
        dir: link.dir,
        index: link.index,
        alias_digest: digest(&link.alias.as_ref()?.bytes),
    })
}

impl Monitor {
    /// Called only by Driver::start, after selection, voice and line checks.
    /// The caller still revalidates the full witness before attaching.
    pub(crate) fn prepare(
        &mut self,
        owner: Binding,
        now_ns: u64,
        link: Option<&Link>,
        profile: &Profile,
    ) -> Result<Option<(rt::Config, File)>> {
        self.observe(owner, now_ns, link, || {
            let config = profile.ims_worker_for(owner.slot, true)?;
            let helper = profile.ims_net_for(owner.slot)?;
            Ok((config, helper))
        })
    }

    fn observe<T>(
        &mut self,
        owner: Binding,
        now_ns: u64,
        link: Option<&Link>,
        verify: impl FnOnce() -> std::result::Result<T, Fail>,
    ) -> Result<Option<T>> {
        let current = link.and_then(volte_address);
        let snapshot = match &current {
            None => Snapshot::Missing,
            Some(_) if current == self.header => Snapshot::Same,
            Some(_) => Snapshot::Changed,
        };
        let pair = self.policy.verify(owner, now_ns, snapshot, || {
            verify().map_err(|why| match why {
                Fail::Conflict => Unavailable::Busy,
                Fail::Reconcile => Unavailable::Reconcile,
                Fail::Policy | Fail::Usage | Fail::Owner | Fail::Layout => Unavailable::Dependency,
            })
        })?;
        if current.is_some() {
            self.header = current;
        }
        Ok(pair)
    }
}

#[cfg(test)]
#[path = "ims_iface_primary_tests.rs"]
mod tests;
