// SPDX-License-Identifier: GPL-2.0-or-later
//! Read-only IMS selection for the paired owner. An unavailable preference
//! denies IMS admission locally. It must not terminate MM or disable CS.
use super::super::missing;
use super::{bytes, mark, metadata, regular, require, stamp, Fail, Profile, Result, Slot, Stamp};
use a22x_ims_line_native::{Line, VoiceRow};
use a22x_ims_runtime::Binding;
use a22x_profile_index::{voice, Voice, MAX_DATA_BYTES};
use a22x_profile_service::Home;
use std::fs::{Metadata, OpenOptions};
use std::io::ErrorKind;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

const VOICE: &str = "etc/a22x/voice-sim";
const VOLTE: &str = "etc/a22x/volte";
/// The choice of one line, made in the settings, wins over the one above.
/// Two files, so that a change of one line leaves the other client running.
const MODEM_STATE: &str = "var/lib/a22x-modem";
const VOLTE_LINE: [&str; 2] = ["var/lib/a22x-modem/volte-1", "var/lib/a22x-modem/volte-2"];
// Without a voice choice the line of the data SIM carries calls, else SIM1.
// Without a VoLTE choice VoLTE is on (W08/W09: a new system works at once).
const DATA: &str = "etc/a22x/data-sim";
const FLIGHT: &str = "run/a22x-radio-off";
const FIRST: &str = "run/a22x-selected/lib/a22x-volte/media-stock.json";
const SECOND: &str = "run/a22x-selected/lib/a22x-volte2/media-stock.json";

/// Keep this snapshot with the admitted action. A new file with the same
/// bytes invalidates the old decision, as does a different admission owner.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Preferences {
    pub(crate) selected: Slot,
    // Outbound defaults choose where to dial. They do not designate
    // the only subscription allowed to receive a cellular registration.
    per_line: bool,
    pub(crate) switch_on: bool,
    /// Switched off during a conversation, which still keeps its line.
    held: bool,
    pub(crate) radio_blocked: bool,
    voice: Option<Stamp>,
    data: Option<Stamp>,
    volte: Option<Stamp>,
    flight: Option<Stamp>,
    writer: Stamp,
    media: Stamp,
}

impl Preferences {
    /// Compare immediately before the action. The caller still checks its
    /// Binding, current MM generation, deadlines and operation journal.
    pub(crate) fn confirm(&self, profile: &Profile) -> Result<()> {
        let current = if self.per_line {
            profile.ims_line_preferences(self.selected)?
        } else {
            profile.ims_preferences()?
        };
        require(*self == if self.held { current.held() } else { current })
    }

    /// For a line whose IMS does not use the cell. Both switches are about
    /// the cell, so a change of them does not end anything there.
    pub(crate) fn over_wifi(self) -> Self {
        Self {
            switch_on: true,
            held: false,
            radio_blocked: false,
            volte: None,
            flight: None,
            ..self
        }
    }

    fn held(self) -> Self {
        Self {
            switch_on: true,
            held: !self.switch_on,
            ..self
        }
    }

    /// What a conversation on this line goes on with after the choice of
    /// VoLTE, and nothing else, has changed since `old`. Flight mode, a new
    /// writer or another profile are never postponed.
    pub(crate) fn during_call(self, old: Self) -> Option<Self> {
        let rest = Self {
            volte: old.volte,
            switch_on: old.switch_on,
            held: old.held,
            ..self
        };
        (self.per_line && rest == old && old.switch_on && !old.radio_blocked).then(|| self.held())
    }

    fn unchanged(&self, profile: &Profile) -> Result<()> {
        require(
            present(profile, VOICE)? == self.voice
                && (self.voice.is_some() || present(profile, DATA)? == self.data)
                && volte(profile, self.per_line.then_some(self.selected))?.map(|(id, _)| id)
                    == self.volte
                && marker(profile)? == self.flight
                && profile.media_indices()?[self.selected as usize] == self.media
                && mark(&metadata(
                    profile.writer_lock.as_ref().ok_or(Fail::Policy)?,
                )?) == self.writer,
        )
    }
}

/// One no-follow observation per lookup. Only ENOENT selects a default.
/// A second independent walk still brackets every settings snapshot.
fn lookup(profile: &Profile, path: &Path) -> Result<Option<Metadata>> {
    profile.parents(path)?;
    match path.symlink_metadata() {
        Ok(md) => Ok(Some(md)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Fail::Policy),
    }
}

fn present(profile: &Profile, name: &str) -> Result<Option<Stamp>> {
    Ok(lookup(profile, &profile.root.join(name))?
        .as_ref()
        .map(mark))
}

fn optional(profile: &Profile, name: &str) -> Result<Option<(Stamp, Vec<u8>)>> {
    let path = profile.root.join(name);
    let Some(m) = lookup(profile, &path)? else {
        return Ok(None);
    };
    let mode = m.mode() & 0o7777;
    // The existing data-file contract permits owner-managed settings with
    // group/other read bits. No executable, special or extra write bits.
    regular(&m, profile.uid, mode)?;
    require(mode & 0o7133 == 0 && mode & 0o400 != 0 && (1..=4).contains(&m.len()))?;
    let id = mark(&m);
    let value = bytes(&path, profile.uid, Some(mode), 4)?;
    require(stamp(&path)? == id)?;
    Ok(Some((id, value)))
}

