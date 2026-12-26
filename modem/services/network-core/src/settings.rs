use crate::{
    need,
    nm::{nm_caller, valid_path, Connection, PREFERRED},
    within, Binding, Error, Operation, Outcome, Setting, Slot, PORTS, READ_BUDGET_NS, SEC,
};

/// One monitored, enabled profile in lexical path order. Only used
/// to correlate notifications. Reconnect still uses the selected path.
type WatchedProfile<T> = (Slot, T, u64);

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
    read_choice(owner, entries, last_owner, |_, _, _| {})
}

fn read_choice<'a>(
    owner: &str,
    entries: &[Connection<'a>],
    last_owner: &str,
    mut observe: impl FnMut(WatchedProfile<&'a str>, bool, bool),
) -> Result<Choice<'a>, Error> {
    need(nm_caller(owner, last_owner) && entries.len() <= 256)?;
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_unstable_by_key(|e| e.path);
    let mut previous = None;
    let mut high = [false; 2];
    let mut stale = [false; 2];
    let mut unclear = false;
    let mut preferred = None;
    let mut ambiguous = false;
    let mut enabled = [None; 2];
    let mut paths = [None; 2];
    let mut high_path = [false; 2];
    for entry in sorted {
        need(valid_path(entry.path, "Settings") && previous != Some(entry.path))?;
        previous = Some(entry.path);
        let Some((slot, auto, metric)) = entry.choice()? else {
            continue;
        };
        let k = slot as usize;
        let priority = metric == Some(PREFERRED);
        observe((slot, entry.path, entry.version), auto, priority);
        if auto {
            high[k] |= priority;
        } else {
            stale[k] |= priority;
            unclear |= metric.is_none();
        }
        if priority && auto {
            ambiguous |= preferred.replace((entry.path, entry.version)).is_some();
        }
        enabled[k] = Some(enabled[k].unwrap_or(false) || auto);
        // The profile the settings chose for data comes first: it is the
        // one to activate after the data moved to this SIM.
        if auto && (paths[k].is_none() || priority && !high_path[k]) {
            paths[k] = Some(entry.path);
            high_path[k] = priority;
        }
    }
    // Settings moves the preference between the profiles in use. One that
    // was switched off for another profile keeps its old value, and must not
    // outvote an enabled one. It speaks only where no enabled profile does:
    // then the data of the chosen SIM is off.
    if high == [false; 2] {
        if unclear {
            return Err(Error::Rejected);
        }
        high = stale;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Reading(Operation),
    /// The matching profile version and the initial walk's deadline.
    Verified(Operation, u64, u64),
    /// A choice restricted to this confirmed move. While unsettled it
    /// authorizes nothing. Only a matching full walk may retain it.
    Review(Operation, u64, u64, Operation),
    /// A locally refused Store did not write. Not valid for any action
    /// until a new full walk and Store confirm the very same choice.
    Refused(Operation, u64, u64),
}

/// Only advances a full survey. The original coalescing deadline stays
/// armed until both paths have been independently confirmed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pair {
    /// A monitored change was read in full and then persisted. It can
    /// start another pair, but does not count as a clean periodic read.
    Persisted,
    First(usize),
    Ready(u64, [usize; 2]),
    Survey([usize; 2]),
}

/// A watched, persisted change of data SIM, matched to a single reconnect.
/// Only the lane owner can issue this after a confirmed move. Borrow the
/// exact profile rather than carrying a general permission to activate.
pub struct SelectedProfile<'a> {
    op: Operation,
    path: &'a str,
    version: u64,
}

impl SelectedProfile<'_> {
    pub fn matches(self, op: Operation, path: &str, version: u64) -> bool {
        self.op == op && self.path == path && self.version == version
    }
}

