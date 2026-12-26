use crate::binding::local_endpoint;
use crate::sip::{digits, head, parse_cseq, single, Transaction};
use crate::{headers_with_compact, status, Error, MAX_HEADER};

const SECOND: u64 = 1_000_000_000;
const OFFER_NS: u64 = 4 * SECOND;
const PROTECTED_NS: u64 = 6 * SECOND;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Initial,
    Refresh,
    Withdrawal,
    FreshWithdrawal,
}

impl Kind {
    fn fresh(self) -> bool {
        matches!(self, Self::Initial | Self::FreshWithdrawal)
    }
    fn withdrawal(self) -> bool {
        matches!(self, Self::Withdrawal | Self::FreshWithdrawal)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// The caller retains the original request for exact per-leg retransmission.
    Send {
        path: u64,
        attempt: u8,
    },
    /// Hand off to the existing owner. This crate never processes credentials.
    Challenge,
    Accepted {
        lifetime: u32,
        path: u64,
    },
    Rejected(u16),
    Timeout,
    /// Another transaction. Dispatch normally on the active path.
    Unrelated,
    /// An obsolete, duplicated or wrong-path final. Do not dispatch.
    Ignored,
    Waiting,
}

/// Only routing and binding information is retained. No raw REGISTER or response.
struct Leg {
    domain: Box<str>,
    contact: Box<str>,
    expires: u32,
    call: Box<str>,
    cseq: Box<str>,
    number: u32,
    branch: Box<str>,
}

impl Leg {
    fn parse(request: &str, kind: Kind) -> Result<Self, Error> {
        if head(request).len() > MAX_HEADER {
            return Err(Error::TooLarge);
        }
        let line = request.split_once("\r\n").ok_or(Error::Incomplete)?.0;
        let domain = line
            .strip_prefix("REGISTER sip:")
            .and_then(|s| s.strip_suffix(" SIP/2.0"))
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
            })
            .ok_or(Error::InvalidRequest)?;
        if !request.ends_with("\r\n\r\n")
            || head(request).len() + 4 != request.len()
            || request.contains('\0')
        {
            return Err(Error::InvalidRequest);
        }
        let tx = Transaction::parse(request, true)?;
        let mut lengths = headers_with_compact(request, "Content-Length");
        if lengths.next().is_some_and(|v| v != "0") || lengths.next().is_some() {
            return Err(Error::InvalidLength);
        }
        let (number, "REGISTER") = parse_cseq(tx.cseq).ok_or(Error::InvalidRequest)? else {
            return Err(Error::InvalidRequest);
        };
        let duration = single(request, "Expires")?;
        if !digits(duration) || duration.len() > 10 {
            return Err(Error::InvalidExpiry);
        }
        let expires = duration.parse().map_err(|_| Error::InvalidExpiry)?;
        if (expires == 0) != kind.withdrawal() {
            return Err(Error::InvalidExpiry);
        }
        let contact = single(request, "Contact")?;
        let ep = local_endpoint(contact)?;
        // Retain the plain binding only, excluding any protected feature values.
        let contact = format!(
            "<sip:{}@{}:{}>",
            ep.user,
            crate::address::host(ep.address),
            ep.port
        );
        Ok(Self {
            domain: domain.into(),
            contact: contact.into_boxed_str(),
            expires,
            call: tx.call.into(),
            cseq: tx.cseq.into(),
            number,
            branch: tx.branch.into(),
        })
    }

    fn matches(&self, response: &str) -> bool {
        Transaction {
            call: &self.call,
            cseq: &self.cseq,
            branch: &self.branch,
        }
        .matches(response, self.expires == 0)
    }
}

#[derive(PartialEq, Eq)]
enum Phase {
    Offer,
    Handoff,
    Protected,
}

struct Exchange {
    kind: Kind,
    phase: Phase,
    initial_path: u64,
    path: u64,
    backup: Option<u64>,
    leg: Leg,
    attempts: u8,
    deadline: Option<u64>,
}

