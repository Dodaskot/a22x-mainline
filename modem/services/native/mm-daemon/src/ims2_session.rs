// SPDX-License-Identifier: GPL-2.0-or-later
//! A committed CID 6 release outlives the network interface. In particular,
//! a configured address on a22x2 cannot disprove a recorded release.
use super::{Error, Generation, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum State {
    Empty,
    Configured { configs: u32, losses: u32 },
    Closed { configs: u32 },
}

impl State {
    /// Only a strictly newer, committed loss rules out the old path.
    /// A missing baseline or a counter reset is not such evidence.
    pub(super) fn released_since(self, previous: Option<u32>) -> bool {
        let losses = match self {
            Self::Empty => return false,
            Self::Configured { losses, .. } => losses,
            Self::Closed { configs } => configs,
        };
        previous.is_some_and(|old| losses > old)
    }
}

fn field(text: &str, prefix: &str) -> Option<u64> {
    let v = text.strip_prefix(prefix)?;
    if v.is_empty() || (v.len() > 1 && v.starts_with('0')) || !v.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    v.parse().ok().filter(|&n| n < u64::MAX)
}

fn parse(line: &[u8], generation: Generation, now: u64) -> Option<State> {
    if line.len() > 384 || now == 0 || now == u64::MAX {
        return None;
    }
    let body = std::str::from_utf8(line)
        .ok()?
        .strip_prefix("version=1 channel=195 cid=6 ")?
        .strip_suffix('\n')?;
    let mut fields = body.split(' ');
    let mut next = |key| field(fields.next()?, key);
    let read = Generation {
        run_ns: next("run_ns=")?,
        epoch: next("epoch=")?,
        card_event: next("card_event=")?,
    };
    if read != generation
        || read.run_ns == 0
        || read.run_ns > now
        || read.epoch == 0
        || read.card_event == 0
    {
        return None;
    }
    let phase = next("phase=")?;
    let configs = u32::try_from(next("configs=")?).ok()?;
    let published = u32::try_from(next("published=")?).ok()?;
    let losses = u32::try_from(next("losses=")?).ok()?;
    let config = next("config_ns=")?;
    let closed = next("closed_ns=")?;
    if fields.next().is_some()
        || configs == u32::MAX
        || configs != published
        || config > now
        || closed > now
    {
        return None;
    }
    match phase {
        0 if (configs, losses, config, closed) == (0, 0, 0, 0) => Some(State::Empty),
        1 if configs > losses && config >= read.run_ns && closed == 0 => {
            Some(State::Configured { configs, losses })
        }
        // Only a continuous one-to-one history can authorize recovery.
        // Extra configurations still withdraw the old registration.
        2 if configs > 0 && configs == losses && config >= read.run_ns && closed > config => {
            Some(State::Closed { configs })
        }
        _ => None,
    }
}

pub(super) fn observe(
    before: Option<&[u8]>,
    after: Option<&[u8]>,
    generation: Generation,
    now: u64,
    alias: bool,
) -> Result<Option<State>> {
    if before != after {
        return Err(Error::Stale);
    }
    let Some(line) = before else {
        return Ok(None); // unpinned and absent at both cuts on an older module
    };
    let state = parse(line, generation, now).ok_or(Error::Stale)?;
    match state {
        State::Empty if alias => Err(Error::Stale),
        State::Configured { .. } if !alias => Err(Error::Stale),
        _ => Ok(Some(state)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const KEY: Generation = Generation {
        run_ns: 10,
        epoch: 2,
        card_event: 9,
    };
    const EMPTY: &str = "version=1 channel=195 cid=6 run_ns=10 epoch=2 card_event=9 phase=0 configs=0 published=0 losses=0 config_ns=0 closed_ns=0\n";
    const READY: &str = "version=1 channel=195 cid=6 run_ns=10 epoch=2 card_event=9 phase=1 configs=1 published=1 losses=0 config_ns=15 closed_ns=0\n";
    const CLOSED: &str = "version=1 channel=195 cid=6 run_ns=10 epoch=2 card_event=9 phase=2 configs=1 published=1 losses=1 config_ns=15 closed_ns=20\n";

    fn read(line: &str, alias: bool) -> Result<Option<State>> {
        let row = Some(line.as_bytes());
        observe(row, row, KEY, 20, alias)
    }

    #[test]
    fn local_withdrawal_requires_a_newer_loss_on_a_pinned_session() {
        let closed = read(CLOSED, false).unwrap().unwrap();
        let configured = State::Configured {
            configs: 2,
            losses: 1,
        };
        for state in [closed, configured] {
            assert!(state.released_since(Some(0)));
            assert!(!state.released_since(None));
            assert!(!state.released_since(Some(1)));
            assert!(!state.released_since(Some(2)));
        }
        assert!(!read(EMPTY, false).unwrap().unwrap().released_since(Some(0)));
        assert!(!read(READY, true).unwrap().unwrap().released_since(Some(0)));
    }

    #[test]
    fn old_alias_is_not_registration_after_a_committed_cid6_close() {
        assert_eq!(read(EMPTY, false), Ok(Some(State::Empty)));
        assert_eq!(
            read(READY, true),
            Ok(Some(State::Configured {
                configs: 1,
                losses: 0
            }))
        );
        for alias in [false, true] {
            assert_eq!(read(CLOSED, alias), Ok(Some(State::Closed { configs: 1 })));
        }
        assert_eq!(read(EMPTY, true), Err(Error::Stale));
        assert_eq!(read(READY, false), Err(Error::Stale));
        let next = READY
            .replace("configs=1", "configs=2")
            .replace("published=1", "published=2")
            .replace("losses=0", "losses=1");
        assert_eq!(
            read(&next, true),
            Ok(Some(State::Configured {
                configs: 2,
                losses: 1
            }))
        );
    }

    #[test]
    fn missing_torn_or_unbound_release_never_authorizes_new_work() {
        let a = Some(READY.as_bytes());
        let b = Some(CLOSED.as_bytes());
        assert_eq!(observe(None, None, KEY, 20, true), Ok(None));
        for (x, y) in [(None, a), (a, None), (a, b), (b, a)] {
            assert_eq!(observe(x, y, KEY, 20, true), Err(Error::Stale));
        }
        for (old, new) in [
            ("version=1", "version=2"),
            ("channel=195", "channel=193"),
            ("cid=6", "cid=5"),
            ("run_ns=10", "run_ns=11"),
            ("epoch=2", "epoch=1"),
            ("card_event=9", "card_event=10"),
            ("phase=2", "phase=3"),
            ("configs=1", "configs=01"),
            ("published=1", "published=0"),
            ("losses=1", "losses=0"),
            ("config_ns=15", "config_ns=9"),
            ("closed_ns=20", "closed_ns=15"),
            ("closed_ns=20", "closed_ns=21"),
            ("losses=1", "losses=+1"),
            ("\n", ""),
            ("\n", " x=0\n"),
            ("losses=1", "losses=4294967296"),
            ("phase=2", "phase=2 phase=2"),
        ] {
            assert_eq!(
                read(&CLOSED.replace(old, new), true),
                Err(Error::Stale),
                "{old}"
            );
        }
        assert!(parse(CLOSED.as_bytes(), KEY, 19).is_none());
        let skipped = CLOSED
            .replace("configs=1", "configs=2")
            .replace("published=1", "published=2");
        assert_eq!(read(&skipped, true), Err(Error::Stale));
    }
}
