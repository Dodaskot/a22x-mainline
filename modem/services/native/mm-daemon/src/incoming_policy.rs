// SPDX-License-Identifier: GPL-2.0-or-later
//! Desktop policy on the private Authority1 interface. No Invoke, transport
//! or activation. The client must pin the current unique owner without auto-start.
use super::*;
use a22x_telephony::backend::screening::{Call, Decision, Peer, Presentation, Rule, Scope, Sms};
use a22x_telephony::backend::screening_match::Matcher;

#[cfg(all(test, not(feature = "service")))]
#[path = "incoming_request_tests.rs"]
mod request_tests;
#[path = "incoming_storage.rs"]
mod storage;

type Row<'a> = (&'a str, &'a str, &'a str, &'a str);
type Checked<T> = std::result::Result<T, MethodErr>;

pub(super) fn edits(m: &Message) -> bool {
    matches!(
        m.member().as_deref(),
        Some("SetIncomingRule" | "SetIncomingRuleFromItem")
    )
}

pub(super) fn handles(m: &Message) -> bool {
    m.interface().as_deref() == Some(EXT)
        && (edits(m)
            || matches!(
                m.member().as_deref(),
                Some("GetIncomingRules" | "GetIncomingDecision")
            ))
}

fn row(peer: Peer<'_>, rule: Rule) -> Row<'_> {
    let (kind, address) = match peer {
        Peer::Address(value) => ("address", value),
        Peer::Presentation(Presentation::Withheld) => ("withheld", ""),
        Peer::Presentation(Presentation::Unknown) => ("unknown", ""),
        Peer::Presentation(Presentation::Unavailable) => ("unavailable", ""),
    };
    (kind, address, voice(rule.call), message(rule.sms))
}

/// One list entry: an exact peer, or a pattern or phrase.
pub(super) enum Entry<'a> {
    Peer(Peer<'a>),
    Match(Matcher),
}

fn match_row(m: &Matcher, rule: Rule) -> Row<'_> {
    (m.kind(), m.text(), voice(rule.call), message(rule.sms))
}

pub(super) fn parse_entry<'a>(fields: Row<'a>) -> Checked<(Entry<'a>, Rule)> {
    if matches!(fields.0, "starts" | "ends" | "contains" | "phrase") {
        let (_, rule) = parse(("withheld", "", fields.2, fields.3))?;
        let m = Matcher::parse(fields.0, fields.1).map_err(|_| invalid())?;
        return Ok((Entry::Match(m), rule));
    }
    let (peer, rule) = parse(fields)?;
    Ok((Entry::Peer(peer), rule))
}

fn voice(call: Option<Call>) -> &'static str {
    match call {
        None => "",
        Some(Call::Ring) => "ring",
        Some(Call::Silence) => "silence",
        Some(Call::Reject) => "reject",
    }
}

fn message(sms: Option<Sms>) -> &'static str {
    match sms {
        None => "",
        Some(Sms::Notify) => "notify",
        Some(Sms::Filter) => "filter",
    }
}

fn parse((kind, value, call, sms): Row<'_>) -> Checked<(Peer<'_>, Rule)> {
    let peer = match (kind, value) {
        ("address", addr) => Peer::Address(addr),
        ("withheld", "") => Peer::Presentation(Presentation::Withheld),
        ("unknown", "") => Peer::Presentation(Presentation::Unknown),
        ("unavailable", "") => Peer::Presentation(Presentation::Unavailable),
        _ => return Err(invalid()),
    };
    let call = match call {
        "" => None,
        "ring" => Some(Call::Ring),
        "silence" => Some(Call::Silence),
        "reject" => Some(Call::Reject),
        _ => return Err(invalid()),
    };
    let sms = match sms {
        "" => None,
        "notify" => Some(Sms::Notify),
        "filter" => Some(Sms::Filter),
        _ => return Err(invalid()),
    };
    Ok((peer, Rule { call, sms }))
}

#[derive(Default)]
pub(super) struct Policy {
    // Zero disables this interface only. An unreadable policy must never
    // cause a reset or stop the ordinary mobile service.
    revision: u64,
    disk: Option<storage::Disk>,
}

impl Policy {
    /// A list that failed to load or verify is closed alone.
    fn open(&self, part: storage::Part) -> bool {
        self.disk.as_ref().is_none_or(|d| d.open(part))
    }
}