fn volte(profile: &Profile, line: Option<Slot>) -> Result<Option<(Stamp, Vec<u8>)>> {
    let own = match line {
        // Without the directory there is no choice of a line yet.
        Some(slot) if !missing(&profile.root.join(MODEM_STATE)) => {
            optional(profile, VOLTE_LINE[slot as usize])?
        }
        _ => None,
    };
    match own {
        Some(choice) => Ok(Some(choice)),
        None => optional(profile, VOLTE),
    }
}

fn slot(value: &[u8]) -> Result<Slot> {
    match value {
        b"1" | b"1\n" => Ok(Slot::One),
        b"2" | b"2\n" => Ok(Slot::Two),
        _ => Err(Fail::Policy),
    }
}

fn marker(profile: &Profile) -> Result<Option<Stamp>> {
    let Some(m) = lookup(profile, &profile.root.join(FLIGHT))? else {
        return Ok(None);
    };
    regular(&m, profile.uid, m.mode() & 0o7777)?;
    require(m.mode() & 0o7133 == 0 && m.len() == 0)?;
    Ok(Some(mark(&m)))
}

// One allocation, cleared on every exit including failed reads and parsing.
// Timers, USSI and the private audio descriptors have separate consumers.
// No consumer can retain a reference to the document.
struct Document(Vec<u8>);
impl Drop for Document {
    fn drop(&mut self) {
        self.0.fill(0);
        std::hint::black_box(&self.0);
    }
}

fn document(profile: &Profile, slot: Slot) -> Result<Document> {
    let own = match slot {
        Slot::One => FIRST,
        Slot::Two => SECOND,
    };
    let path = profile.root.join(own);
    profile.parents(&path)?;
    let m = path.symlink_metadata().map_err(|_| Fail::Policy)?;
    regular(&m, profile.uid, 0o600)?;
    let id = mark(&m);
    require(
        (1..=MAX_DATA_BYTES as u64).contains(&m.len())
            && profile.media_indices()?[slot as usize] == id,
    )?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(&path)
        .map_err(|_| Fail::Policy)?;
    require(mark(&metadata(&file)?) == id)?;
    let mut raw = Document(vec![0u8; m.len() as usize]);
    file.read_exact_at(&mut raw.0, 0)
        .map_err(|_| Fail::Policy)?;
    require(
        file.read_at(&mut [0u8], m.len())
            .map_err(|_| Fail::Policy)?
            == 0,
    )?;
    profile.parents(&path)?;
    require(mark(&metadata(&file)?) == id && stamp(&path)? == id)?;
    Ok(raw)
}

fn row<'a>(profile: &Profile, slot: Slot, home: &'a str) -> Result<Option<VoiceRow<'a>>> {
    voice_row(&document(profile, slot)?.0, home)
}

fn voice_row<'a>(raw: &[u8], home: &'a str) -> Result<Option<VoiceRow<'a>>> {
    match voice(raw, home) {
        Voice::Invalid => Err(Fail::Policy),
        Voice::Absent => Ok(None),
        Voice::Profile {
            secure_client_port,
            secure_server_port,
            ringing_timer,
            ringback_timer,
            subscriber_timer,
        } => Ok(Some(VoiceRow {
            plmn: home,
            secure_client_port,
            secure_server_port,
            ringing_timer,
            ringback_timer,
            subscriber_timer,
        })),
    }
}

fn checked_line<'a>(
    binding: Binding,
    home: &'a str,
    prefs: Preferences,
    mut current: impl FnMut() -> Option<(Binding, Home, Preferences)>,
    read: impl FnOnce(Slot, &'a str) -> Result<Option<VoiceRow<'a>>>,
) -> Result<Line> {
    require(binding.generation != 0 && binding.slot == prefs.selected)?;
    require(prefs.switch_on && !prefs.radio_blocked)?;
    let expected = Some((binding, Home::new(home).map_err(|_| Fail::Policy)?, prefs));
    require(current() == expected)?;
    let selected = read(binding.slot, home)?;
    let present = selected.is_some();
    let line = Line::new(binding, home, selected).map_err(|_| Fail::Policy)?;
    // Absent rows permit defaults. Invalid or foreign rows never do.
    require((!present || line.policy().from_profile) && current() == expected)?;
    Ok(line)
}

impl Profile {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ims_preferences(&self) -> Result<Preferences> {
        self.read_ims_preferences(None)
    }

