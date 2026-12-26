// SPDX-License-Identifier: MIT
//! Immutable catalogues and a fresh optional attach policy. Only the owner
//! chooses the source descriptors. No path is taken from a D-Bus reply.
use super::sys::{self, Dir, Owner, Stamp};
use super::{Error, Result};
use a22x_profile_service::{CardApn, CarrierTable, File as Input, Inputs, Slot};
use std::ffi::CStr;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

mod apn;
pub use apn::ExplicitApn;

const LIMIT: u64 = 4 << 20;
const INITIAL_LIMIT: u64 = 65536;
const PROVIDERS: &CStr = c"serviceproviders.xml";
const ANDROID: &CStr = c"apns-conf.xml";
const INITIAL: &CStr = c"initial-apns.json";
const CATALOGUE: &CStr = c"data-catalogue";
const COMMON: &[u8] = b"common-internet-v1\n";
const MANUAL: &CStr = c"apn";
/// A data index without any network.
const EMPTY: &[u8] = b"{}";
const MANUAL_LIMIT: u64 = 128;

/// Supplied and verified by the MM owner. Directory descriptors must be
/// O_RDONLY | O_DIRECTORY | O_CLOEXEC. No path lookup is performed for data.
pub struct Config {
    pub run: File,
    pub policy: File,
    pub catalogues: File,
    /// Admitted read-only JSON descriptor. Only the data index is retained.
    /// None means attested absence.
    pub data: Option<File>,
}

struct Source {
    file: File,
    stamp: Stamp,
    value: Vec<u8>,
}

impl Source {
    fn new(file: File, stamp: Stamp) -> Result<Self> {
        sys::check_flags(&file, false)?;
        if stamp.size == 0 {
            return Err(Error::Protocol);
        }
        // Install the clearing guard before the first potentially partial read.
        let mut source = Self {
            file,
            stamp,
            value: vec![0; stamp.size as usize],
        };
        source
            .file
            .read_exact_at(&mut source.value, 0)
            .map_err(|_| Error::Rejected)?;
        source.verify_descriptor()?;
        Ok(source)
    }

    fn from_data(file: File, owner: Owner) -> Result<Self> {
        let stamp = Stamp::file(&file)?;
        stamp.check(owner, 0o600, LIMIT)?;
        let mut source = Self::new(file, stamp)?;
        let data = a22x_profile_index::project_data(&source.value).ok_or(Error::Protocol)?;
        source.clear();
        source.value = data;
        // The descriptor and stamp always describe the complete original file.
        Ok(source)
    }

    fn manual(dir: &Dir, stamp: Stamp) -> Result<(u8, String)> {
        stamp.check(dir.owner(), 0o600, MANUAL_LIMIT)?;
        let file = dir.read(MANUAL, stamp)?;
        sys::check_flags(&file, false)?;
        let mut source = Self {
            file,
            stamp,
            value: Vec::with_capacity(stamp.size as usize),
        };
        // Never buffer an extra field. Stop at its first non-space byte,
        // without collecting the rest of the line or passing it to a parser.
        let mut fields = 0;
        let mut space = true;
        for offset in 0..stamp.size {
            let mut byte = [0];
            if source
                .file
                .read_at(&mut byte, offset)
                .map_err(|_| Error::Rejected)?
                != 1
            {
                return Err(Error::Stale);
            }
            let separator = byte[0].is_ascii_whitespace();
            if !separator && (!byte[0].is_ascii_graphic() || (space && fields == 2)) {
                byte.fill(0);
                std::hint::black_box(&byte);
                return Err(Error::Protocol);
            }
            if space && !separator {
                fields += 1;
            }
            space = separator;
            source.value.push(byte[0]);
        }
        source.verify_descriptor()?;
        source.verify(dir, MANUAL)?;
        let text = std::str::from_utf8(&source.value).map_err(|_| Error::Protocol)?;
        a22x_profile_service::explicit_apn(text).ok_or(Error::Protocol)
    }

    fn clear(&mut self) {
        self.value.fill(0);
        std::hint::black_box(&self.value);
    }

    fn verify_descriptor(&self) -> Result<()> {
        let mut eof = [0];
        let count = self.file.read_at(&mut eof, self.stamp.size);
        eof.fill(0);
        std::hint::black_box(&eof);
        if count.map_err(|_| Error::Rejected)? != 0 || Stamp::file(&self.file)? != self.stamp {
            return Err(Error::Stale);
        }
        Ok(())
    }