pub(super) fn start(
    policy: Option<&crate::admission::Admission>,
    incarnation: NonZeroU32,
) -> (Policy, Backend) {
    let mut backend = Backend::new(incarnation);
    let disk = match policy
        .map(|p| storage::Disk::load(&p.profile, &mut backend))
        .transpose()
    {
        Ok(disk) => disk,
        Err(_) => {
            crate::note("incoming rules unavailable");
            return (Policy::default(), Backend::new(incarnation));
        }
    };
    (Policy { revision: 1, disk }, backend)
}

impl Manager<'_> {
    fn rule_scope(&self, path: &str, epoch: u64) -> Checked<(Scope, Option<Binding>)> {
        if path == ROOT && epoch == 0 {
            return Ok((Scope::Global, None));
        }
        let owner = Slot::ALL
            .into_iter()
            .find(|slot| &*modem(*slot) == path)
            .and_then(|slot| self.authority_binding(slot))
            .filter(|binding| self.authority_matches(*binding, epoch))
            .ok_or_else(|| failure("WrongState"))?;
        let card = self
            .backend
            .incoming_card(owner)
            .map_err(|e| failure(e.mm()))?;
        Ok((Scope::Card(card), Some(owner)))
    }

    fn policy_item(
        &self,
        path: ObjectPath,
        owner: Option<Binding>,
    ) -> Checked<&a22x_telephony::backend::Object> {
        if !self.work.enabled() {
            return Err(failure("NotFound"));
        }
        self.backend
            .objects()
            .find(|item| {
                owner.is_none_or(|binding| binding == item.owner)
                    && child(item.id, item.state) == path
                    && item.direction == a22x_telephony::backend::Direction::Incoming
                    && self.authority_child_epoch(item).is_some()
                    && self.published_child(item)
            })
            .ok_or_else(|| failure("NotFound"))
    }

    fn set_rule(
        &mut self,
        scope: Scope,
        revision: u64,
        fields: Row<'_>,
        source: Option<(Binding, Id)>,
    ) -> Checked<u64> {
        if revision != self.incoming_policy.revision {
            return Err(failure("WrongState"));
        }
        let next = revision.checked_add(1).ok_or_else(|| failure("TooMany"))?;
        let (entry, rule) = parse_entry(fields)?;
        if source.is_some() && matches!(entry, Entry::Match(_)) {
            return Err(invalid());
        }
        let part = match entry {
            Entry::Peer(_) => storage::Part::Exact,
            Entry::Match(_) => storage::Part::Patterns,
        };
        if !self.incoming_policy.open(part) {
            return Err(failure("Failed"));
        }
        if scope == Scope::Global {
            if let Some(disk) = &mut self.incoming_policy.disk {
                // Validate and serialize in a private copy. Card exceptions
                // and all message/call records stay out of the saved lists.
                // Only the file of this kind is written; the other is untouched.
                let mut candidate = Backend::new(NonZeroU32::MIN);
                match part {
                    storage::Part::Exact => {
                        for (key, value) in self
                            .backend
                            .incoming_rules(scope)
                            .map_err(|e| failure(e.mm()))?
                        {
                            candidate
                                .set_incoming_rule(scope, key, value)
                                .map_err(|e| failure(e.mm()))?;
                        }
                    }
                    storage::Part::Patterns => {
                        for (key, value) in self
                            .backend
                            .incoming_matches(scope)
                            .map_err(|e| failure(e.mm()))?
                        {
                            candidate
                                .set_incoming_match(scope, key.clone(), value)
                                .map_err(|e| failure(e.mm()))?;
                        }
                    }
                }
                match &entry {
                    Entry::Peer(peer) => candidate.set_incoming_rule(scope, *peer, rule),
                    Entry::Match(m) => candidate.set_incoming_match(scope, m.clone(), rule),
                }
                .map_err(|e| failure(e.mm()))?;
                if disk
                    .commit(
                        &self.policy.ok_or_else(|| failure("Failed"))?.profile,
                        &self.backend,
                        &candidate,
                        part,
                    )
                    .is_err()
                {
                    // After a rename the result can be uncertain. Never
                    // acknowledge, retry or overwrite a divergent file.
                    disk.close(part);
                    return Err(failure("Failed"));
                }
            }
        }
        // The single-writer loop has not yielded since validation.
        if let Some((owner, id)) = source {
            self.backend
                .set_incoming_rule_from_item(owner, id, fields.1, scope, rule)
        } else {
            match entry {
                Entry::Peer(peer) => self.backend.set_incoming_rule(scope, peer, rule),
                Entry::Match(m) => self.backend.set_incoming_match(scope, m, rule),
            }
        }
        .map_err(|e| failure(e.mm()))?;
        self.incoming_policy.revision = next;
        Ok(next)
    }

    /// The caller has already checked that this request names our private method.
    pub(super) fn incoming_request(&mut self, request: &Message) -> Reply {
        let member = request.member().ok_or_else(invalid)?;
        if request.path().as_deref() != Some(ROOT)
            || request.destination().as_deref() != Some(self.connection.unique_name().as_ref())
            || request.get_auto_start()
            || request.get_no_reply()
            || !self.owns_mm()
        {
            return Err(failure("WrongState"));
        }
        validate_with(request, EXT, &member, self.methods())?;
        self.mobile_lines_request(request)?;
        if let Some(policy) = self.policy {
            if policy.current(self.connection).is_err()
                || (edits(request) && !policy.permit_write(self.connection, None))
            {
                return Err(failure("Unauthorized"));
            }
        }
        if let (Some(disk), Some(policy)) = (&mut self.incoming_policy.disk, self.policy) {
            for part in storage::Part::ALL {
                if disk.open(part) && disk.verify(&policy.profile, &self.backend, part).is_err() {
                    disk.close(part);
                }
            }
        }
        if !storage::Part::ALL
            .into_iter()
            .any(|p| self.incoming_policy.open(p))
        {
            return Err(failure("Failed"));
        }
        if self.incoming_policy.revision == 0 {
            return Err(failure("Failed"));
        }
        let (path, epoch) = request.read2::<ObjectPath, u64>().map_err(|_| invalid())?;
        let (scope, owner) = self.rule_scope(&path, epoch)?;
        let reply = request.method_return();
        match &*member {
            "GetIncomingRules" => {
                let mut rows: Vec<_> = Vec::new();
                if self.incoming_policy.open(storage::Part::Exact) {
                    rows.extend(
                        self.backend
                            .incoming_rules(scope)
                            .map_err(|e| failure(e.mm()))?
                            .map(|(peer, rule)| row(peer, rule)),
                    );
                }
                if self.incoming_policy.open(storage::Part::Patterns) {
                    rows.extend(
                        self.backend
                            .incoming_matches(scope)
                            .map_err(|e| failure(e.mm()))?
                            .map(|(m, rule)| match_row(m, rule)),
                    );
                }
                Ok(reply.append2(self.incoming_policy.revision, rows))
            }
            "SetIncomingRule" => {
                let (_, _, rev, fields) = request
                    .read4::<ObjectPath, u64, u64, Row>()
                    .map_err(|_| invalid())?;
                Ok(reply.append1(self.set_rule(scope, rev, fields, None)?))
            }
            "SetIncomingRuleFromItem" => {
                let (_, _, rev, (path, displayed, call, sms)) = request
                    .read4::<ObjectPath, u64, u64, (ObjectPath, &str, &str, &str)>()
                    .map_err(|_| invalid())?;
                let item = self.policy_item(path, owner)?;
                if item.number != displayed {
                    return Err(failure("WrongState"));
                }
                let source = Some((item.owner, item.id));
                let fields = ("address", displayed, call, sms);
                Ok(reply.append1(self.set_rule(scope, rev, fields, source)?))
            }
            "GetIncomingDecision" => {
                let owner = owner.ok_or_else(invalid)?;
                let (_, _, path) = request
                    .read3::<ObjectPath, u64, ObjectPath>()
                    .map_err(|_| invalid())?;
                let item = self.policy_item(path, Some(owner))?;
                let decision = self
                    .backend
                    .incoming_decision(owner, item.id)
                    .map_err(|e| failure(e.mm()))?;
                // This is a read. No client can consume another client's alert.
                Ok(reply.append1(match decision {
                    Decision::Call(value) => voice(Some(value)),
                    Decision::Sms(value) => message(Some(value)),
                }))
            }
            _ => Err(invalid()),
        }
    }
}
