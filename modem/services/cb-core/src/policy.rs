use crate::{CBContext, Network};
use std::collections::BTreeSet;

// The lower and all-ones sentinels are invalid for both 32-bit context
// counters and 64-bit grant times. JSON integers are parsed separately.
fn cb_number(n: u64, max: u64) -> bool {
    (1..max).contains(&n)
}

#[derive(Default)]
struct Scope {
    home: Option<Network>,
    serving: Option<Network>,
    roaming: Option<bool>,
}

impl Scope {
    fn field(&mut self, input: &mut Cursor<'_>, name: &str) -> Option<()> {
        match name {
            "home" => self.home = Some(Network::parse(input.word(&mut [0; 32])?)?),
            "serving" => self.serving = Some(Network::parse(input.word(&mut [0; 32])?)?),
            "roaming" => self.roaming = Some(input.boolean()?),
            _ => return None,
        }
        Some(())
    }

    fn cb_key(self) -> Option<(Network, Network, bool)> {
        Some((self.home?, self.serving?, self.roaming?))
    }
}

pub const MAX_DOCUMENT: usize = 16_384;
pub(crate) const MAX_RANGES: usize = 7;

#[derive(Clone, Copy, Eq, PartialEq)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
}

/// Observations made by the owner on the same non-following descriptor.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct FileStamp {
    pub identity: FileIdentity,
    pub regular: bool,
    pub uid: u32,
    pub links: u64,
    /// Permission and special bits, without the file type.
    pub mode: u32,
    pub size: u64,
    pub ctime_ns: i128,
    pub mtime_ns: i128,
}

#[derive(Clone, Copy)]
pub struct Document<'a>(pub(crate) &'a [u8]);

impl FileStamp {
    /// Reject untrusted file metadata before reading even one byte.
    pub fn admissible(self) -> bool {
        self.regular
            && self.uid == 0
            && self.links == 1
            && matches!(self.mode, 0o400 | 0o600)
            && (1..=MAX_DOCUMENT as u64).contains(&self.size)
    }
}

impl<'a> Document<'a> {
    /// Owner opens the local document without following links, reads at most
    /// MAX_DOCUMENT + 1 bytes, and samples the final path without following it.
    pub fn checked(
        raw: &'a [u8],
        before: FileStamp,
        after: FileStamp,
        path: FileIdentity,
    ) -> Option<Self> {
        (before.admissible()
            && before.size == raw.len() as u64
            && before == after
            && after.identity == path)
            .then_some(Self(raw))
    }
}

#[derive(Eq, PartialEq)]
pub struct CBOffer {
    pub context: CBContext,
    pub issued_ns: u64,
    pub expires_ns: u64,
    pub ranges: Vec<(u16, u16)>,
}

// The schema is fixed and shallow. Parse only the grammar it permits, with
// no recursive value parser, unbounded number conversion or last-key wins.
struct Cursor<'a>(&'a [u8]);

