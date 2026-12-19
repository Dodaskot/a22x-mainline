// SPDX-License-Identifier: MIT
use super::{Error, Result, Source};
use crate::Files;
use std::sync::{Arc, Weak};

/// Read-only, two-field APN observation. Holding it cannot keep a policy
/// revision alive or grant permission to interrupt a session.
pub struct ExplicitApn {
    kind: u8,
    name: String,
    revision: Weak<()>,
}

impl ExplicitApn {
    pub fn fields(&self) -> (u8, &str, &Weak<()>) {
        (self.kind, &self.name, &self.revision)
    }
}

impl Files {
    /// Only a verified absence yields None. A present but invalid override
    /// remains a barrier to automatic selection. Supply a separate, current
    /// inputs() observation at each decision and final authorization.
    pub fn explicit_policy(&mut self) -> Result<Option<ExplicitApn>> {
        let storage = &mut self.storage;
        storage.snapshot()?;
        let (policy, revision) = storage.observed.as_ref().ok_or(Error::Stale)?;
        let Some(stamp) = policy.manual else {
            return Ok(None);
        };
        let revision = Arc::downgrade(revision);
        let (kind, name) = Source::manual(&storage.policy, stamp)?;
        if !storage.snapshot()?.0.initial.confirms(Some(&revision)) {
            return Err(Error::Stale);
        }
        Ok(Some(ExplicitApn {
            kind,
            name,
            revision,
        }))
    }

    /// Read the two public fields of a single-link 0600 policy/apn below
    /// the admitted directory. Normal snapshots still check only its stamp.
    pub fn explicit_apn(&mut self) -> Result<Option<(u8, String)>> {
        Ok(self.explicit_policy()?.map(|p| (p.kind, p.name)))
    }
}