impl Exchange {
    fn transmit(&mut self, now_ns: u64) -> Result<Step, Error> {
        let interval = if self.phase == Phase::Protected {
            PROTECTED_NS
        } else {
            OFFER_NS
        };
        self.deadline = Some(now_ns.checked_add(interval).ok_or(Error::Overflow)?);
        self.attempts += 1;
        Ok(Step::Send {
            path: self.path,
            attempt: self.attempts,
        })
    }
}

/// A single operation at a time for one caller-supplied generation (e.g. Binding).
/// All timestamps are in the same CLOCK_BOOTTIME nanosecond domain. Only the
/// outer worker owns lease expiry, registration loss and the right to start a new operation.
pub struct Registration<B> {
    owner: B,
    serial: u64,
    last_ns: u64,
    exchange: Option<Exchange>,
    binding: Option<(Box<str>, Box<str>)>,
    last_cseq: Option<(Box<str>, u32)>,
}

impl<B: Copy + Eq> Registration<B> {
    pub fn new(owner: B) -> Self {
        Self {
            owner,
            serial: 0,
            last_ns: 0,
            exchange: None,
            binding: None,
            last_cseq: None,
        }
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.exchange.as_ref()?.deadline
    }

    pub fn in_progress(&self) -> bool {
        self.exchange.is_some()
    }

    /// A synchronous owner's actual delivery may finish later than selection.
    /// Start the wait after the receipt, before any read or timer is accepted.
    pub(crate) fn sent_at(&mut self, owner: B, serial: u64, now_ns: u64) -> Result<(), Error> {
        self.check(owner, serial, now_ns)?;
        let x = self.exchange.as_mut().ok_or(Error::Stale)?;
        let interval = match x.phase {
            Phase::Offer => OFFER_NS,
            Phase::Protected => PROTECTED_NS,
            Phase::Handoff => return Err(Error::InvalidContext),
        };
        x.deadline = Some(now_ns.checked_add(interval).ok_or(Error::Overflow)?);
        self.last_ns = now_ns;
        Ok(())
    }

    /// Begin on one or two caller-resolved, advertised proxy slots. The second
    /// slot is eligible only during a fresh unchallenged offer. A final, an
    /// unknown send outcome or a protected-leg timeout never causes failover.
    pub fn begin_fresh(
        &mut self,
        owner: B,
        serial: u64,
        now_ns: u64,
        paths: &[u64],
        request: &str,
    ) -> Result<Step, Error> {
        let (first, backup) = match paths {
            [first] => (*first, None),
            [first, second] if first != second => (*first, Some(*second)),
            _ => return Err(Error::InvalidPath),
        };
        let kind = if single(request, "Expires")? == "0" {
            Kind::FreshWithdrawal
        } else {
            Kind::Initial
        };
        let step = self.begin(owner, serial, now_ns, kind, first, request)?;
        self.exchange.as_mut().ok_or(Error::Stale)?.backup = backup;
        Ok(step)
    }

