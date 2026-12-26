// SPDX-License-Identifier: GPL-2.0-or-later
//! Global rules only. A slot, a generation and a desktop epoch are not
//! persistent card identities. The admitted profile holds the writer lock.
use super::{match_row, parse_entry, row, Backend, Entry, Scope};
use crate::admission::{
    service::{missing, read, Profile},
    Fail,
};
use a22x_telephony::backend::{screening::MAX_RULES, screening_match::MAX_MATCHERS};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    num::NonZeroU32,
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::PathBuf,
};

type Check<T> = Result<T, Fail>;
const HEADER: &str = "INCOMING-v1\n";
const LIMIT: u64 = 320 * MAX_RULES as u64;
/// The two lists live in separate files. `global` keeps exactly the format
/// of earlier services; a rollback must never lose the exact rules.
const PATTERNS_HEADER: &str = "PATTERNS-v1\n";
const PATTERNS_LIMIT: u64 = 320 * MAX_MATCHERS as u64;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Part {
    Exact,
    Patterns,
}

impl Part {
    pub(super) const ALL: [Part; 2] = [Part::Exact, Part::Patterns];

    fn current(self) -> &'static str {
        match self {
            Part::Exact => "global",
            Part::Patterns => "patterns",
        }
    }

    fn pending(self) -> &'static str {
        match self {
            Part::Exact => "global.new",
            Part::Patterns => "patterns.new",
        }
    }

    fn limit(self) -> u64 {
        match self {
            Part::Exact => LIMIT,
            Part::Patterns => PATTERNS_LIMIT,
        }
    }

    fn index(self) -> usize {
        self as usize
    }

    fn encode(self, backend: &Backend) -> Check<String> {
        match self {
            Part::Exact => encode(backend),
            Part::Patterns => encode_patterns(backend),
        }
    }

    fn decode(self, body: &str, fresh: &mut Backend) -> Check<()> {
        match self {
            Part::Exact => decode(body, fresh),
            Part::Patterns => decode_patterns(body, fresh),
        }
    }
}

fn encode_patterns(backend: &Backend) -> Check<String> {
    let mut body = PATTERNS_HEADER.to_owned();
    for (m, rule) in backend
        .incoming_matches(Scope::Global)
        .map_err(|_| Fail::Policy)?
    {
        let (kind, text, call, sms) = match_row(m, rule);
        for part in [kind, "\t", text, "\t", call, "\t", sms, "\n"] {
            body.push_str(part);
        }
    }
    (body.len() as u64 <= PATTERNS_LIMIT)
        .then_some(body)
        .ok_or(Fail::Policy)
}

fn decode_patterns(body: &str, fresh: &mut Backend) -> Check<()> {
    for line in body
        .strip_prefix(PATTERNS_HEADER)
        .ok_or(Fail::Policy)?
        .lines()
    {
        let mut fields = line.split('\t');
        let mut part = || fields.next().ok_or(Fail::Policy);
        let (entry, rule) =
            parse_entry((part()?, part()?, part()?, part()?)).map_err(|_| Fail::Policy)?;
        match entry {
            Entry::Match(m) => fresh
                .set_incoming_match(Scope::Global, m, rule)
                .map_err(|_| Fail::Policy)?,
            Entry::Peer(_) => return Err(Fail::Policy),
        }
    }
    (encode_patterns(fresh)? == body)
        .then_some(())
        .ok_or(Fail::Policy)
}

fn encode(backend: &Backend) -> Check<String> {
    let mut body = HEADER.to_owned();
    for (peer, rule) in backend
        .incoming_rules(Scope::Global)
        .map_err(|_| Fail::Policy)?
    {
        let (kind, address, call, sms) = row(peer, rule);
        // The backend disallows control characters in addresses.
        for part in [kind, "\t", address, "\t", call, "\t", sms, "\n"] {
            body.push_str(part);
        }
    }
    (body.len() as u64 <= LIMIT)
        .then_some(body)
        .ok_or(Fail::Policy)
}

fn decode(body: &str, fresh: &mut Backend) -> Check<()> {
    for line in body.strip_prefix(HEADER).ok_or(Fail::Policy)?.lines() {
        let mut fields = line.split('\t');
        let mut part = || fields.next().ok_or(Fail::Policy);
        let (entry, rule) =
            parse_entry((part()?, part()?, part()?, part()?)).map_err(|_| Fail::Policy)?;
        match entry {
            Entry::Peer(peer) => fresh
                .set_incoming_rule(Scope::Global, peer, rule)
                .map_err(|_| Fail::Policy)?,
            Entry::Match(_) => return Err(Fail::Policy),
        }
    }
    // Reject partial lines, extra fields, duplicate or unnormalized keys.
    (encode(fresh)? == body).then_some(()).ok_or(Fail::Policy)
}