impl Cursor<'_> {
    fn ws(&mut self) {
        while let [b' ' | b'\n' | b'\r' | b'\t', rest @ ..] = self.0 {
            self.0 = rest;
        }
    }

    fn take(&mut self, token: u8) -> bool {
        self.ws();
        if self.0.first() != Some(&token) {
            return false;
        }
        self.0 = &self.0[1..];
        true
    }

    fn expect(&mut self, token: u8) -> Option<()> {
        self.take(token).then_some(())
    }

    // Every allowed key or string value consists entirely of ASCII word
    // characters. Decode JSON Unicode escapes before duplicate checks.
    fn word<'b>(&mut self, buffer: &'b mut [u8; 32]) -> Option<&'b str> {
        self.expect(b'"')?;
        let mut len = 0;
        loop {
            let (&byte, rest) = self.0.split_first()?;
            self.0 = rest;
            if byte == b'"' {
                return std::str::from_utf8(&buffer[..len]).ok();
            }
            let byte = if byte == b'\\' {
                let digits = self.0.strip_prefix(b"u")?.get(..4)?;
                if !digits.iter().all(u8::is_ascii_hexdigit) {
                    return None;
                }
                self.0 = &self.0[5..];
                u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?
            } else {
                byte
            };
            if !byte.is_ascii_alphanumeric() && byte != b'_' {
                return None;
            }
            *buffer.get_mut(len)? = byte;
            len += 1;
        }
    }

    fn integer(&mut self) -> Option<u64> {
        self.ws();
        // JSON -0 is an integer 0 and valid as a boundary of a channel range.
        if self.0.starts_with(b"-0") {
            self.0 = &self.0[2..];
            return Some(0);
        }
        if self.0.starts_with(b"0") {
            self.0 = &self.0[1..];
            return Some(0);
        }
        let mut n = 0u64;
        while let [c @ b'0'..=b'9', rest @ ..] = self.0 {
            n = n.checked_mul(10)?.checked_add((c - b'0') as u64)?;
            self.0 = rest;
        }
        (n > 0).then_some(n)
    }

    fn boolean(&mut self) -> Option<bool> {
        self.ws();
        if let Some(rest) = self.0.strip_prefix(b"true") {
            self.0 = rest;
            Some(true)
        } else {
            self.0 = self.0.strip_prefix(b"false")?;
            Some(false)
        }
    }

    fn object_pairs(
        &mut self,
        keys: &[&str],
        mut field: impl FnMut(&mut Self, &str) -> Option<()>,
    ) -> Option<()> {
        self.expect(b'{')?;
        let mut missing = (1u16 << keys.len()) - 1;
        loop {
            let mut buffer = [0; 32];
            let key = self.word(&mut buffer)?;
            let bit = 1u16 << keys.iter().position(|k| *k == key)?;
            if missing & bit == 0 {
                return None;
            }
            missing &= !bit;
            self.expect(b':')?;
            field(self, key)?;
            if self.take(b'}') {
                return (missing == 0).then_some(());
            }
            self.expect(b',')?;
        }
    }

    fn list(&mut self, mut element: impl FnMut(&mut Self) -> Option<()>) -> Option<()> {
        self.expect(b'[')?;
        loop {
            element(self)?;
            if self.take(b']') {
                return Some(());
            }
            self.expect(b',')?;
        }
    }

    fn ranges(&mut self) -> Option<Vec<(u16, u16)>> {
        let mut out = Vec::with_capacity(MAX_RANGES);
        self.list(|c| {
            c.expect(b'[')?;
            let start = u16::try_from(c.integer()?).ok()?;
            c.expect(b',')?;
            let end = u16::try_from(c.integer()?).ok()?;
            c.expect(b']')?;
            if out.len() == MAX_RANGES
                || end < start
                || out.last().is_some_and(|&(_, last)| last >= start)
            {
                return None;
            }
            out.push((start, end));
            Some(())
        })?;
        Some(out)
    }

    fn rules(&mut self, context: CBContext) -> Option<Vec<(u16, u16)>> {
        let mut scopes = BTreeSet::new();
        let mut selected = None;
        self.list(|c| {
            let mut scope = Scope::default();
            let mut ranges = None;
            c.object_pairs(&["home", "serving", "roaming", "ranges"], |c, key| {
                if key == "ranges" {
                    ranges = Some(c.ranges()?);
                    Some(())
                } else {
                    scope.field(c, key)
                }
            })?;
            let scope = scope.cb_key()?;
            if !scopes.insert(scope) {
                return None;
            }
            if scope == (context.home, context.serving, context.roaming) {
                selected = ranges;
            }
            Some(())
        })?;
        selected
    }
}

/// Pure local-v1 selection. A selection alone never grants a write.
pub fn cb_select(raw: &[u8], context: CBContext, invocation: &str, now_ns: u64) -> Option<CBOffer> {
    if !(1..=MAX_DOCUMENT).contains(&raw.len())
        || !raw.is_ascii()
        || !cb_number(now_ns, u64::MAX)
        || invocation.len() != 32
        || !invocation
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        || !cb_number(context.first_ms.into(), u32::MAX.into())
        || !cb_number(context.sim_events.into(), u32::MAX.into())
    {
        return None;
    }
    let mut cursor = Cursor(raw);
    let (mut issued_ns, mut expires_ns, mut ranges) = (0, 0, None);
    let mut scope = Scope::default();
    let keys = [
        "version",
        "slot",
        "invocation",
        "first_ms",
        "sim_events",
        "issued_ns",
        "expires_ns",
        "home",
        "serving",
        "roaming",
        "rules",
    ];
    cursor.object_pairs(&keys, |c, key| {
        let matches = match key {
            "version" | "slot" => c.integer()? == 1,
            "invocation" => c.word(&mut [0; 32])? == invocation,
            "first_ms" => c.integer()? == context.first_ms as u64,
            "sim_events" => c.integer()? == context.sim_events as u64,
            "issued_ns" => {
                issued_ns = c.integer()?;
                cb_number(issued_ns, u64::MAX) && issued_ns <= now_ns
            }
            "expires_ns" => {
                expires_ns = c.integer()?;
                cb_number(expires_ns, u64::MAX) && now_ns < expires_ns
            }
            "home" | "serving" | "roaming" => return scope.field(c, key),
            "rules" => {
                ranges = Some(c.rules(context)?);
                true
            }
            _ => false,
        };
        matches.then_some(())
    })?;
    cursor.ws();
    if !cursor.0.is_empty() || scope.cb_key()? != (context.home, context.serving, context.roaming) {
        return None;
    }
    Some(CBOffer {
        context,
        issued_ns,
        expires_ns,
        ranges: ranges?,
    })
}
