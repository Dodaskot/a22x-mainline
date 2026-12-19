/// Exact network digits. The leading zero and the length are significant.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub struct Network([u8; 6]);

impl Network {
    pub fn parse(value: &str) -> Option<Self> {
        if !(5..=6).contains(&value.len()) || !value.as_bytes().iter().all(u8::is_ascii_digit) {
            return None;
        }
        let mut bytes = [0; 6];
        bytes[..value.len()].copy_from_slice(value.as_bytes());
        Some(Self(bytes))
    }

    pub fn digits(&self) -> &str {
        std::str::from_utf8(&self.0)
            .expect("ASCII digits")
            .trim_end_matches('\0')
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct CBContext {
    pub home: Network,
    pub serving: Network,
    pub roaming: bool,
    pub first_ms: u32,
    pub sim_events: u32,
}

/// The surrounding owner must also establish the conditions of _cb_context.
/// These independent checks cannot select channels.
#[derive(Clone, Copy, Default)]
pub struct Conditions {
    pub owns_bus_name: bool,
    pub identity_received: bool,
    pub sim_ready: bool,
    pub radio_off: bool,
}

#[derive(Clone, Copy)]
pub struct ActiveContext(pub(crate) CBContext);

impl CBContext {
    pub fn active(self, c: Conditions) -> Option<ActiveContext> {
        c.permits().then_some(ActiveContext(self))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Observation {
    SimStatus,
    State,
    Reports,
}

impl Conditions {
    fn permits(self) -> bool {
        self.owns_bus_name && self.identity_received && self.sim_ready && !self.radio_off
    }

    /// The owner provides the separate observations, in order. Never read
    /// further after loss of ownership, READY, radio state or an input.
    pub fn observe(
        self,
        home: &str,
        mut read: impl FnMut(Observation) -> Option<String>,
    ) -> Option<ActiveContext> {
        if !self.permits() {
            return None;
        }
        let status = read(Observation::SimStatus)?;
        let state = read(Observation::State)?;
        let reports = read(Observation::Reports)?;
        cb_context(home, &status, &state, &reports).map(ActiveContext)
    }
}

pub(crate) fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_inclusive([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .scan(false, |previous_cr, line| {
        let skip = *previous_cr && line == "\n";
        *previous_cr = line.ends_with('\r');
        Some((!skip).then_some(line))
    })
    .flatten()
}

fn space(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\x1c'..='\x1f')
}

pub(crate) fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(space).filter(|s| !s.is_empty())
}

pub(crate) fn unsigned(value: &str, width: usize) -> Option<u64> {
    if value.is_empty() || value.len() > width || !value.as_bytes().iter().all(u8::is_ascii_digit) {
        return None;
    }
    value.parse().ok()
}

fn events(status: &str) -> Option<u32> {
    let mut found = None;
    for line in lines(status) {
        let mut fields = words(line);
        if fields.next() != Some("SIM1") {
            continue;
        }
        if found.is_some() || fields.next()? != "READY" {
            return None;
        }
        let raw = fields.next()?.strip_prefix("events=")?;
        if raw.starts_with('0') {
            return None;
        }
        let n = unsigned(raw, 10)?;
        if n >= u32::MAX as u64
            || !matches!(
                fields.next()?,
                "latest=READY" | "latest=INIT_COMPLETE" | "latest=PB_INIT_COMPLETE"
            )
        {
            return None;
        }
        let query = fields.next()?.strip_prefix("query=")?;
        if query.is_empty()
            || !query.bytes().all(|v| v.is_ascii_uppercase() || v == b'_')
            || fields.next().is_some()
        {
            return None;
        }
        found = Some(n as u32);
    }
    found
}

fn registration(state: &str) -> Option<(u32, bool)> {
    let keys = [
        "stop",
        "blocked",
        "finished",
        "error",
        "registered",
        "domain",
        "state",
        "t_first",
    ];
    let mut fields = [None; 8];
    for word in words(state) {
        let (key, value) = word.split_once('=').unwrap_or((word, ""));
        if let Some(i) = keys.iter().position(|k| *k == key) {
            if fields[i].replace(unsigned(value, 10)?).is_some() {
                return None;
            }
        }
    }
    let [Some(0), Some(0), Some(0), Some(0), Some(registered), Some(domain), Some(state), Some(first)] =
        fields
    else {
        return None;
    };
    if !matches!(domain, 2 | 3)
        || !matches!(registered, 4 | 8 | 12)
        || registered & (1 << domain) == 0
        || !matches!(state, 2 | 6)
        || !(1..u32::MAX as u64).contains(&first)
    {
        return None;
    }
    Some((first as u32, state == 6))
}

fn serving(reports: &str) -> Option<Network> {
    let mut found = None;
    // The report may contain multiple retained documents. Every PLMN token
    // must have a complete value, and they must all agree.
    for (pos, token) in reports.match_indices("\"PLMN\"") {
        let (digits, _) = reports[pos + token.len()..]
            .trim_start_matches(space)
            .strip_prefix(':')?
            .trim_start_matches(space)
            .strip_prefix('"')?
            .split_once('"')?;
        let network = Network::parse(digits)?;
        if found.replace(network).is_some_and(|v| v != network) {
            return None;
        }
    }
    found
}

pub fn cb_context(home: &str, status: &str, state: &str, reports: &str) -> Option<CBContext> {
    if ![status, state, reports].iter().all(|s| s.ends_with('\n')) {
        return None;
    }
    let home = Network::parse(home)?;
    let sim_events = events(status)?;
    let (first_ms, roaming) = registration(state)?;
    Some(CBContext {
        home,
        serving: serving(reports)?,
        roaming,
        first_ms,
        sim_events,
    })
}