pub(super) struct Disk {
    dir: File,
    uid: u32,
    present: [bool; 2],
    // A part that failed to load or verify answers nothing; the other lives on.
    closed: [bool; 2],
}

impl Disk {
    fn path(&self, name: &str) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}/{name}", self.dir.as_raw_fd()))
    }

    pub(super) fn open(&self, part: Part) -> bool {
        !self.closed[part.index()]
    }

    pub(super) fn close(&mut self, part: Part) {
        self.closed[part.index()] = true;
    }

    fn contents_within(&self, name: &str, limit: u64) -> Check<String> {
        let path = self.path(name);
        let meta = path.symlink_metadata().map_err(|_| Fail::Policy)?;
        if meta.gid() != self.uid
            || meta.dev() != self.dir.metadata().map_err(|_| Fail::Policy)?.dev()
        {
            return Err(Fail::Policy);
        }
        // Bounded regular file, same owner, one link, private mode, no symlinks.
        read(&path, self.uid, true, limit)
    }

    fn read_part(&self, part: Part) -> Check<String> {
        self.contents_within(part.current(), part.limit())
    }

    /// The directory must be sound, else the interface stays off. Each file
    /// is then judged alone and a bad one only closes its own list.
    pub(super) fn load(profile: &Profile, fresh: &mut Backend) -> Check<Self> {
        let mut disk = Self {
            dir: profile.incoming_directory()?,
            uid: profile.uid(),
            present: [false; 2],
            closed: [false; 2],
        };
        for part in Part::ALL {
            if disk.load_part(part, fresh).is_err() {
                disk.close(part);
            }
        }
        for part in Part::ALL {
            if disk.open(part) && disk.verify(profile, fresh, part).is_err() {
                disk.close(part);
            }
        }
        Ok(disk)
    }

    fn load_part(&mut self, part: Part, fresh: &mut Backend) -> Check<()> {
        let mut scratch = Backend::new(NonZeroU32::MIN);
        if !missing(&self.path(part.current())) {
            part.decode(&self.read_part(part)?, &mut scratch)?;
            self.present[part.index()] = true;
        }
        // Never recover a partially written list as an acknowledged rule.
        if !missing(&self.path(part.pending())) {
            self.contents_within(part.pending(), part.limit())?;
            fs::remove_file(self.path(part.pending())).map_err(|_| Fail::Policy)?;
            self.dir.sync_all().map_err(|_| Fail::Policy)?;
        }
        match part {
            Part::Exact => {
                for (peer, rule) in scratch
                    .incoming_rules(Scope::Global)
                    .map_err(|_| Fail::Policy)?
                {
                    fresh
                        .set_incoming_rule(Scope::Global, peer, rule)
                        .map_err(|_| Fail::Policy)?;
                }
            }
            Part::Patterns => {
                for (m, rule) in scratch
                    .incoming_matches(Scope::Global)
                    .map_err(|_| Fail::Policy)?
                {
                    fresh
                        .set_incoming_match(Scope::Global, m.clone(), rule)
                        .map_err(|_| Fail::Policy)?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn verify(&self, profile: &Profile, backend: &Backend, part: Part) -> Check<()> {
        profile.confirm_incoming_directory(&self.dir)?;
        let ok = if self.present[part.index()] {
            self.read_part(part)? == part.encode(backend)?
        } else {
            missing(&self.path(part.current()))
        };
        ok.then_some(()).ok_or(Fail::Policy)
    }

    pub(super) fn commit(
        &mut self,
        profile: &Profile,
        before: &Backend,
        after: &Backend,
        part: Part,
    ) -> Check<()> {
        let data = part.encode(after)?;
        if data == part.encode(before)? {
            return Ok(());
        }
        let tmp = self.path(part.pending());
        let mut pending = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&tmp)
            .map_err(|_| Fail::Policy)?;
        pending
            .write_all(data.as_bytes())
            .map_err(|_| Fail::Policy)?;
        pending.sync_all().map_err(|_| Fail::Policy)?;
        if self.contents_within(part.pending(), part.limit())? != data {
            return Err(Fail::Policy);
        }
        self.verify(profile, before, part)?;
        fs::rename(tmp, self.path(part.current())).map_err(|_| Fail::Policy)?;
        self.dir.sync_all().map_err(|_| Fail::Policy)?;
        self.present[part.index()] = true;
        self.verify(profile, after, part)
    }
}
