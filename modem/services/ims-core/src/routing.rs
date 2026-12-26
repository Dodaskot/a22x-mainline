use crate::sip::{branch, head, parse_cseq, single};
use crate::{
    headers_with_compact, matches_cancel, status, Error, MAX_BODY, MAX_HEADER, MAX_RECORDS,
};
use std::collections::VecDeque;

pub const MAX_TRANSACTIONS: usize = 256;
const OVERLAP_NS: u64 = 32_000_000_000;

/// Opaque owner-assigned path and optional server stream generation.
/// A stream response must never silently become a datagram.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Route {
    pub path: u64,
    pub stream: Option<u64>,
}

impl Route {
    pub fn datagram(path: u64) -> Self {
        Self { path, stream: None }
    }
}

struct Key<'a> {
    message: &'a str,
    call: &'a str,
    cseq: &'a str,
    via: &'a str,
    number: u32,
    method: &'a str,
}

impl<'a> Key<'a> {
    fn parse(message: &'a str) -> Result<Self, Error> {
        if head(message).len() > MAX_HEADER {
            return Err(Error::TooLarge);
        }
        let call = single(message, "Call-ID")?;
        let cseq = single(message, "CSeq")?;
        let mut vias = headers_with_compact(message, "Via");
        let via = vias
            .next()
            .filter(|v| !v.is_empty())
            .ok_or(Error::Incomplete)?;
        if via.contains(['\r', '\n', '\0']) || vias.any(|v| v.contains(['\r', '\n', '\0'])) {
            return Err(Error::InvalidHeader);
        }
        let (number, method) = parse_cseq(cseq).ok_or(Error::InvalidHeader)?;
        if status(message) == 0 && !message.split_once(' ').is_some_and(|(m, _)| m == method) {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            message,
            call,
            cseq,
            via,
            number,
            method,
        })
    }
}

// Peers can combine several Via rows with commas between INVITE and CANCEL
// or ACK. Permit only regrouping of the same ordered hops. Keep the ordinary
// key (including response lookups) exact, and do not guess at quoted commas.
fn regrouped_vias<'a>(saved: impl Iterator<Item = &'a str>, message: &str) -> bool {
    let mut incoming = headers_with_compact(message, "Via").flat_map(|v| v.split(','));
    for hop in saved.flat_map(|v| v.split(',')) {
        let hop = hop.trim_matches([' ', '\t']);
        if hop.is_empty()
            || hop.contains(['"', '\r', '\n', '\0'])
            || incoming.next().map(|v| v.trim_matches([' ', '\t'])) != Some(hop)
        {
            return false;
        }
    }
    incoming.next().is_none()
}

struct Record {
    // One allocation per retained transaction. The parser rejects embedded NUL.
    names: Box<str>,
    route: Route,
    outbound: bool,
    until: Option<u64>,
}

impl Record {
    fn matches(&self, outbound: bool, key: &Key<'_>, related: bool) -> bool {
        if self.outbound != outbound {
            return false;
        }
        let mut parts = self.names.split('\0');
        let (Some(call), Some(cseq), Some(via)) = (parts.next(), parts.next(), parts.next()) else {
            return false;
        };
        if call != key.call {
            return false;
        }
        if cseq == key.cseq {
            return via == key.via;
        }
        related
            && matches!(key.method, "ACK" | "CANCEL")
            && parse_cseq(cseq) == Some((key.number, "INVITE"))
            && (via == key.via
                || (branch(via).is_some()
                    && regrouped_vias(std::iter::once(via).chain(parts), key.message)))
    }
}

/// Transaction ownership during a protected path rollover. Maintain one
/// table per worker binding. No data or paths are shared between instances.
pub struct Routes<B> {
    owner: B,
    current: u64,
    last_ns: u64,
    records: VecDeque<Record>,
}

