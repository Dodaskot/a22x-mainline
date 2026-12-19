use crate::{
    need,
    nm::{nm_caller, valid_path, Connection},
    within, Binding, Error, Operation, Outcome, Setting, Slot, PORTS, READ_BUDGET_NS, SEC,
};

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Choice<'a> {
    selected: Option<Slot>,
    enabled: [Option<bool>; 2],
    paths: [Option<&'a str>; 2],
    pub(crate) unique_high: Option<(&'a str, u64)>,
}

impl<'a> Choice<'a> {
    pub fn selected(self) -> Option<Slot> {
        self.selected
    }
    /// A single enabled high-priority path with a stable VersionId on
    /// the selected slot. Two high slots or two enabled high profiles
    /// never grant automatic recovery, regardless of sorting order.
    pub fn unique_high(self) -> Option<(&'a str, u64)> {
        self.selected?;
        self.unique_high
    }

    pub fn enabled(self) -> [Option<bool>; 2] {
        self.enabled
    }
    pub fn paths(self) -> [Option<&'a str>; 2] {
        self.paths
    }
}

/// The adapter supplies the complete ListConnections result. Read the
/// VersionId before each GetSettings and again for every matching profile
/// after all settings have been read. The unique NM owner must not change.
pub fn nm_choice<'a>(
    owner: &str,
    entries: &[Connection<'a>],
    last_owner: &str,
) -> Result<Choice<'a>, Error> {
    need(nm_caller(owner, last_owner) && entries.len() <= 256)?;
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_unstable_by_key(|e| e.path);
    let mut previous = None;
    let mut high = [false; 2];
    let mut preferred = None;
    let mut ambiguous = false;
    let mut enabled = [None; 2];
    let mut paths = [None; 2];
    for entry in sorted {
        need(valid_path(entry.path, "Settings") && previous != Some(entry.path))?;
        previous = Some(entry.path);
        let Some((slot, auto, priority)) = entry.choice()? else {
            continue;
        };
        let k = slot as usize;
        high[k] |= priority;
        if priority && auto {
            ambiguous |= preferred.replace((entry.path, entry.version)).is_some();
        }
        enabled[k] = Some(enabled[k].unwrap_or(false) || auto);
        if auto && paths[k].is_none() {
            paths[k] = Some(entry.path);
        }
    }
    let selected = match high {
        [true, false] => Some(Slot::One),
        [false, true] => Some(Slot::Two),
        _ => None,
    };
    Ok(Choice {
        unique_high: if ambiguous { None } else { preferred },
        selected,
        enabled,
        paths,
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Target<'a> {
    pub interface: &'static str,
    pub path: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Store {
    pub op: Operation,
    pub selected: Slot,
}

impl Store {
    pub fn content(self) -> &'static [u8] {
        match self.selected {
            Slot::One => b"1\n",
            Slot::Two => b"2\n",
        }
    }
}

/// A per-bus settings reader. Only positive edges from a stable GNOME
/// choice may replace a manual preference. The owner performs atomic I/O.
pub struct Settings {
    derived: Option<Slot>,
    enabled: [Option<bool>; 2],
    paths: [Option<Box<str>>; 2],
    quiet: Option<u64>,
    next: u64,
    again: bool,
    read: Option<(Operation, u64)>,
    writing: Option<Store>,
    uncertain: Option<Store>,
    last_serial: u64,
    retired: [u64; 2],
}

impl Settings {
    pub fn new(file: Setting<'_>) -> Self {
        Self {
            derived: file.explicit(),
            enabled: [None; 2],
            paths: [None, None],
            quiet: None,
            next: 0,
            again: false,
            read: None,
            writing: None,
            uncertain: None,
            last_serial: 0,
            retired: [0; 2],
        }
    }

    pub fn derived(&self) -> Option<Slot> {
        self.derived
    }
    pub fn enabled(&self) -> [Option<bool>; 2] {
        self.enabled
    }

    pub fn reconnect_target(&self, slot: Slot) -> Option<Target<'_>> {
        let k = slot as usize;
        (self.enabled[k] != Some(false)).then(|| Target {
            interface: PORTS[k],
            path: self.paths[k].as_deref(),
        })
    }

    /// The first signal opens the quiet window. Later signals coalesce
    /// without perpetually postponing the read.
    pub fn changed(&mut self, now_ns: u64) {
        self.quiet
            .get_or_insert(now_ns.saturating_add(1_500_000_000));
    }

    pub fn poll(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        connected: bool,
    ) -> Result<Option<Operation>, Error> {
        if binding.generation <= self.retired[binding.slot as usize] || serial <= self.last_serial {
            return Err(Error::Stale);
        }
        if self
            .read
            .is_some_and(|(_, start)| now_ns >= start.saturating_add(READ_BUDGET_NS))
        {
            self.read = None;
        }
        let quiet = self.quiet.is_some_and(|t| now_ns >= t);
        if !quiet && now_ns < self.next && !self.again {
            return Ok(None);
        }
        if quiet {
            self.quiet = None;
        }
        if self.read.is_some() || self.writing.is_some() || self.uncertain.is_some() {
            self.again = true;
            return Ok(None);
        }
        self.next = now_ns.saturating_add(30 * SEC);
        self.again = false;
        if !connected {
            return Ok(None);
        }
        self.last_serial = serial;
        self.retired[binding.slot as usize] = binding.generation - 1;
        let op = Operation { binding, serial };
        self.read = Some((op, now_ns));
        Ok(Some(op))
    }

    /// On incomplete/refused reads keep both the previous enabled flags
    /// and the previous target paths. No partial observation is applied.
    pub fn complete(
        &mut self,
        op: Operation,
        now_ns: u64,
        result: Result<Choice<'_>, Error>,
        file: Setting<'_>,
    ) -> Result<Option<Store>, Error> {
        let (expected, started) = self.read.ok_or(Error::Stale)?;
        if op != expected {
            return Err(Error::Stale);
        }
        self.read = None;
        within(started, now_ns, READ_BUDGET_NS)?;
        let choice = result?;
        self.enabled = choice.enabled;
        for (old, new) in self.paths.iter_mut().zip(choice.paths) {
            if old.as_deref() != new {
                *old = new.map(Into::into);
            }
        }
        let Some(selected) = choice.selected else {
            return Ok(None);
        };
        if self.derived == Some(selected) {
            return Ok(None);
        }
        if file.explicit() == Some(selected) {
            self.derived = Some(selected);
            return Ok(None);
        }
        let store = Store { op, selected };
        self.writing = Some(store);
        Ok(Some(store))
    }

    pub fn stored(&mut self, op: Operation, outcome: Outcome) -> Result<(), Error> {
        let store = self.writing.ok_or(Error::Stale)?;
        if store.op != op {
            return Err(Error::Stale);
        }
        self.writing = None;
        match outcome {
            Outcome::Confirmed => self.derived = Some(store.selected),
            // Nothing was written, a busy modem refused it. The choice of
            // the user should not wait for the next regular reading.
            Outcome::Rejected => self.next = self.next.saturating_sub(28 * SEC),
            Outcome::Unknown => self.uncertain = Some(store),
        }
        Ok(())
    }

    pub fn uncertain(&self) -> Option<Store> {
        self.uncertain
    }

    pub fn reconciled(&mut self, op: Operation, file: Setting<'_>) -> Result<(), Error> {
        let store = self.uncertain.ok_or(Error::Stale)?;
        if store.op != op {
            return Err(Error::Stale);
        }
        if file.explicit() == Some(store.selected) {
            self.derived = Some(store.selected);
        } else if !matches!(file, Setting::Missing) && file.explicit().is_none() {
            return Err(Error::WrongState);
        }
        self.uncertain = None;
        Ok(())
    }

    pub fn interrupt(&mut self, binding: Binding) {
        let k = binding.slot as usize;
        if binding.generation <= self.retired[k] {
            return;
        }
        self.retired[k] = binding.generation;
        // A single ListConnections walk covers both SIMs. A replacement of
        // either invalidates that walk, even if its poll started on the peer.
        self.read = None;
        self.paths[k] = None;
        self.enabled[k] = None;
        self.again = true;
        self.quiet = None;
        if self
            .writing
            .is_some_and(|s| s.op.binding.slot == binding.slot || s.selected == binding.slot)
        {
            self.uncertain = self.writing.take();
        }
    }

    /// On release, including a subsequent reacquisition by the same sender,
    /// invalidate every cached path and pending reply from the old bus.
    pub fn owner_changed(&mut self) {
        self.read = None;
        if let Some(store) = self.writing.take() {
            self.uncertain = Some(store);
        }
        self.paths = [None, None];
        self.enabled = [None; 2];
        self.again = true;
        self.quiet = None;
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.writing.is_some() || self.uncertain.is_some() {
            return None;
        }
        let due = match self.read {
            Some((_, start)) => start.saturating_add(READ_BUDGET_NS),
            None if self.again => 0,
            None => self.next,
        };
        Some(self.quiet.map_or(due, |t| t.min(due)))
    }
}