    fn check(&self, owner: B, serial: u64, now_ns: u64) -> Result<(), Error> {
        if self.owner != owner
            || serial != self.serial
            || now_ns < self.last_ns
            || self.exchange.is_none()
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn begin(
        &mut self,
        owner: B,
        serial: u64,
        now_ns: u64,
        kind: Kind,
        path: u64,
        request: &str,
    ) -> Result<Step, Error> {
        if owner != self.owner || serial <= self.serial || now_ns < self.last_ns {
            return Err(Error::Stale);
        }
        if self.exchange.is_some() {
            return Err(Error::Busy);
        }
        let leg = Leg::parse(request, kind)?;
        if self
            .last_cseq
            .as_ref()
            .is_some_and(|(call, seq)| call == &leg.call && leg.number <= *seq)
        {
            return Err(Error::Stale);
        }
        if kind != Kind::Initial {
            if let Some((domain, contact)) = &self.binding {
                if domain != &leg.domain || contact != &leg.contact {
                    return Err(Error::InvalidContext);
                }
            } else if kind == Kind::FreshWithdrawal {
                return Err(Error::InvalidContext);
            }
        }
        let mut exchange = Exchange {
            kind,
            phase: Phase::Offer,
            initial_path: path,
            path,
            backup: None,
            leg,
            attempts: 0,
            deadline: None,
        };
        let send = exchange.transmit(now_ns)?;
        self.serial = serial;
        self.last_ns = now_ns;
        self.last_cseq = Some((exchange.leg.call.clone(), exchange.leg.number));
        self.exchange = Some(exchange);
        Ok(send)
    }

    /// The owner has independently validated the challenge and supplied a new path.
    pub fn protected(
        &mut self,
        owner: B,
        serial: u64,
        now_ns: u64,
        path: u64,
        request: &str,
    ) -> Result<Step, Error> {
        self.check(owner, serial, now_ns)?;
        let old = self.exchange.as_ref().ok_or(Error::Stale)?;
        if old.phase != Phase::Handoff {
            return Err(Error::InvalidContext);
        }
        if path == old.path {
            return Err(Error::InvalidPath);
        }
        let leg = Leg::parse(request, old.kind)?;
        if leg.domain != old.leg.domain
            || leg.contact != old.leg.contact
            || leg.expires != old.leg.expires
            || leg.call != old.leg.call
            || leg.number <= old.leg.number
            || leg.branch == old.leg.branch
        {
            return Err(Error::InvalidContext);
        }
        let mut next = Exchange {
            kind: old.kind,
            phase: Phase::Protected,
            initial_path: old.initial_path,
            path,
            backup: None,
            leg,
            attempts: 0,
            deadline: None,
        };
        let send = next.transmit(now_ns)?;
        self.last_ns = now_ns;
        self.last_cseq = Some((next.leg.call.clone(), next.leg.number));
        self.exchange = Some(next);
        Ok(send)
    }

    pub fn observe(
        &mut self,
        owner: B,
        serial: u64,
        now_ns: u64,
        path: u64,
        response: &str,
    ) -> Result<Step, Error> {
        self.observe_with(owner, serial, now_ns, path, response, |_, _| {})
    }

    pub(crate) fn observe_with(
        &mut self,
        owner: B,
        serial: u64,
        now_ns: u64,
        path: u64,
        response: &str,
        counts: impl FnOnce(usize, usize),
    ) -> Result<Step, Error> {
        self.check(owner, serial, now_ns)?;
        self.last_ns = now_ns;
        let exchange = self.exchange.as_mut().ok_or(Error::Stale)?;
        let code = status(response);
        if !exchange.leg.matches(response) {
            // No other signaling is usable on a tentative path, nor are late REGISTER finals.
            return Ok(
                if (exchange.phase == Phase::Protected && path == exchange.path)
                    || (code != 0
                        && headers_with_compact(response, "CSeq")
                            .any(|v| matches!(parse_cseq(v), Some((_, "REGISTER")))))
                {
                    Step::Ignored
                } else {
                    Step::Unrelated
                },
            );
        }
        let expected =
            if exchange.phase == Phase::Protected && code != 200 && !exchange.kind.fresh() {
                exchange.initial_path
            } else {
                exchange.path
            };
        if path != expected || exchange.phase == Phase::Handoff {
            return Ok(Step::Ignored);
        }
        if exchange.phase == Phase::Offer && code == 401 {
            exchange.phase = Phase::Handoff;
            exchange.deadline = None;
            return Ok(Step::Challenge);
        }
        let exchange = self.exchange.take().ok_or(Error::Stale)?;
        if code != 200 || (exchange.phase == Phase::Offer && exchange.kind.fresh()) {
            return Ok(Step::Rejected(code));
        }
        let lifetime = crate::binding::binding_grant_observed(
            response,
            &exchange.leg.contact,
            exchange.leg.expires,
            counts,
        )?
        .lifetime;
        self.binding = (lifetime != 0).then_some((exchange.leg.domain, exchange.leg.contact));
        Ok(Step::Accepted { lifetime, path })
    }

    /// Only call when the previous send was known to complete. Unknown transport
    /// outcomes must be interrupted, never driven by a retransmission timer.
    pub fn tick(&mut self, owner: B, serial: u64, now_ns: u64) -> Result<Step, Error> {
        self.check(owner, serial, now_ns)?;
        self.last_ns = now_ns;
        let exchange = self.exchange.as_mut().ok_or(Error::Stale)?;
        if exchange.deadline.is_none_or(|d| now_ns < d) {
            return Ok(Step::Waiting);
        }
        if exchange.attempts >= 3 {
            if let Some(path) = exchange.backup.take() {
                exchange.path = path;
                exchange.initial_path = path;
                exchange.attempts = 0;
                return exchange.transmit(now_ns);
            }
            self.exchange = None;
            return Ok(Step::Timeout);
        }
        exchange.transmit(now_ns)
    }

    /// Cancel only this operation. Previously accepted binding metadata survives
    /// for an explicit withdrawal. Drop the whole state on a generation change.
    pub fn interrupt(&mut self, owner: B) -> Result<(), Error> {
        if owner != self.owner {
            return Err(Error::Stale);
        }
        self.exchange = None;
        Ok(())
    }
}

/// Extract the preferred public identity and Service-Route order after an accepted REGISTER.
pub struct ServiceRoute<'a> {
    pub identity: &'a str,
    pub routes: Vec<&'a str>,
}

