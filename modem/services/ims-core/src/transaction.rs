//! Public transaction matching shared by a standalone request and an IMS loop.
use crate::sip::{digits, head, parse_cseq, unfold, Transaction};
use crate::{header, headers_with_compact, status, subscription_packet, Error, MAX_HEADER};
use std::borrow::Cow;

/// Normalize only fields relevant to proving withdrawal. The separator is
/// mandatory, and body lines cannot create apparent bindings.
pub fn withdrawal_head(message: &str) -> Result<Cow<'_, str>, Error> {
    let (h, _) = message.split_once("\r\n\r\n").ok_or(Error::Incomplete)?;
    if h.len() > MAX_HEADER {
        return Err(Error::TooLarge);
    }
    let unfolded = unfold(h);
    let mut result = String::new();
    let mut start = 0;
    for line in unfolded.split_inclusive('\n') {
        if let Some((field, _)) = line.split_once(':') {
            let name = field.trim_end_matches([' ', '\t']);
            if name.len() != field.len()
                && [
                    "Contact", "m", "Expires", "Call-ID", "i", "CSeq", "Via", "v",
                ]
                .iter()
                .any(|key| name.eq_ignore_ascii_case(key))
            {
                if result.is_empty() {
                    result.reserve(unfolded.len());
                    result.push_str(&unfolded[..start]);
                }
                result.push_str(name);
                result.push_str(&line[field.len()..]);
                start += line.len();
                continue;
            }
        }
        if !result.is_empty() {
            result.push_str(line);
        }
        start += line.len();
    }
    if result.is_empty() {
        Ok(unfolded)
    } else {
        Ok(Cow::Owned(result))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Match {
    Final,
    Subscription,
    Defer,
    Ignore,
}

/// Borrow only the matching fields of the caller's local projection.
pub struct Expected<'a> {
    transaction: Transaction<'a>,
    withdrawal: bool,
    register: bool,
}

impl<'a> Expected<'a> {
    pub fn new(request: &'a str) -> Result<Self, Error> {
        if head(request).len() > MAX_HEADER {
            return Err(Error::TooLarge);
        }
        let register = request.starts_with("REGISTER ");
        let withdrawal = register && header(request, "Expires") == "0";
        let transaction = Transaction::parse(request, withdrawal)?;
        let (_, method) = parse_cseq(transaction.cseq).ok_or(Error::InvalidRequest)?;
        if request.split_once(' ').is_none_or(|(m, _)| m != method) {
            return Err(Error::InvalidRequest);
        }
        Ok(Self {
            transaction,
            withdrawal,
            register,
        })
    }

    pub fn register(&self) -> bool {
        self.register
    }

    pub fn classify(&self, message: &str) -> Match {
        if self.transaction.matches(message, self.withdrawal) {
            return Match::Final;
        }
        if subscription_packet(message) {
            return Match::Subscription;
        }
        if status(message) == 0
            || headers_with_compact(message, "Call-ID").next() != Some(self.transaction.call)
        {
            return Match::Defer;
        }
        Match::Ignore
    }
}

/// A queued CANCEL must refer to the pending INVITE. Use the same singleton
/// checks and topmost Via as the live reader, including compact spellings.
/// Preserve the queue's decimal CSeq range of up to ten digits.
pub struct PendingInvite<'a> {
    call: &'a str,
    branch: &'a str,
    number: u64,
}

fn number(cseq: &str, method: &str) -> Option<u64> {
    let (n, token) = cseq.split_once([' ', '\t'])?;
    if n.len() > 10 || !digits(n) || token.trim_start_matches([' ', '\t']) != method {
        return None;
    }
    n.parse().ok()
}

impl<'a> PendingInvite<'a> {
    pub fn parse(invite: &'a str) -> Option<Self> {
        if head(invite).len() > MAX_HEADER || !invite.starts_with("INVITE ") {
            return None;
        }
        let tx = Transaction::parse(invite, false).ok()?;
        Some(Self {
            call: tx.call,
            branch: tx.branch,
            number: number(tx.cseq, "INVITE")?,
        })
    }

    pub fn matches(&self, message: &str) -> bool {
        message.starts_with("CANCEL ")
            && head(message).len() <= MAX_HEADER
            && Transaction::parse(message, false).is_ok_and(|tx| {
                tx.call == self.call
                    && tx.branch == self.branch
                    && number(tx.cseq, "CANCEL") == Some(self.number)
            })
    }
}
