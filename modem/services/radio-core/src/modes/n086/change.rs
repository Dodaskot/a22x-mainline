//! Verify observed receipts only. The caller owns authorization, persistent
//! operation identity and the two-slot handover policy.
use super::{Boundary, Fault, Kind, Phase, Record, Sample, Witness, FRESH_NS, SET_ACK};
use crate::{
    modes::{Modes, Pair, Reading, Unavailable},
    Binding,
};

/// One explicit owner decision. Bind the serial to the exact preceding
/// GET id, its CP code and the target code. No authority is created here.
#[derive(Debug, Eq, PartialEq)]
pub struct AuthorizedSet {
    pub witness: Witness,
    pub serial: u64,
    pub base_id: u64,
    pub expected: u8,
    pub requested: u8,
    pub approved_ns: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GetReceipt {
    pub witness: Witness,
    pub record: Record,
    pub pair: Pair,
}

/// An intermediate acknowledgment. It does not confirm CurrentModes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SetReceipt {
    pub serial: u64,
    pub witness: Witness,
    pub before: GetReceipt,
    pub record: Record,
}

/// A matching GET after the same admitted SET and acknowledgment.
#[derive(Debug, Eq, PartialEq)]
pub struct VerifiedSet {
    pub set: SetReceipt,
    pub after: GetReceipt,
}

impl Modes {
    /// Return the original GET including its independent witness and time.
    pub fn get_receipt_n086(&self, owner: Binding, now_boot_ns: u64) -> Option<GetReceipt> {
        let record = self.extension.last_get?;
        if record.faults != 0 {
            return None;
        }
        Some(GetReceipt {
            pair: self.confirmed_at(owner, now_boot_ns)?,
            witness: self.extension.witness?,
            record,
        })
    }

    fn check_ack(
        &self,
        authorization: &AuthorizedSet,
        ack: Sample<'_>,
        now: u64,
    ) -> Result<SetReceipt, Fault> {
        if authorization.serial == 0
            || authorization.serial == u64::MAX
            || authorization.serial <= self.extension.last_serial
        {
            return Err(Fault::Authorization);
        }
        if self.extension.last_get.is_some_and(|get| get.faults != 0) {
            return Err(Fault::FaultsChanged);
        }
        let before = self
            .get_receipt_n086(self.owner, now)
            .ok_or(Fault::Expired)?;
        if authorization.witness != before.witness || ack.witness != before.witness {
            return Err(Fault::Binding);
        }
        if authorization.base_id != before.record.id
            || before.record.value != Some(u16::from(authorization.expected))
            || !matches!(
                (authorization.expected, authorization.requested),
                (75, 11) | (11, 75)
            )
        {
            return Err(Fault::Authorization);
        }
        let record = Record::parse(ack.line)?;
        if !record.matches(ack.witness) {
            return Err(Fault::Binding);
        }
        if before.record.id.checked_add(1) != Some(record.id) {
            return Err(Fault::Identifier);
        }
        if record.faults != 0 {
            return Err(Fault::FaultsChanged);
        }
        if record.kind != Kind::Set
            || record.phase != Phase::Reply
            || record.requested != authorization.requested
            || record.value != Some(SET_ACK)
        {
            return Err(Fault::NotSetAck);
        }
        if authorization.approved_ns < before.record.received_ns
            || authorization.approved_ns > record.sent_ns
            || record.sent_ns <= before.record.received_ns
        {
            return Err(Fault::Clock);
        }
        record.check_reply_time(now)?;
        Ok(SetReceipt {
            serial: authorization.serial,
            witness: before.witness,
            before,
            record,
        })
    }

    /// Consume an owner's single decision and the terminal SET record. The
    /// previous public mode is withdrawn until an independent GET arrives.
    pub fn observe_set_n086(
        &mut self,
        authorization: AuthorizedSet,
        ack: Sample<'_>,
        now_boot_ns: u64,
    ) -> Result<SetReceipt, Fault> {
        let checked = self.check_ack(&authorization, ack, now_boot_ns);
        let _ = self.invalidate_n086();
        self.reading = Reading::Unavailable(Unavailable::Indeterminate);
        if self.extension.witness == Some(authorization.witness) && authorization.serial != u64::MAX
        {
            self.extension.last_serial = self.extension.last_serial.max(authorization.serial);
        }
        let set = checked?;
        self.extension.last_id = set.record.id;
        self.extension.now_ns = now_boot_ns;
        self.extension.expires_ns = Some(set.record.sent_ns.saturating_add(FRESH_NS + 1));
        self.extension.pending = Some(set);
        Ok(set)
    }

    /// Match the exact previously observed ACK again before accepting the
    /// next GET. A different actual mode is published as reported, but is
    /// never a successful change. The pending operation is consumed once.
    pub fn verify_set_n086(
        &mut self,
        serial: u64,
        ack: Sample<'_>,
        reply: Sample<'_>,
        now_boot_ns: u64,
    ) -> Result<VerifiedSet, Fault> {
        let set = self.extension.pending.take().ok_or(Fault::Replay)?;
        let _ = self.invalidate_n086();
        if serial != set.serial {
            return Err(Fault::Authorization);
        }
        if ack.witness != set.witness || reply.witness != set.witness {
            return Err(Fault::Binding);
        }
        if Record::parse(ack.line)? != set.record {
            return Err(Fault::NotSetAck);
        }
        let confirmation = self
            .observe_n086(ack, reply, now_boot_ns, Boundary::VerifySet)
            .result?;
        if confirmation.set_matches != Some(true) {
            return Err(Fault::SetMismatch);
        }
        let after = self
            .get_receipt_n086(self.owner, now_boot_ns)
            .ok_or(Fault::Expired)?;
        Ok(VerifiedSet { set, after })
    }
}