    fn from_dir(dir: &Dir, name: &CStr, mode: u32, limit: u64) -> Result<Option<Self>> {
        let Some(stamp) = dir.entry(name)? else {
            return Ok(None);
        };
        stamp.check(dir.owner(), mode, limit)?;
        let file = dir.read(name, stamp)?;
        let source = Self::new(file, stamp)?;
        source.verify(dir, name)?;
        Ok(Some(source))
    }

    fn verify(&self, dir: &Dir, name: &CStr) -> Result<()> {
        if dir.entry(name)? != Some(self.stamp) || Stamp::file(&self.file)? != self.stamp {
            return Err(Error::Stale);
        }
        Ok(())
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct Storage {
    pub(crate) run: Dir,
    policy: Dir,
    catalogues: Dir,
    mbpi: Source,
    android: Source,
    data: Option<Source>,
    initial: Option<Source>,
    common: Option<Source>,
    table: CarrierTable,
    observed: Option<(Policy, Arc<()>)>,
    sealed: bool,
    catalogues_id: Option<Arc<()>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Policy {
    initial: Option<Stamp>,
    common: Option<Stamp>,
    manual: Option<Stamp>,
    disabled: Option<Stamp>,
}

impl Storage {
    pub fn open(conf: Config) -> Result<Self> {
        Self::open_as(conf, Owner::root()?)
    }
    pub(crate) fn open_as(conf: Config, owner: Owner) -> Result<Self> {
        let run = Dir::new(conf.run, owner)?;
        let policy = Dir::new(conf.policy, owner)?;
        let catalogues = Dir::new(conf.catalogues, owner)?;
        let data = conf.data.map(|f| Source::from_data(f, owner)).transpose()?;
        let mbpi =
            Source::from_dir(&catalogues, PROVIDERS, 0o644, LIMIT)?.ok_or(Error::NotFound)?;
        let android =
            Source::from_dir(&catalogues, ANDROID, 0o644, LIMIT)?.ok_or(Error::NotFound)?;
        let mut result = Self {
            run,
            policy,
            catalogues,
            mbpi,
            android,
            data,
            initial: None,
            common: None,
            table: CarrierTable::default(),
            observed: None,
            sealed: true,
            catalogues_id: None,
        };
        result.snapshot()?.0.networks()?;
        Ok(result)
    }

    fn policy(&self) -> Result<Policy> {
        Ok(Policy {
            initial: self.policy.entry(INITIAL)?,
            common: self.policy.entry(CATALOGUE)?,
            manual: self.policy.entry(MANUAL)?,
            disabled: self.run.entry(c"a22x-data-off")?,
        })
    }

    fn verify_sealed(&self) -> Result<()> {
        self.mbpi.verify(&self.catalogues, PROVIDERS)?;
        self.android.verify(&self.catalogues, ANDROID)?;
        if let Some(data) = &self.data {
            data.verify_descriptor()?;
        }
        Ok(())
    }

    fn revoke(&mut self) {
        self.initial = None;
        self.common = None;
        let _ = self.table.set_common(None);
        self.observed = None;
        self.catalogues_id = None;
    }

    fn confirm_seal(&mut self) -> Result<()> {
        if let Err(error) = self.verify_sealed() {
            // An immutable catalogue or data descriptor needs a new owner
            // admission. Restoring even the old bytes cannot reopen this one.
            if matches!(error, Error::Stale) {
                self.sealed = false;
            }
            self.revoke();
            return Err(error);
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<Policy> {
        if !self.sealed {
            return Err(Error::Stale);
        }
        let current = self.policy()?;
        if current.initial != self.initial.as_ref().map(|s| s.stamp) {
            let next = Source::from_dir(&self.policy, INITIAL, 0o600, INITIAL_LIMIT)?;
            // Check the opened file against the *first* observation too.
            // A replacement may have been put back during the read.
            if next.as_ref().map(|s| s.stamp) != current.initial {
                return Err(Error::Stale);
            }
            self.initial = next;
        }
        if current.common != self.common.as_ref().map(|s| s.stamp) {
            let next = Source::from_dir(&self.policy, CATALOGUE, 0o600, COMMON.len() as u64)?;
            if next.as_ref().map(|s| s.stamp) != current.common {
                return Err(Error::Stale);
            }
            let catalogues = match &next {
                Some(file) if file.value.as_slice() == COMMON => {
                    Some((self.mbpi.value.as_slice(), self.android.value.as_slice()))
                }
                Some(_) => return Err(Error::Protocol),
                None => None,
            };
            self.table.set_common(catalogues)?;
            self.common = next;
        }
        self.confirm_seal()?;
        if let Some(value) = &self.initial {
            value.verify(&self.policy, INITIAL)?;
        }
        if let Some(file) = &self.common {
            file.verify(&self.policy, CATALOGUE)?;
        }
        if self.policy()? != current {
            return Err(Error::Stale);
        }
        Ok(current)
    }

    /// The automatic access point of each network, protocol and name.
    fn names(&mut self, homes: &[String]) -> Result<Vec<Option<(u8, String)>>> {
        let (inputs, _) = self.snapshot()?;
        let names = homes.iter().map(|home| {
            let apn = inputs.indexed(home)?;
            let (kind, name, ..) = apn.fields();
            Some((kind, name.to_owned()))
        });
        Ok(names.collect())
    }

    pub fn snapshot(&mut self) -> Result<(Inputs<'_>, bool)> {
        let policy = match self.refresh() {
            Ok(policy) => policy,
            Err(error) => {
                self.revoke();
                return Err(error);
            }
        };
        // Only consecutive identical snapshots share a revision. The
        // prepared packet retains a Weak reference, never a document.
        if self
            .observed
            .as_ref()
            .is_some_and(|(old, _)| old != &policy)
        {
            self.observed = None;
        }
        let (_, revision) = self.observed.get_or_insert_with(|| (policy, Arc::new(())));
        Ok((
            Inputs {
                mbpi: &self.mbpi.value,
                android: &self.android.value,
                data: match &self.data {
                    _ if policy.manual.is_none() && !self.table.is_empty() => {
                        let data = self.data.as_ref().map_or(EMPTY, |data| &data.value);
                        Input::Common(data, &self.table)
                    }
                    Some(data) => Input::Bytes(&data.value),
                    None => Input::Missing,
                },
                initial: Input::ObservedInitial {
                    bytes: self.initial.as_ref().map(|s| s.value.as_slice()),
                    revision,
                },
                override_exists: policy.manual.is_some(),
            },
            policy.disabled.is_none(),
        ))
    }
}

/// How the choice for a card relates to what was there without it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardUse {
    /// The administrator's own access point comes first.
    Manual,
    /// The data index settles this network. The choice only informs.
    Index,
    /// The choice for the card is in use.
    Card,
    /// There is no choice, or two cards of one network disagree.
    Nothing,
}

impl super::Files {
    /// Set or withdraw the access point which a carrier table has for the
    /// card in `slot`. Returns its use, the name in use for its network and
    /// whether any automatic selection changed.
    pub fn card_apn(
        &mut self,
        slot: Slot,
        card: Option<CardApn>,
    ) -> Result<(CardUse, Option<String>, bool)> {
        let storage = &mut self.storage;
        let home = card.as_ref().map(|c| c.home().to_owned());
        let old = storage.table.set_card(slot, None);
        let homes: Vec<String> = old
            .iter()
            .map(|c| c.home().to_owned())
            .chain(home.clone())
            .collect();
        storage.table.set_card(slot, old);
        let before = storage.names(&homes);
        // From here on the old card is gone, whatever can be read now.
        storage.table.set_card(slot, card);
        let after = storage.names(&homes)?;
        let changed = before.ok().as_ref() != Some(&after);
        if changed {
            // A prepared attach must not outlive the choice it came from.
            storage.observed = None;
        }
        let Some(home) = home else {
            return Ok((CardUse::Nothing, None, changed));
        };
        if storage.snapshot()?.0.override_exists {
            return Ok((CardUse::Manual, None, changed));
        }
        // What the index alone says, without either card.
        let cards = Slot::ALL.map(|s| storage.table.set_card(s, None));
        let index = storage.names(std::slice::from_ref(&home));
        for (slot, card) in Slot::ALL.into_iter().zip(cards) {
            storage.table.set_card(slot, card);
        }
        let used = after.into_iter().next_back().flatten();
        let how = match &used {
            None => CardUse::Nothing,
            Some(_) if index?.first() == Some(&used) => CardUse::Index,
            Some(_) => CardUse::Card,
        };
        Ok((how, used.map(|(_, name)| name), changed))
    }

    /// Validate the admitted sources before allowing reuse of the public
    /// XML plan. Unchanged files are checked by stamps, never read in full
    /// again. Consumers keep only a Weak reference to this owner's seal.
    pub fn with_catalogues<R>(
        &mut self,
        use_catalogues: impl FnOnce(&[u8], &[u8], &Arc<()>) -> R,
    ) -> Result<R> {
        let storage = &mut self.storage;
        storage.snapshot()?;
        let id = storage.catalogues_id.get_or_insert_with(|| Arc::new(()));
        let result = use_catalogues(&storage.mbpi.value, &storage.android.value, id);
        // Parsing large XML documents can span a replacement. A plan must
        // not escape if either pinned source changed while it was built.
        storage.confirm_seal()?;
        Ok(result)
    }
}