impl<'a> ServiceRoute<'a> {
    /// Atomically adopt the public identity and ordered routes. A withdrawal
    /// must first prove the original binding is absent or has zero lifetime.
    pub fn accepted(
        &mut self,
        response: &'a str,
        fallback: &'a str,
        withdrawal_contact: Option<&str>,
        observe: impl FnOnce(usize, usize),
    ) -> Result<&'a str, Error> {
        if status(response) != 200 {
            return Err(Error::InvalidContext);
        }
        if let Some(contact) = withdrawal_contact {
            crate::binding::binding_grant_observed(response, contact, 0, observe)?;
        }
        *self = accepted_route(response, fallback)?;
        Ok(response)
    }
}

/// The public identities of a registration in the order of the registrar.
pub fn associated_identities(response: &str) -> Result<Vec<&str>, Error> {
    let mut found = Vec::new();
    for field in headers_with_compact(response, "P-Associated-URI") {
        for item in crate::binding::items(field, b',') {
            let item = item?.trim();
            let uri = if let Some((_, tail)) = item.split_once('<') {
                tail.split_once('>').ok_or(Error::InvalidHeader)?.0
            } else {
                item
            };
            if uri.is_empty() || uri.contains(['\0', '\r', '\n']) {
                return Err(Error::InvalidHeader);
            }
            found.push(uri);
        }
    }
    Ok(found)
}

/// Which public identity of a registration names the subscriber in calls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Naming {
    /// The default one, whatever it is.
    #[default]
    First,
    /// The first of a kind, or the default one if there is none.
    Tel,
    Sip,
}

impl Naming {
    /// Where in the list of the registrar the choice is.
    pub fn choose(self, named: &[impl AsRef<str>]) -> usize {
        let start = match self {
            Self::First => return 0,
            Self::Tel => "tel:",
            Self::Sip => "sip:",
        };
        let found = named.iter().position(|uri| uri.as_ref().starts_with(start));
        found.unwrap_or(0)
    }

    /// The choice in an answer which `accepted_route` takes.
    pub fn of(self, response: &str) -> Option<&str> {
        let named = associated_identities(response).ok()?;
        named.get(self.choose(&named)).copied()
    }
}

pub fn accepted_route<'a>(response: &'a str, fallback: &'a str) -> Result<ServiceRoute<'a>, Error> {
    if status(response) != 200 || head(response).len() > MAX_HEADER {
        return Err(Error::InvalidContext);
    }
    // The first one is the default public identity (TS 24.229 5.1.1.2). Stock
    // names itself with it in From and P-Preferred-Identity. An operator with
    // another wish has it in its profile, see `Naming`.
    let identity = associated_identities(response)?.into_iter().next();
    let mut routes = Vec::new();
    for field in headers_with_compact(response, "Service-Route") {
        for item in crate::binding::items(field, b',') {
            let item = item?;
            if item.trim().is_empty() {
                return Err(Error::InvalidHeader);
            }
            routes.push(item);
        }
    }
    Ok(ServiceRoute {
        identity: identity.unwrap_or(fallback),
        routes,
    })
}