/// A per-bus settings reader. Only positive edges from a stable GNOME
/// choice may replace a manual preference. The owner performs atomic I/O.
pub struct Settings {
    /// Only monitored owners receive edits and owner changes in order.
    watched: bool,
    /// Last clean selection and the independently rechecked profile version.
    clean: Option<(Slot, u64)>,
    /// A monitored profile edit, kept only through its own confirmed Store.
    edit: Option<Edit>,
    /// Absolute limit for fresh lane samples following the watched choice.
    sample_until: u64,
    derived: Option<Slot>,
    enabled: [Option<bool>; 2],
    paths: [Option<Box<str>>; 2],
    profiles: Vec<WatchedProfile<Box<str>>>,
    quiet: Option<u64>,
    pair: Option<Pair>,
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
            watched: false,
            clean: None,
            edit: None,
            sample_until: 0,
            derived: file.explicit(),
            enabled: [None; 2],
            paths: [None, None],
            profiles: Vec::new(),
            quiet: None,
            pair: None,
            next: 0,
            again: false,
            read: None,
            writing: None,
            uncertain: None,
            last_serial: 0,
            retired: [0; 2],
        }
    }

    /// Only for an owner keeping the full NetworkManager watch installed.
    /// Two identical, unambiguous walks make the periodic read a fallback.
    /// Edits and ownership changes still have their own, earlier deadlines.
    pub fn watched(file: Setting<'_>) -> Self {
        Self {
            watched: true,
            ..Self::new(file)
        }
    }

    pub fn derived(&self) -> Option<Slot> {
        self.derived
    }
    /// A distinct, persisted choice following a move to the other SIM.
    /// This describes ordering only, it cannot authorize a lane write.
    pub(crate) fn chose_after(&self, moved: Operation, target: Slot) -> bool {
        !self.unsettled()
            && self.uncertain.is_none()
            && self.derived == Some(target)
            && matches!(self.edit, Some(Edit::Verified(op, _, _))
                if op.binding == moved.binding && op.serial > moved.serial)
    }

    pub(crate) fn selected_profile(
        &mut self,
        from: Binding,
        moved: Operation,
        op: Operation,
        now_ns: u64,
    ) -> Option<SelectedProfile<'_>> {
        let version = self.selected_version(from, moved, op, now_ns)?;
        self.edit = None;
        let path = self.reconnect_target(op.binding.slot)?.path?;
        Some(SelectedProfile { op, path, version })
    }

    pub(crate) fn selected_version(
        &self,
        from: Binding,
        moved: Operation,
        op: Operation,
        now_ns: u64,
    ) -> Option<u64> {
        let (edit, version, until) = match self.edit? {
            Edit::Verified(edit, version, until) => (edit, version, until),
            Edit::Review(edit, version, until, last) if last == moved => (edit, version, until),
            _ => return None,
        };
        let slot = op.binding.slot;
        // A recheck cannot extend the original deadline, even if it
        // completed while another action was still in flight.
        if self.unsettled()
            || self.uncertain.is_some()
            || self.again
            || now_ns >= self.next.min(until)
            || self.derived != Some(slot)
            || from != edit.binding
            || from.slot == slot
            || edit.serial >= moved.serial
            || moved.serial >= op.serial
            || moved.binding != op.binding
        {
            return None;
        }
        Some(version)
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

    /// A changed choice may still be on its way: profiles changed and not
    /// yet read, a read under way, or a choice being stored.
    pub fn unsettled(&self) -> bool {
        self.quiet.is_some() || self.read.is_some() || self.writing.is_some()
    }

    pub(crate) fn reviewing_move(&self, now_ns: u64) -> bool {
        self.unsettled()
            && matches!(self.edit, Some(Edit::Review(_, _, until, _)) if now_ns < until)
    }

    pub(crate) fn review_move(&mut self, moved: Operation, now_ns: u64) {
        let prior = self.edit;
        self.changed(now_ns);
        if self.read.is_some() || self.writing.is_some() || self.uncertain.is_some() || self.again {
            return;
        }
        self.edit = match prior {
            Some(Edit::Verified(old, version, until))
                if old.serial < moved.serial
                    && old.binding.slot != moved.binding.slot
                    && self.derived == Some(moved.binding.slot)
                    && now_ns < until =>
            {
                Some(Edit::Review(old, version, until, moved))
            }
            Some(Edit::Review(_, _, until, last)) if last == moved && now_ns < until => prior,
            _ => None,
        };
    }

    /// The first signal opens the quiet window. Later signals coalesce
    /// without perpetually postponing the read.
    pub fn changed(&mut self, now_ns: u64) {
        self.changed_profile(now_ns, None);
    }

    fn edit_index(&self, path: &str) -> Option<usize> {
        if self.profiles.is_empty() {
            return self.paths.iter().position(|p| p.as_deref() == Some(path));
        }
        self.profiles.iter().position(|(slot, name, _)| {
            name.as_ref() == path
                && (Some(*slot) != self.derived
                    || self.paths[*slot as usize].as_deref() == Some(path))
        })
    }

    fn same_profiles(
        &self,
        edits: [usize; 2],
        choice: Choice<'_>,
        profiles: &[WatchedProfile<&str>],
    ) -> bool {
        if self.profiles.len() != profiles.len() {
            return false;
        }
        if profiles.is_empty() {
            return self.paths.each_ref().map(|p| p.as_deref()) == choice.paths;
        }
        // Only the two signalled paths may exchange 1040. Re-sorting
        // demoted paths by name cannot change who was edited. Every
        // other path must stay on the same slot and version.
        let Some((new, _)) = choice.unique_high() else {
            return false;
        };
        let Some(old) = self.derived.and_then(|s| self.paths[s as usize].as_deref()) else {
            return false;
        };
        self.profiles.iter().zip(profiles).enumerate().all(
            |(i, ((slot, path, version), (s, p, v)))| {
                if slot != s || path.as_ref() != *p {
                    return false;
                }
                if edits.contains(&i) {
                    (*p == new || *p == old) && v > version
                } else {
                    *p != new && *p != old && v == version
                }
            },
        )
    }

    /// A fixed diagnostic category only. This reports no profile value,
    /// path, card or version and must not be used to authorize an edit.
    pub fn edit_state(&self, updated: Option<&str>) -> &'static str {
        match self.pair {
            Some(Pair::Survey(_)) => "survey",
            Some(Pair::Ready(..)) => "ready",
            Some(Pair::First(_)) => "first",
            _ if !self.watched => "unwatched",
            _ if self.again || self.uncertain.is_some() => "pending",
            _ if self.unsettled() => "busy",
            _ if self.enabled != [Some(true); 2] => "disabled",
            _ if updated.is_none() => "indirect",
            _ if updated.and_then(|p| self.edit_index(p)).is_none() => "unmatched",
            Some(Pair::Persisted) => "persisted",
            _ if self.clean.is_some() => "stable",
            _ => "unconfirmed",
        }
    }

    /// The caller passes a path only for an authenticated, well-formed
    /// NM Updated signal. Two different known paths can finish the burst
    /// early. All other changes use the first signal's original deadline.
    pub fn changed_profile(&mut self, now_ns: u64, updated: Option<&str>) {
        let path = updated.and_then(|path| self.edit_index(path));
        self.pair = match (self.pair, path) {
            (Some(Pair::Survey(_)), _) => self.pair, // clear edit below to discard the result
            (Some(Pair::First(first)), Some(next))
                if first != next
                    && (self.profiles.is_empty()
                        || self.profiles[first].0 != self.profiles[next].0) =>
            {
                Some(Pair::Ready(now_ns, [first, next]))
            }
            (None | Some(Pair::Persisted), Some(k))
                if self.watched
                    && (self.clean.is_some() || self.pair == Some(Pair::Persisted))
                    && self.enabled == [Some(true); 2]
                    && !self.unsettled()
                    && !self.again
                    && self.uncertain.is_none() =>
            {
                Some(Pair::First(k))
            }
            _ => None,
        };
        self.clean = None;
        self.edit = None;
        self.quiet
            .get_or_insert(now_ns.saturating_add(1_500_000_000));
    }

    // A scheduled fallback midway through a watched edit can persist
    // the new SIM before the watched walk, losing its one-shot reconnect.
    // Keep initial and forced reads immediate and preserve read timeouts.
    fn survey_due_ns(&self) -> u64 {
        if self.again {
            return 0;
        }
        if let (Some(at), Some(Pair::Ready(now, _))) = (self.quiet, self.pair) {
            return at.min(now);
        }
        match self.quiet {
            Some(at) if self.watched && self.next != 0 => at,
            Some(at) => self.next.min(at),
            None => self.next,
        }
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
            self.pair = None;
            self.edit = None;
            self.clean = None;
        }
        if matches!(self.pair, Some(Pair::Survey(_))) || now_ns < self.survey_due_ns() {
            return Ok(None);
        }
        let quiet = self.quiet.is_some_and(|t| now_ns >= t);
        let early = match self.pair.take() {
            Some(Pair::Ready(_, edits)) if !quiet => Some(edits),
            _ => None,
        };
        if quiet {
            self.quiet = None;
        }
        if self.read.is_some() || self.writing.is_some() || self.uncertain.is_some() {
            self.again = true;
            return Ok(None);
        }
        let prior = self.edit.take();
        self.next = now_ns.saturating_add(30 * SEC);
        self.again = false;
        if !connected {
            self.clean = None;
            return Ok(None);
        }
        self.last_serial = serial;
        self.retired[binding.slot as usize] = binding.generation - 1;
        let op = Operation { binding, serial };
        if let Some(edits) = early {
            self.pair = Some(Pair::Survey(edits));
        }
        self.edit = match prior {
            Some(Edit::Review(_, _, _, moved))
                if self.watched && quiet && moved.binding == binding && moved.serial < serial =>
            {
                prior
            }
            _ if self.watched && (quiet || early.is_some()) => Some(Edit::Reading(op)),
            Some(Edit::Refused(..)) => prior,
            _ => None,
        };
        self.read = Some((op, now_ns));
        Ok(Some(op))
    }

    /// Complete a monitored, owner-fenced snapshot. The enabled set
    /// stays local to Settings so ordinary Choice values remain Copy.
    pub fn complete_profiles(
        &mut self,
        op: Operation,
        now_ns: u64,
        file: Setting<'_>,
        owner: &str,
        entries: &[Connection<'_>],
        last_owner: &str,
    ) -> Result<Option<Store>, Error> {
        let mut profiles = Vec::new();
        let mut explicit = self.watched;
        let choice = read_choice(owner, entries, last_owner, |profile, auto, priority| {
            if explicit && auto {
                profiles.push(profile);
            } else if priority {
                explicit = false;
            }
        });
        // A single pair uses the existing direct comparison. An implicit
        // metric of an enabled profile has already invalidated the choice.
        if !explicit
            || profiles.len() <= Slot::ALL.len()
            || !choice
                .as_ref()
                .is_ok_and(|c| c.unique_high().is_some() && c.enabled == [Some(true); 2])
        {
            profiles.clear();
        }
        self.finish_profiles(op, now_ns, choice, file, &profiles)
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
        self.finish_profiles(op, now_ns, result, file, &[])
    }

    fn finish_profiles(
        &mut self,
        op: Operation,
        now_ns: u64,
        result: Result<Choice<'_>, Error>,
        file: Setting<'_>,
        profiles: &[WatchedProfile<&str>],
    ) -> Result<Option<Store>, Error> {
        let (expected, started) = self.read.ok_or(Error::Stale)?;
        if op != expected {
            return Err(Error::Stale);
        }
        self.read = None;
        let edit = self.edit.take();
        let prior = self.clean.take();
        let pair = self.pair.take();
        within(started, now_ns, READ_BUDGET_NS)?;
        let choice = result?;
        if let Some(Pair::Survey(edits)) = pair {
            // A partial, interrupted or ambiguous edit cannot change
            // preferences. Leave the original full walk scheduled.
            if edit != Some(Edit::Reading(op))
                || self.again
                || self.derived != Some(op.binding.slot)
                || file.explicit() != self.derived
                || choice.selected() == self.derived
                || choice.unique_high().is_none()
                || self.enabled != choice.enabled
                || !self.same_profiles(edits, choice, profiles)
            {
                return Ok(None);
            }
            self.quiet = None;
        }
        // A busy writer may refuse before dispatch. The scheduled walk
        // still reads all paths and both owner/version fences afresh.
        // It must not extend the lifetime of the initial watched edit.
        let edited_until = match edit {
            Some(Edit::Reading(read)) if read == op => Some(self.next),
            Some(Edit::Review(_, version, until, moved)) => {
                if self.quiet.is_none()
                    && !self.again
                    && now_ns < until
                    && self.derived == Some(moved.binding.slot)
                    && choice.selected() == self.derived
                    && file.explicit() == self.derived
                    && self.enabled == choice.enabled
                    && self.paths.each_ref().map(|p| p.as_deref()) == choice.paths
                    && choice.unique_high().is_some_and(|(_, v)| v == version)
                {
                    self.edit = edit;
                }
                // A new choice of the other SIM still requires its own Store.
                Some(self.next)
            }
            Some(Edit::Refused(old, version, until))
                if old.binding == op.binding
                    && old.serial < op.serial
                    && now_ns < until
                    && self.enabled == choice.enabled
                    && self.paths.each_ref().map(|p| p.as_deref()) == choice.paths
                    && choice.unique_high().is_some_and(|(_, v)| v == version) =>
            {
                Some(until)
            }
            _ => None,
        };
        if self.watched && self.quiet.is_none() && !self.again {
            if let (Some(slot), Some((_, version))) = (choice.selected(), choice.unique_high()) {
                if self.derived == Some(slot) && file.explicit() == Some(slot) {
                    // This only postpones an unsolicited survey. Directed
                    // reads still check fresh versions and both bus owners.
                    let clean = Some((slot, version));
                    if prior == clean
                        && self.enabled == choice.enabled
                        && self.paths.each_ref().map(|p| p.as_deref()) == choice.paths
                    {
                        self.next = now_ns.saturating_add(300 * SEC);
                    }
                    self.clean = clean;
                }
            } else if let Some(slot) = choice.selected().filter(|&s| {
                // Data is off on the chosen SIM. Two equal readings: the
                // next change has its own signal, as with data on.
                self.derived == Some(s) && file.explicit() == Some(s)
            }) {
                if choice.enabled[slot as usize] == Some(false)
                    && self.enabled == choice.enabled
                    && self.paths.each_ref().map(|p| p.as_deref()) == choice.paths
                {
                    self.next = now_ns.saturating_add(300 * SEC);
                }
            }
        }
        self.profiles.truncate(profiles.len());
        for (i, &(slot, path, version)) in profiles.iter().enumerate() {
            if let Some(old) = self.profiles.get_mut(i) {
                old.0 = slot;
                if old.1.as_ref() != path {
                    old.1 = path.into();
                }
                old.2 = version;
            } else {
                self.profiles.push((slot, path.into(), version));
            }
        }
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
        if self.derived == Some(op.binding.slot) && file.explicit() == self.derived {
            if let (Some(until), Some((_, version))) = (edited_until, choice.unique_high()) {
                self.edit = Some(Edit::Verified(op, version, until));
                self.sample_until = now_ns.saturating_add(2 * SEC).min(until);
            }
        }
        let store = Store { op, selected };
        self.writing = Some(store);
        Ok(Some(store))
    }

    /// Read-only follow-up when MM could not supply a second sample.
    /// The budget starts at the watched walk, not at each busy turn.
    pub(crate) fn lane_sample(&self, from: Slot, target: Slot, now_ns: u64) -> Option<u64> {
        let Edit::Verified(edit, _, _) = self.edit? else {
            return None;
        };
        let next = now_ns.checked_add(450_000_000)?;
        (from == edit.binding.slot
            && self.derived == Some(target)
            && !self.unsettled()
            && !self.again
            && self.uncertain.is_none()
            && next <= self.sample_until)
            .then_some(next)
    }

    pub fn stored(&mut self, op: Operation, outcome: Outcome) -> Result<(), Error> {
        let store = self.writing.ok_or(Error::Stale)?;
        if store.op != op {
            return Err(Error::Stale);
        }
        self.writing = None;
        match outcome {
            Outcome::Confirmed => {
                self.derived = Some(store.selected);
                // A verified edit is invalidated by any intervening
                // notification. Never promote an initial or refused walk.
                if matches!(self.edit, Some(Edit::Verified(read, ..)) if read == op) {
                    self.pair = Some(Pair::Persisted);
                }
            }
            // Nothing was written, a busy modem refused it. The choice of
            // the user should not wait for the next regular reading.
            Outcome::Rejected => {
                self.edit = match self.edit {
                    Some(Edit::Verified(read, version, until)) if read == op => {
                        Some(Edit::Refused(op, version, until))
                    }
                    _ => None,
                };
                self.next = self.next.saturating_sub(28 * SEC);
            }
            Outcome::Unknown => {
                self.edit = None;
                self.uncertain = Some(store);
            }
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
        self.clean = None;
        self.edit = None;
        // A single ListConnections walk covers both SIMs. A replacement of
        // either invalidates that walk, even if its poll started on the peer.
        self.read = None;
        self.paths[k] = None;
        self.profiles.clear();
        self.enabled[k] = None;
        self.again = true;
        self.pair = None;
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
        self.clean = None;
        self.edit = None;
        self.read = None;
        if let Some(store) = self.writing.take() {
            self.uncertain = Some(store);
        }
        self.paths = [None, None];
        self.profiles.clear();
        self.enabled = [None; 2];
        self.again = true;
        self.pair = None;
        self.quiet = None;
    }

    /// Only the second distinct, verified update inside the quiet
    /// window can advance a scan. The fallback stays armed until poll.
    pub fn paired_deadline_ns(&self) -> Option<u64> {
        let Pair::Ready(at, _) = self.pair? else {
            return None;
        };
        (self.watched && self.read.is_none() && at < self.quiet? && self.deadline_ns() == Some(at))
            .then_some(at)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.writing.is_some() || self.uncertain.is_some() {
            return None;
        }
        let due = match self.read {
            Some((_, start)) => start.saturating_add(READ_BUDGET_NS),
            None => return Some(self.survey_due_ns()),
        };
        if matches!(self.pair, Some(Pair::Survey(_))) {
            return Some(due);
        }
        Some(self.quiet.map_or(due, |t| t.min(due)))
    }
}