    /// Whether VoLTE is on for this slot, and for one without a choice.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    pub(crate) fn volte_now(&self, slot: Slot) -> Option<(bool, bool)> {
        let on = |line| match volte(self, line).ok()?.as_ref().map(|(_, v)| v.as_slice()) {
            None | Some(b"on" | b"on\n") => Some(true),
            Some(b"off" | b"off\n") => Some(false),
            Some(_) => None,
        };
        Some((on(Some(slot))?, on(None)?))
    }

    /// Where the settings keep the choice of one line.
    pub(crate) fn volte_choice(&self, slot: Slot) -> std::path::PathBuf {
        self.root.join(VOLTE_LINE[slot as usize])
    }

    pub(crate) fn ims_line_preferences(&self, slot: Slot) -> Result<Preferences> {
        self.read_ims_preferences(Some(slot))
    }

    fn read_ims_preferences(&self, line: Option<Slot>) -> Result<Preferences> {
        self.ims_authority()?;
        let writer = mark(&metadata(self.writer_lock.as_ref().ok_or(Fail::Policy)?)?);
        let voice_choice = optional(self, VOICE)?;
        let data_choice = match voice_choice {
            Some(_) => None,
            None => optional(self, DATA)?,
        };
        let selected = match (&voice_choice, &data_choice) {
            (Some((_, value)), _) | (None, Some((_, value))) => slot(value)?,
            (None, None) => Slot::One,
        };
        let selected = line.unwrap_or(selected);
        let voice = voice_choice.map(|(id, _)| id);
        let data = data_choice.map(|(id, _)| id);
        let volte_choice = volte(self, line)?;
        let switch_on = match volte_choice.as_ref().map(|(_, v)| v.as_slice()) {
            None => true,
            Some(b"on" | b"on\n") => true,
            Some(b"off" | b"off\n") => false,
            Some(_) => return Err(Fail::Policy),
        };
        let volte = volte_choice.map(|(id, _)| id);
        let flight = marker(self)?;
        let mut result = Preferences {
            selected,
            per_line: line.is_some(),
            switch_on,
            held: false,
            radio_blocked: flight.is_some(),
            voice,
            data,
            volte,
            flight,
            writer,
            media: self.media_indices()?[selected as usize],
        };
        self.ims_authority()?;
        result.unchanged(self)?;
        // Validate the default files on each read. A new valid default
        // does not revoke a worker bound to this exact slot and HOME.
        if line.is_some() {
            result.voice = None;
            result.data = None;
        }
        Ok(result)
    }

    /// Resolve at most one USSI row on initial grant. A same-slot replacement
    /// may keep both the HOME and the preference stamps, so also recheck the
    /// exact active binding on each side of the bounded document read.
    pub(crate) fn ims_ussi<'a>(
        &self,
        prefs: Preferences,
        binding: Binding,
        home: &'a str,
        mut current: impl FnMut() -> Option<(Binding, Home, Preferences)>,
    ) -> Result<Option<(&'a str, &'static str)>> {
        require(binding.generation != 0 && binding.slot == prefs.selected)?;
        require(prefs.switch_on && !prefs.radio_blocked)?;
        let expected = Some((binding, Home::new(home).map_err(|_| Fail::Policy)?, prefs));
        require(current() == expected)?;
        prefs.confirm(self)?;
        let mode = a22x_profile_index::ussi(&document(self, binding.slot)?.0, home);
        require(current() == expected)?;
        prefs.confirm(self)?;
        Ok(mode.map(|mode| (home, mode)))
    }

    /// Selection, worker and HOME belong to the same admitted line. Only
    /// expose parsed fields to the synchronous audio constructor. No path,
    /// template or carrier table is embedded in the binary or exported.
    pub(crate) fn ims_media<R>(
        &self,
        prefs: Preferences,
        binding: Binding,
        home: &str,
        use_media: impl FnOnce(a22x_profile_index::Media<'_>) -> R,
    ) -> Result<R> {
        require(binding.generation != 0 && binding.slot == prefs.selected)?;
        require(prefs.switch_on && !prefs.radio_blocked)?;
        prefs.confirm(self)?;
        let raw = document(self, binding.slot)?;
        let media = a22x_profile_index::media(&raw.0, home).ok_or(Fail::Policy)?;
        prefs.confirm(self)?;
        Ok(use_media(media))
    }

    /// The running line can be reused only for this exact selection. Bind
    /// both sides of the bounded read to the current MM owner and HOME.
    pub(crate) fn ims_line_checked(
        &self,
        binding: Binding,
        home: &str,
        prefs: Preferences,
        current: impl FnMut() -> Option<(Binding, Home, Preferences)>,
    ) -> Result<Line> {
        prefs.confirm(self)?;
        let line = checked_line(binding, home, prefs, current, |slot, key| {
            row(self, slot, key)
        })?;
        prefs.confirm(self)?;
        Ok(line)
    }

    #[cfg(test)]
    fn ims_line(&self, binding: Binding, home: &str) -> Result<Line> {
        self.ims_line_checked(binding, home, self.ims_preferences()?, || {
            Some((binding, Home::new(home).ok()?, self.ims_preferences().ok()?))
        })
    }
}

/// Synthetic files for a bench of the whole manager: both lines admitted,
/// no worker and no node.
#[cfg(test)]
pub(crate) fn bench_profile() -> Profile {
    tests::bench()
}