impl<B: Copy + Eq> Routes<B> {
    pub fn new(owner: B, path: u64) -> Self {
        Self {
            owner,
            current: path,
            last_ns: 0,
            records: VecDeque::new(),
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.records.iter().filter_map(|r| r.until).min()
    }

    /// Position in the bounded eviction order for one known transaction.
    /// No transaction fields from other entries are exposed to the caller.
    pub fn position_for(
        &self,
        owner: B,
        outbound: bool,
        message: &str,
    ) -> Result<Option<(usize, Route)>, Error> {
        if self.owner != owner {
            return Err(Error::Stale);
        }
        let key = Key::parse(message)?;
        Ok(self
            .records
            .iter()
            .enumerate()
            .find(|(_, r)| r.matches(outbound, &key, false))
            .map(|(index, r)| (index, r.route)))
    }

    pub fn count(&self) -> usize {
        self.records.len()
    }

    pub fn expire(&mut self, owner: B, now_ns: u64) -> Result<(), Error> {
        if owner != self.owner || now_ns < self.last_ns {
            return Err(Error::Stale);
        }
        self.last_ns = now_ns;
        self.records
            .retain(|record| record.until.is_none_or(|t| t > now_ns));
        Ok(())
    }

    /// Retire the old path only for the remaining lifetime of its transactions.
    /// The returned deadline is None if the old path can be closed immediately.
    pub fn adopt(
        &mut self,
        owner: B,
        now_ns: u64,
        new_path: u64,
        old_valid_until: u64,
    ) -> Result<Option<u64>, Error> {
        self.expire(owner, now_ns)?;
        if new_path == self.current || self.records.iter().any(|r| r.route.path == new_path) {
            return Err(Error::InvalidPath);
        }
        let limit = old_valid_until.min(now_ns.saturating_add(OVERLAP_NS));
        let mut retained = None;
        self.records.retain_mut(|r| {
            if r.route.path != self.current {
                return true;
            }
            if limit <= now_ns {
                return false;
            }
            r.until = Some(limit);
            retained = Some(limit);
            true
        });
        self.current = new_path;
        Ok(retained)
    }

    fn remember(&mut self, key: &Key<'_>, outbound: bool, route: Route, until: Option<u64>) {
        if let Some(n) = self
            .records
            .iter()
            .position(|r| r.matches(outbound, key, false))
        {
            self.records.remove(n);
        }
        if self.records.len() >= MAX_TRANSACTIONS {
            self.records.pop_front();
        }
        let mut names = format!("{}\0{}\0{}", key.call, key.cseq, key.via);
        if key.method == "INVITE" {
            for hop in headers_with_compact(key.message, "Via").skip(1) {
                names.push('\0');
                names.push_str(hop);
            }
        }
        self.records.push_back(Record {
            names: names.into_boxed_str(),
            route,
            outbound,
            until,
        });
    }

    /// REGISTER finals belong only to the registration exchange. Retired paths
    /// admit already-owned transactions and their matching CANCEL/non-2xx ACK.
    pub fn inbound(
        &mut self,
        owner: B,
        now_ns: u64,
        route: Route,
        message: &str,
    ) -> Result<bool, Error> {
        self.expire(owner, now_ns)?;
        let key = Key::parse(message)?;
        let response = status(message) != 0;
        if response && key.method == "REGISTER" {
            return Ok(false);
        }
        let until = if route.path == self.current {
            None
        } else {
            let Some(prior) = self
                .records
                .iter()
                .rev()
                .find(|r| r.route == route && r.matches(response, &key, !response))
            else {
                return Ok(false);
            };
            prior.until
        };
        if !response {
            self.remember(&key, false, route, until);
        }
        Ok(true)
    }

    pub fn outbound(&mut self, owner: B, now_ns: u64, request: &str) -> Result<Route, Error> {
        self.expire(owner, now_ns)?;
        if status(request) != 0 {
            return Err(Error::InvalidRequest);
        }
        let current = Route::datagram(self.current);
        if request == "\r\n\r\n" || request.starts_with("REGISTER ") {
            return Ok(current);
        }
        let key = Key::parse(request)?;
        let (route, until) = self
            .records
            .iter()
            .rev()
            .find(|r| r.matches(true, &key, true))
            .map_or((current, None), |r| (r.route, r.until));
        self.remember(&key, true, route, until);
        Ok(route)
    }

    fn response_route(&self, key: &Key<'_>) -> Option<Route> {
        self.records
            .iter()
            .rev()
            .find(|r| r.matches(false, key, false))
            .map(|r| r.route)
    }

    /// Look up the original server stream after expire(owner, now_ns).
    /// The caller still checks its live stream generation before answering.
    pub fn stream_for(&self, owner: B, response: &str) -> Result<Option<Route>, Error> {
        if owner != self.owner {
            return Err(Error::Stale);
        }
        if status(response) == 0 {
            return Err(Error::InvalidRequest);
        }
        let key = Key::parse(response)?;
        Ok(self.response_route(&key).filter(|r| r.stream.is_some()))
    }

    /// Supply the still-open original stream route, if any. An epoch mismatch
    /// is terminal even when the path itself remains open.
    pub fn answer(
        &mut self,
        owner: B,
        now_ns: u64,
        response: &str,
        live: Option<Route>,
    ) -> Result<Route, Error> {
        self.expire(owner, now_ns)?;
        if status(response) == 0 {
            return Err(Error::InvalidRequest);
        }
        let key = Key::parse(response)?;
        let route = self
            .response_route(&key)
            .unwrap_or(Route::datagram(self.current));
        let tcp = key
            .via
            .split_ascii_whitespace()
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("SIP/2.0/TCP"));
        // A known request without a stream came over the connection we opened,
        // and its answer returns there. An unknown one has no way back.
        let known = self.response_route(&key).is_some();
        if (route.stream.is_some() && Some(route) != live) || (tcp && !known) {
            return Err(Error::InvalidPath);
        }
        Ok(route)
    }
}

/// Deferred non-registration traffic. On overflow leave all queued messages
/// untouched. The caller must handle the returned capacity error explicitly.
#[derive(Default)]
pub struct Pending {
    queue: VecDeque<String>,
}

impl Pending {
    pub fn defer(&mut self, message: String) -> Result<bool, Error> {
        if message.len() > MAX_HEADER + 4 + MAX_BODY {
            return Err(Error::TooLarge);
        }
        if self.queue.contains(&message) {
            return Ok(false);
        }
        if self.queue.len() >= MAX_RECORDS {
            return Err(Error::TooMany);
        }
        self.queue.push_back(message);
        Ok(true)
    }
    pub fn pop(&mut self) -> Option<String> {
        self.queue.pop_front()
    }
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    pub fn scan_budget(&self) -> usize {
        (MAX_RECORDS - self.queue.len()).min(8)
    }
    pub fn queued_cancel(&mut self, invite: &str) -> Option<String> {
        let n = self.queue.iter().position(|s| matches_cancel(invite, s))?;
        self.queue.remove(n)
    }
}
