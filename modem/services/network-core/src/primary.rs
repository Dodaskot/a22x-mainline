use crate::{need, Error, Mode, SEC};

pub fn primary_state(data_off: bool, registered: bool, up: bool, per_sim: bool) -> i32 {
    if data_off {
        3
    } else if up && (registered || per_sim) {
        11
    } else if registered {
        8
    } else {
        7
    }
}

/// A projection of the data counters only. Absent fields are distinct from
/// zero and a duplicate known field invalidates the entire observation.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    pub stamps_ms: [Option<u64>; 5],
    pub faults: [Option<u64>; 4],
    pub pdn: Option<u64>,
    pub registered: Option<u64>,
    pub state: Option<u64>,
}

fn counter(raw: &str) -> Option<u64> {
    let v = raw.strip_prefix('+').unwrap_or(raw);
    let (radix, digits) = match v.as_bytes() {
        [b'0', b'x' | b'X', ..] => (16, &v[2..]),
        [b'0', b'o' | b'O', ..] => (8, &v[2..]),
        [b'0', b'b' | b'B', ..] => (2, &v[2..]),
        [b'0', ..] if v.bytes().any(|b| b != b'0') => return None,
        _ => (10, v),
    };
    if digits.starts_with('+') {
        return None;
    }
    u64::from_str_radix(digits, radix).ok()
}

impl Status {
    pub fn parse(raw: &str) -> Result<Self, Error> {
        let keys = [
            "t_first",
            "t_def",
            "t_act",
            "t_cfg",
            "t_up",
            "stop",
            "finished",
            "error",
            "blocked",
            "pdn",
            "registered",
            "state",
        ];
        let mut values = [None; 12];
        for word in raw.split_whitespace() {
            let (key, value) = word.split_once('=').unwrap_or((word, ""));
            let Some(i) = keys.iter().position(|k| *k == key) else {
                continue;
            };
            need(values[i].is_none())?;
            values[i] = Some(counter(value).ok_or(Error::Protocol)?);
        }
        let [first, def, act, cfg, up, stop, finished, error, blocked, pdn, registered, state] =
            values;
        Ok(Self {
            stamps_ms: [first, def, act, cfg, up],
            faults: [stop, finished, error, blocked],
            pdn,
            registered,
            state,
        })
    }

    pub(crate) fn healthy(self) -> bool {
        self.faults == [Some(0); 4]
    }

    pub(crate) fn registered(self) -> bool {
        self.registered.is_some_and(|v| v > 0) && matches!(self.state, Some(2 | 6))
    }
}

#[derive(Default)]
pub struct Primary {
    removed_ms: Option<u64>,
    alias_until: Option<u64>,
    alias_elapsed: bool,
    ask_after: Option<u64>,
    awaiting_up: bool,
}

impl Primary {
    /// First observed removal in MONOTONIC milliseconds. Only fresh() can
    /// release this hold, after confirming a later PDN establishment.
    pub fn removed_ms(&self) -> Option<u64> {
        self.removed_ms
    }

    pub fn removed(&mut self, monotonic_ms: u64) {
        self.removed_ms.get_or_insert(monotonic_ms);
        self.alias_until = None;
        self.alias_elapsed = false;
        self.awaiting_up = false;
    }

    /// The kernel counters are MONOTONIC milliseconds. BOOTTIME includes
    /// sleep and must not be used to judge freshness of this PDN.
    pub fn fresh(
        &mut self,
        monotonic_ms: u64,
        managed: bool,
        missing: bool,
        ready: bool,
        status: Status,
    ) -> bool {
        if managed || missing {
            return false;
        }
        let Some(removed) = self.removed_ms else {
            return true;
        };
        if !ready
            || !status.healthy()
            || status.pdn != Some(5)
            || !status.registered()
            || monotonic_ms > u32::MAX as u64
        {
            return false;
        }
        let stamps = status.stamps_ms.map(|s| s.unwrap_or(0));
        if stamps.iter().any(|&v| v == 0 || v > u32::MAX as u64) {
            return false;
        }
        let [first, define, activate, config, up] = stamps;
        if !(define <= activate
            && activate <= config
            && config <= up
            && removed < first + define
            && first + up < monotonic_ms)
        {
            return false;
        }
        self.removed_ms = None;
        true
    }

    /// Call with the result of the PDN, alias-exists and fresh() gates.
    /// The first empty address sample holds publication for at most 1 s.
    pub fn session(
        &mut self,
        now_ns: u64,
        usable: bool,
        present: bool,
        has_addresses: bool,
    ) -> bool {
        if usable && !present && !has_addresses {
            if !self.alias_elapsed {
                let deadline = self
                    .alias_until
                    .get_or_insert_with(|| now_ns.saturating_add(SEC));
                if now_ns >= *deadline {
                    self.alias_elapsed = true;
                    self.alias_until = None;
                }
            }
            self.alias_elapsed
        } else {
            self.alias_until = None;
            self.alias_elapsed = false;
            usable
        }
    }

    /// Defer the next independent poll after address change (4 seconds)
    /// or a confirmed Up deactivation (RecoveryUpdate::poll_after_ns).
    pub fn defer_recovery(&mut self, now_ns: u64, delay_ns: u64) {
        self.ask_after = Some(now_ns.saturating_add(delay_ns));
    }

    /// The caller withdraws the previous bearer before collecting Down
    /// evidence. These are polling hints only. Recovery::prepare still
    /// requires the matching lease and local observations for any action.
    pub fn recovery_mode(
        &mut self,
        now_ns: u64,
        session: bool,
        connected: bool,
        owns_name: bool,
        data_off: bool,
    ) -> Option<Mode> {
        self.awaiting_up = false;
        if !session {
            return connected.then_some(Mode::Down);
        }
        if connected {
            return owns_name.then_some(Mode::Watch);
        }
        if !owns_name || data_off {
            return None;
        }
        self.awaiting_up = true;
        if now_ns > self.ask_after.unwrap_or(20 * SEC) {
            self.defer_recovery(now_ns, 20 * SEC);
            Some(Mode::Up)
        } else {
            None
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        let next = self
            .awaiting_up
            .then(|| self.ask_after.unwrap_or(20 * SEC).saturating_add(1));
        self.alias_until.into_iter().chain(next).min()
    }
}

pub(crate) fn card_events(raw: &str) -> Result<u32, Error> {
    let (first, rest) = raw.split_once('\n').ok_or(Error::Protocol)?;
    need(
        rest.is_empty()
            || rest.starts_with("SIM2 ") && !rest.strip_suffix('\n').unwrap_or(rest).contains('\n'),
    )?;
    let mut parts = first.split(' ');
    need(parts.next() == Some("SIM1") && parts.next() == Some("READY"))?;
    let events = parts
        .next()
        .and_then(|v| v.strip_prefix("events="))
        .ok_or(Error::Protocol)?;
    need(
        !events.starts_with('0')
            && events.len() <= 10
            && events.bytes().all(|b| b.is_ascii_digit()),
    )?;
    need(matches!(
        parts.next(),
        Some("latest=READY" | "latest=INIT_COMPLETE" | "latest=PB_INIT_COMPLETE")
    ))?;
    let query = parts
        .next()
        .and_then(|v| v.strip_prefix("query="))
        .ok_or(Error::Protocol)?;
    need(
        (1..=24).contains(&query.len())
            && query.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
            && parts.next().is_none(),
    )?;
    events.parse().map_err(|_| Error::Protocol)
}