#[cfg(test)]
mod tests {
    use super::super::super::JOURNAL;
    use super::*;
    use std::fs::{self, DirBuilder, Permissions};
    use std::os::unix::fs::{symlink, DirBuilderExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    const ONE: Binding = Binding {
        slot: Slot::One,
        generation: 7,
    };
    const TWO: Binding = Binding {
        slot: Slot::Two,
        generation: 7,
    };
    const HOME: &str = "00101";
    const ISOLATED: &str = "requires isolated UID 0 / GID 0 with synthetic TMPDIR";

    fn put(path: &Path, raw: &[u8], mode: u32) {
        assert!(path.starts_with("/synthetic"));
        fs::write(path, raw).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }
    fn table(port: &str) -> String {
        format!(
            r#"{{"voice_by_plmn":{{"00101":{{"secure_client_port":{port},"secure_server_port":6211,"ringing_timer":63,"ringback_timer":64,"subscriber_timer":65}},"001001":{{"secure_client_port":6300,"secure_server_port":6301,"ringing_timer":66,"ringback_timer":67,"subscriber_timer":68}}}}}}"#
        )
    }

    #[test]
    fn voice_selection_rechecks_both_slots_exact_home_and_profile_after_rollback() {
        fn read(slot: Slot, key: &str) -> Result<Option<VoiceRow<'_>>> {
            let raw = table(if slot == Slot::One { "6110" } else { "6210" });
            voice_row(raw.as_bytes(), key)
        }
        let stamp = |revision| Stamp(1, revision, 1, 0, 1);
        let home = Home::new(HOME).unwrap();
        let other_home = Home::new("001001").unwrap();
        for (binding, other, port) in [(ONE, TWO, 6110), (TWO, ONE, 6210)] {
            let prefs = Preferences {
                selected: binding.slot,
                per_line: false,
                switch_on: true,
                held: false,
                radio_blocked: false,
                voice: Some(stamp(1)),
                data: None,
                volte: Some(stamp(2)),
                flight: None,
                writer: stamp(3),
                media: stamp(4),
            };
            let current = Some((binding, home, prefs));
            let line = checked_line(binding, HOME, prefs, || current, read).unwrap();
            assert_eq!(line.policy().client, port);
            let next_card = Binding {
                generation: binding.generation + 1,
                ..binding
            };
            for after in [
                None,
                Some((other, home, prefs)),
                Some((binding, other_home, prefs)),
                Some((next_card, home, prefs)),
                Some((
                    binding,
                    home,
                    Preferences {
                        media: stamp(5),
                        ..prefs
                    },
                )),
                Some((
                    binding,
                    home,
                    Preferences {
                        voice: Some(stamp(6)),
                        ..prefs
                    },
                )),
            ] {
                let mut observations = [current, after].into_iter();
                assert!(
                    checked_line(binding, HOME, prefs, || observations.next().unwrap(), read)
                        .is_err()
                );
            }
            let changed = Preferences {
                media: stamp(5),
                ..prefs
            };
            let updated = Some((binding, home, changed));
            let line = checked_line(
                binding,
                HOME,
                changed,
                || updated,
                |slot, key| {
                    let raw = table(if slot == Slot::One { "6310" } else { "6410" });
                    voice_row(raw.as_bytes(), key)
                },
            )
            .unwrap();
            assert_eq!(line.policy().client, port + 200);
            // Same binding and restored public bytes, but a newly admitted
            // document. Neither the old decision nor the other SIM can win.
            let restored = Preferences {
                media: stamp(7),
                ..prefs
            };
            let live = Some((binding, home, restored));
            assert!(checked_line(binding, HOME, prefs, || live, |_, _| panic!()).is_err());
            assert!(checked_line(binding, HOME, changed, || live, |_, _| panic!()).is_err());
            let line = checked_line(binding, HOME, restored, || live, read).unwrap();
            assert_eq!(line.policy().client, port);
            assert!(checked_line(
                binding,
                HOME,
                restored,
                || live,
                |_, _| { voice_row(table("6110").as_bytes(), "001001") }
            )
            .is_err());
        }
    }
    fn synthetic(first: &[u8], second: &[u8]) -> Profile {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let base = PathBuf::from(std::env::var_os("TMPDIR").expect(ISOLATED));
        assert!(base == Path::new("/synthetic"));
        let md = base.symlink_metadata().unwrap();
        assert!(md.is_dir() && md.uid() == 0 && md.gid() == 0 && md.mode() & 0o7777 == 0o700);
        let root = base.join(format!(
            "ims-prefs-{}",
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        DirBuilder::new().mode(0o700).create(&root).unwrap();
        for name in [
            JOURNAL,
            "run/a22x-selected/lib/a22x-volte",
            "run/a22x-selected/lib/a22x-volte2",
            "etc/a22x",
        ] {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        put(&root.join(FIRST), first, 0o600);
        put(&root.join(SECOND), second, 0o600);
        put(&root.join(VOICE), b"1\n", 0o644);
        put(&root.join(VOLTE), b"on\n", 0o600);
        let mut p = Profile {
            root,
            uid: 0,
            paired: true,
            cs_multi: false,
            mode_read: false,
            masks: Default::default(),
            tracked: vec![],
            mutable_dirs: vec![],
            absent: vec![],
            writer_lock: None,
            inbox_dirs: Default::default(),
            interface: None,
        };
        for name in ["etc/a22x", "run"] {
            let path = p.root.join(name);
            let md = path.metadata().unwrap();
            p.mutable_dirs
                .push((path, md.dev(), md.ino(), md.mode(), md.gid()));
        }
        p.private_profiles().unwrap();
        p.acquire_writer().unwrap();
        p
    }
    pub(super) fn bench() -> Profile {
        let mut p = pair();
        p.mode_read = true;
        DirBuilder::new()
            .mode(0o700)
            .create(p.root.join(MODEM_STATE))
            .unwrap();
        p
    }
    fn pair() -> Profile {
        synthetic(table("6110").as_bytes(), table("6210").as_bytes())
    }
    fn replace(p: &Profile, name: &str) {
        let dst = p.root.join(name);
        let src = p.root.join("replacement");
        put(
            &src,
            &fs::read(&dst).unwrap(),
            dst.metadata().unwrap().mode() & 0o7777,
        );
        fs::rename(src, dst).unwrap();
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn both_registrations_survive_a_valid_default_change_but_still_check_policy() {
        let p = pair();
        let a = p.ims_line_preferences(Slot::One).unwrap();
        let b = p.ims_line_preferences(Slot::Two).unwrap();
        assert!(a.selected == Slot::One && b.selected == Slot::Two);
        assert!(a.switch_on && b.switch_on && !a.radio_blocked && !b.radio_blocked);
        assert!(p.ims_preferences().unwrap().selected == Slot::One);
        put(&p.root.join(VOICE), b"2\n", 0o600);
        assert!(p.ims_preferences().unwrap().selected == Slot::Two);
        a.confirm(&p).unwrap();
        b.confirm(&p).unwrap();
        put(&p.root.join(VOICE), b"3", 0o600);
        assert!(a.confirm(&p).is_err() && b.confirm(&p).is_err());
        put(&p.root.join(VOICE), b"2", 0o600);
        a.confirm(&p).unwrap();
        b.confirm(&p).unwrap();
        put(&p.root.join(VOLTE), b"on?", 0o600);
        assert!(a.confirm(&p).is_err() && b.confirm(&p).is_err());
        put(&p.root.join(VOLTE), b"off", 0o600);
        assert!(a.confirm(&p).is_err() && b.confirm(&p).is_err());
        for slot in Slot::ALL {
            assert!(!p.ims_line_preferences(slot).unwrap().switch_on);
        }
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn a_volte_choice_during_a_call_waits_for_its_end() {
        let p = pair();
        DirBuilder::new()
            .mode(0o700)
            .create(p.root.join(MODEM_STATE))
            .unwrap();
        for slot in Slot::ALL {
            let line = || p.ims_line_preferences(slot).unwrap();
            let old = line();
            put(&p.volte_choice(slot), b"off\n", 0o644);
            assert!(old.confirm(&p).is_err() && !line().switch_on);
            let kept = line().during_call(old).unwrap();
            assert!(kept.switch_on && kept != line());
            kept.confirm(&p).unwrap();
            // Every further look at the same choice agrees with the first.
            assert!(line().during_call(kept) == Some(kept));
            // Switched on again before the end: nothing is left to do.
            put(&p.volte_choice(slot), b"on\n", 0o644);
            assert!(kept.confirm(&p).is_err());
            assert!(line().during_call(kept) == Some(line()));
            // Flight mode and the other SIM are no such choice.
            let old = line();
            put(&p.volte_choice(slot), b"off\n", 0o644);
            put(&p.root.join(FLIGHT), b"", 0o600);
            assert!(line().during_call(old).is_none());
            fs::remove_file(p.root.join(FLIGHT)).unwrap();
            assert!(line().during_call(old).is_some());
            let other = Slot::ALL[1 - slot as usize];
            let other = p.ims_line_preferences(other).unwrap();
            assert!(other.during_call(old).is_none());
        }
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn the_volte_choice_of_one_line_leaves_the_other_client_alone() {
        let p = pair();
        let lines = || Slot::ALL.map(|s| p.ims_line_preferences(s).unwrap());
        // No directory, then an empty one: the choice of the phone counts.
        assert!(lines().iter().all(|l| l.switch_on));
        DirBuilder::new()
            .mode(0o700)
            .create(p.root.join(MODEM_STATE))
            .unwrap();
        let [one, two] = lines();
        put(&p.volte_choice(Slot::Two), b"off\n", 0o644);
        // Only the worker of the second line loses its decision.
        one.confirm(&p).unwrap();
        assert!(two.confirm(&p).is_err());
        let [one, two] = lines();
        assert!(one.switch_on && !two.switch_on);
        // The choice of the whole phone still carries the first line only.
        put(&p.root.join(VOLTE), b"off\n", 0o600);
        assert!(one.confirm(&p).is_err());
        two.confirm(&p).unwrap();
        put(&p.volte_choice(Slot::One), b"on\n", 0o644);
        let [one, two] = lines();
        assert!(one.switch_on && !two.switch_on);
        assert!(!p.ims_preferences().unwrap().switch_on);
        // An unreadable choice stops this line, not the other one.
        put(&p.volte_choice(Slot::Two), b"maybe", 0o644);
        assert!(p.ims_line_preferences(Slot::Two).is_err());
        one.confirm(&p).unwrap();
        fs::remove_file(p.volte_choice(Slot::Two)).unwrap();
        assert!(!p.ims_line_preferences(Slot::Two).unwrap().switch_on);
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn network_services_need_the_exact_word_of_the_administrator() {
        use a22x_line_services::Allowed;
        let p = pair();
        assert_eq!(p.line_services(), Allowed::Nothing);
        let path = p.root.join("etc/a22x/line-services");
        for (word, allowed) in [
            (b"read\n".as_slice(), Allowed::Read),
            (b"read", Allowed::Read),
            (b"change\n", Allowed::Change),
            (b"change", Allowed::Change),
            (b"", Allowed::Nothing),
            (b"yes\n", Allowed::Nothing),
            (b"Change\n", Allowed::Nothing),
            (b"change \n", Allowed::Nothing),
            (b"change\nread\n", Allowed::Nothing),
        ] {
            put(&path, word, 0o644);
            assert_eq!(p.line_services(), allowed);
        }
        put(&path, b"change\n", 0o666);
        assert_eq!(p.line_services(), Allowed::Nothing);
        fs::remove_file(&path).unwrap();
        symlink(p.root.join(VOICE), &path).unwrap();
        assert_eq!(p.line_services(), Allowed::Nothing);
    }

    /// A new installation has several calls on one SIM. The file can only take
    /// that away, and an unclear file does.
    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn several_calls_on_one_sim_are_on_until_the_file_says_no() {
        let p = pair();
        let path = p.root.join("var/lib/a22x-modem/ims-groups");
        let folder = path.parent().unwrap();
        if !folder.exists() {
            DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(folder)
                .unwrap();
        }
        assert!(p.ims_groups());
        for (text, on) in [
            (b"1\n".as_slice(), true),
            (b"0\n", false),
            (b"off\n", false),
            (b"1", false),
            (b"", false),
            (b"1\n1\n", false),
        ] {
            put(&path, text, 0o644);
            assert_eq!(p.ims_groups(), on, "{text:?}");
        }
        put(&path, b"1\n", 0o666);
        assert!(!p.ims_groups(), "writable by others");
        fs::remove_file(&path).unwrap();
        symlink(p.root.join(VOICE), &path).unwrap();
        assert!(!p.ims_groups());
        fs::remove_file(&path).unwrap();
        assert!(p.ims_groups());
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn a_carrier_table_of_the_administrator_replaces_that_of_the_release() {
        let p = pair();
        assert!(p.access_points().is_none() && p.carrier_profiles().is_none());
        let shared = p.root.join("run/a22x/share/a22x");
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(&shared)
            .unwrap();
        put(&shared.join("access-points"), b"release", 0o644);
        assert_eq!(p.access_points(), Some(Ok(b"release".to_vec())));
        assert!(p.carrier_profiles().is_none());
        let own = p.root.join("etc/a22x/access-points");
        put(&own, b"own", 0o600);
        assert_eq!(p.access_points(), Some(Ok(b"own".to_vec())));
        // Empty, or open to others: still not that of the release.
        put(&own, b"", 0o644);
        assert_eq!(p.access_points(), Some(Ok(Vec::new())));
        put(&own, b"own", 0o666);
        assert_eq!(p.access_points(), Some(Err(())));
        fs::remove_file(&own).unwrap();
        symlink(shared.join("access-points"), &own).unwrap();
        assert_eq!(p.access_points(), Some(Err(())));
        fs::remove_file(&own).unwrap();
        assert_eq!(p.access_points(), Some(Ok(b"release".to_vec())));
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn replacing_either_immutable_profile_revokes_the_paired_seal() {
        for target in [FIRST, SECOND] {
            let p = pair();
            let a = p.ims_line_preferences(Slot::One).unwrap();
            let b = p.ims_line_preferences(Slot::Two).unwrap();
            assert!(a.media != b.media);
            a.confirm(&p).unwrap();
            b.confirm(&p).unwrap();
            // The common package is admitted as an immutable pair. Hot
            // replacement of a SIM does not replace these files.
            replace(&p, target);
            assert!(a.confirm(&p).is_err() && b.confirm(&p).is_err());
        }
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn ussi_uses_only_the_current_slot_and_home() {
        let p = synthetic(
            br#"{"ussi_by_plmn":{"00101":"online","000101":"exempt"}}"#,
            br#"{"ussi_by_plmn":{"00101":"exempt","00102":"online"}}"#,
        );
        let first = p.ims_preferences().unwrap();
        let selected = || Some((ONE, Home::new(HOME).unwrap(), first));
        assert_eq!(
            p.ims_ussi(first, ONE, HOME, selected).unwrap(),
            Some((HOME, "online"))
        );
        assert!(p.ims_ussi(first, TWO, HOME, selected).is_err());
        assert!(p.ims_ussi(first, ONE, "000101", selected).is_err());
        assert!(p.ims_ussi(first, ONE, "", selected).is_err());
        assert_eq!(
            p.ims_ussi(first, ONE, "00102", || {
                Some((ONE, Home::new("00102").unwrap(), first))
            })
            .unwrap(),
            None
        );
        put(&p.root.join(VOICE), b"2", 0o600);
        assert!(p.ims_ussi(first, ONE, HOME, selected).is_err());
        let second = p.ims_preferences().unwrap();
        let selected = || Some((TWO, Home::new(HOME).unwrap(), second));
        assert_eq!(
            p.ims_ussi(second, TWO, HOME, selected).unwrap(),
            Some((HOME, "exempt"))
        );
        replace(&p, SECOND);
        assert!(p.ims_ussi(second, TWO, HOME, selected).is_err());
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn ussi_rechecks_the_line_after_reading_the_selected_profile() {
        let p = synthetic(br#"{"ussi_by_plmn":{"00101":"online"}}"#, b"{}");
        let prefs = p.ims_preferences().unwrap();
        let home = Home::new(HOME).unwrap();
        let snapshot = Some((ONE, home, prefs));
        for changed in [
            None,
            Some((TWO, home, prefs)),
            Some((
                Binding {
                    generation: ONE.generation + 1,
                    ..ONE
                },
                home,
                prefs,
            )),
            Some((ONE, Home::new("000101").unwrap(), prefs)),
            Some((
                ONE,
                home,
                Preferences {
                    switch_on: false,
                    ..prefs
                },
            )),
        ] {
            assert!(p.ims_ussi(prefs, ONE, HOME, || changed).is_err());
            let mut reads = 0;
            assert!(p
                .ims_ussi(prefs, ONE, HOME, || {
                    reads += 1;
                    if reads == 1 {
                        snapshot
                    } else {
                        changed
                    }
                })
                .is_err());
            assert_eq!(reads, 2);
        }
        let mut reads = 0;
        assert!(p
            .ims_ussi(prefs, ONE, HOME, || {
                reads += 1;
                if reads == 2 {
                    replace(&p, FIRST);
                }
                snapshot
            })
            .is_err());
        assert_eq!(reads, 2);
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn ussi_refuses_disabled_or_ambiguous_policy_without_a_sibling_fallback() {
        let valid = br#"{"ussi_by_plmn":{"00101":"online"}}"#;
        for bad in [
            b"{}".as_slice(),
            br#"{"ussi_by_plmn":{"00101":"online","0010\u0031":"exempt"}}"#,
            br#"{"ussi_by_plmn":{"00101":true}}"#,
            br#"{"ussi_by_plmn":{"00101":"online"}"#,
        ] {
            let p = synthetic(bad, valid);
            let prefs = p.ims_preferences().unwrap();
            let current = || Some((ONE, Home::new(HOME).unwrap(), prefs));
            assert_eq!(p.ims_ussi(prefs, ONE, HOME, current).unwrap(), None);
        }
        for (setting, value) in [(VOLTE, b"off".as_slice()), (FLIGHT, b"")] {
            let p = synthetic(valid, valid);
            put(&p.root.join(setting), value, 0o600);
            let prefs = p.ims_preferences().unwrap();
            assert!(p.ims_ussi(prefs, ONE, HOME, || panic!()).is_err());
        }
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn exact_slot_home_and_default_only_when_absent() {
        fn descriptors(value: u16) -> String {
            format!(
                r#"{{"call_info":"<local>","codec":"00","codec_nb":"01","dtmf":"02","rtcp":"03","rtcp_mt":"04","media_reset":"00<mno>","media_tail":"01<mno>","media_end":"02<mno>","mno_by_plmn":{{"00101":{value}}}}}"#
            )
        }
        let media = synthetic(descriptors(4).as_bytes(), descriptors(9).as_bytes());
        let pref = media.ims_preferences().unwrap();
        assert_eq!(media.ims_media(pref, ONE, HOME, |m| m.carrier).unwrap(), 4);
        assert!(media.ims_media(pref, TWO, HOME, |_| panic!()).is_err());
        put(&media.root.join(VOICE), b"2", 0o600);
        assert!(media.ims_media(pref, ONE, HOME, |_| panic!()).is_err());
        let changed = media.ims_preferences().unwrap();
        assert_eq!(
            media.ims_media(changed, TWO, HOME, |m| m.carrier).unwrap(),
            9
        );
        replace(&media, SECOND);
        assert!(media.ims_media(changed, TWO, HOME, |_| panic!()).is_err());
        let p = pair();
        let initial = p.ims_preferences().unwrap();
        assert!(initial.selected == Slot::One && initial.switch_on && !initial.radio_blocked);
        initial.confirm(&p).unwrap();
        let line = p.ims_line(ONE, HOME).unwrap();
        assert!(
            line.binding() == ONE && line.policy().client == 6110 && line.policy().from_profile
        );
        assert!(p.ims_line(TWO, HOME).is_err());
        assert!(p
            .ims_line(
                Binding {
                    generation: 0,
                    ..ONE
                },
                HOME
            )
            .is_err());
        assert!(p.ims_line(ONE, "").is_err());
        assert!(!p.ims_line(ONE, "00103").unwrap().policy().from_profile);
        assert!(p.ims_line(ONE, "001001").unwrap().policy().client == 6300);
        put(&p.root.join(VOICE), b"2", 0o600);
        assert!(initial.confirm(&p).is_err());
        assert!(p.ims_line(ONE, HOME).is_err());
        let line = p.ims_line(TWO, HOME).unwrap();
        assert!(line.binding() == TWO && line.policy().client == 6210);
        let policy = line.policy();
        assert!(
            (
                policy.server,
                policy.ringing,
                policy.ringback,
                policy.subscription
            ) == (6211, 63, 64, 65)
        );
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn defaults_when_absent_and_no_fallback_on_malformed_or_unsafe_preference() {
        for name in [VOICE, VOLTE] {
            for bad in [
                b"".as_slice(),
                b"3\n",
                b"ON",
                b"2\n1",
                b"on\0",
                b"off\n\n",
                b" on",
                b"1\r\n",
            ] {
                let p = pair();
                put(&p.root.join(name), bad, 0o644);
                assert!(p.ims_preferences().is_err() && p.ims_line(ONE, HOME).is_err());
            }
            // An absent choice is the default (voice: data SIM else SIM1,
            // VoLTE on); a link in its place is still refused.
            let p = pair();
            let moved = p.root.join("missing");
            fs::rename(p.root.join(name), &moved).unwrap();
            let defaults = p.ims_preferences().unwrap();
            assert!(defaults.switch_on);
            symlink(moved, p.root.join(name)).unwrap();
            assert!(p.ims_preferences().is_err());
            let p = pair();
            fs::hard_link(p.root.join(name), p.root.join("link")).unwrap();
            assert!(p.ims_preferences().is_err());
            let p = pair();
            fs::set_permissions(p.root.join(name), Permissions::from_mode(0o666)).unwrap();
            assert!(p.ims_preferences().is_err());
        }
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn switch_and_radio_off_block_local_ims_only() {
        let p = pair();
        let old = p.ims_preferences().unwrap();
        put(&p.root.join(VOLTE), b"off\n", 0o644);
        assert!(!p.ims_preferences().unwrap().switch_on);
        assert!(old.confirm(&p).is_err() && p.ims_line(ONE, HOME).is_err());
        p.confirm().unwrap();
        let p = pair();
        let old = p.ims_preferences().unwrap();
        put(&p.root.join(FLIGHT), b"", 0o600);
        let blocked = p.ims_preferences().unwrap();
        assert!(blocked.radio_blocked && old.confirm(&p).is_err());
        assert!(p.ims_line(ONE, HOME).is_err());
        blocked.confirm(&p).unwrap();
        replace(&p, FLIGHT);
        assert!(blocked.confirm(&p).is_err());
        let fresh = p.ims_preferences().unwrap();
        fs::rename(p.root.join(FLIGHT), p.root.join("moved")).unwrap();
        assert!(fresh.confirm(&p).is_err());
        put(&p.root.join(FLIGHT), b"unexpected", 0o600);
        assert!(p.ims_preferences().is_err());
        p.confirm().unwrap();
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn reject_replacement_identical_text_changed_authority_and_untracked_profile() {
        for name in [VOICE, VOLTE, FIRST, SECOND] {
            let p = pair();
            let prefs = p.ims_preferences().unwrap();
            replace(&p, name);
            assert!(prefs.confirm(&p).is_err());
        }
        let mut p = pair();
        let prior = p.ims_preferences().unwrap();
        assert!(prior.confirm(&pair()).is_err());
        p.tracked.retain(|(path, _)| path != &p.root.join(FIRST));
        assert!(p.ims_line(ONE, HOME).is_err());
        p.writer_lock = None;
        assert!(p.ims_preferences().is_err());
        let mut p = pair();
        p.tracked.retain(|(path, _)| path != &p.root.join(SECOND));
        assert!(p.ims_line(ONE, HOME).is_err());
        // Model a second bind name while testing only the pinned role
        // comparison. The host never creates or changes a mount.
        p.tracked
            .push((p.root.join(SECOND), stamp(&p.root.join(FIRST)).unwrap()));
        assert!(row(&p, Slot::One, HOME).is_err());
        let mut p = pair();
        p.paired = false;
        assert!(p.ims_preferences().is_err());
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn only_selected_media_content_can_supply_the_row() {
        let good = table("6110");
        for bad in [
            table("6100.0"),
            table("6211"),
            table("6201"),
            table("5060"),
            table("9999999"),
            table("false"),
            table("1") + "{}",
            r#"{"voice_by_plmn":{"00101":null}}"#.to_owned(),
        ] {
            let p = synthetic(bad.as_bytes(), good.as_bytes());
            assert!(p.ims_line(ONE, HOME).is_err());
            put(&p.root.join(VOICE), b"2\n", 0o644);
            assert!(p.ims_line(TWO, HOME).unwrap().policy().client == 6110);
        }
        let p = synthetic(b"{}", b"{}");
        assert!(!p.ims_line(ONE, HOME).unwrap().policy().from_profile);
    }

    #[test]
    #[ignore = "isolated synthetic UID 0 / GID 0"]
    fn both_live_lines_recheck_ancestors_and_the_data_fallback_on_every_pass() {
        let p = pair();
        fs::remove_file(p.root.join(VOICE)).unwrap();
        put(&p.root.join(DATA), b"1\n", 0o600);
        let live = Slot::ALL.map(|s| p.ims_line_preferences(s).unwrap());
        let check = |allowed| {
            for prefs in &live {
                assert_eq!(prefs.confirm(&p).is_ok(), allowed);
            }
        };
        check(true);
        // A valid outbound change is independent of the two registrations.
        put(&p.root.join(DATA), b"2\n", 0o600);
        check(true);
        put(&p.root.join(DATA), b"x\n", 0o600);
        check(false);
        put(&p.root.join(DATA), b"2\n", 0o600);
        check(true);
        let parent = p.root.join("etc");
        fs::set_permissions(&parent, Permissions::from_mode(0o770)).unwrap();
        check(false);
        fs::set_permissions(&parent, Permissions::from_mode(0o700)).unwrap();
        check(true);
        // All leaf and mutable directory identities are unchanged.
        let moved = p.root.join("moved");
        fs::rename(&parent, &moved).unwrap();
        symlink(&moved, &parent).unwrap();
        check(false);
    }
}
