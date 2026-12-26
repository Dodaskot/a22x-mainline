//! The journalled MM interface operation is the only PDN writer. A reader
//! takes an immutable view of calls1 without advancing the CS or SMS cursor.
use super::{clock, decode, Command, Delivery, Error, Node, Result, Ring, Slot, Wire};
use a22x_ims_runtime::{
    iface::{
        pdn::{Port, Reservation, Row},
        Action, Intent, Interface, Sample,
    },
    Outcome,
};
use a22x_n084_io::FileName;
use a22x_profile_service::Observation;
use a22x_telephony::registration::Status;

#[cfg(test)]
#[path = "wire_pdn_tests.rs"]
mod tests;

fn packet_matches(raw: Observation, sample: Sample) -> bool {
    let card = raw.key();
    let g = sample.generation;
    card.run_ns == g.run_ns
        && card.epoch == g.epoch
        && card.card_event == g.card_event
        && raw.sample().status() == Status::Ready
        && sample.sim_ready
        && sample.ps_act == 33
        && raw.sample().ps().is_some_and(|p| {
            p.event > card.card_event
                && p.registered()
                && p.act == sample.ps_act
                && p.code == sample.ps
        })
}

struct Writer<'a> {
    wire: &'a mut Wire,
    sample: Sample,
    issued_ns: u64,
    allowed: Option<Reservation>,
}

impl Port for Writer<'_> {
    fn submit(&mut self, key: Reservation, command: Command<'_>) -> Result<Delivery> {
        if self.allowed.take() != Some(key)
            || !matches!(
                (key.intent.action, &command),
                (Action::Define, Command::Ims2Define) | (Action::Activate, Command::Ims2Activate)
            )
        {
            return Err(Error::Stale);
        }
        let owner = key.intent.binding;
        let w = &mut self.wire;
        let fd = w.nodes.open(Node::Command)?;
        w.confirm_pdn(key.intent, self.sample)?;
        w.nodes.confirm_initial(&fd)?;
        if w.voice_cut(owner)?.calls != key.floor {
            return Err(Error::Stale);
        }
        let now = clock()?.boot_ns;
        if now < self.issued_ns {
            return Err(Error::Stale);
        }
        let deadline = self
            .issued_ns
            .saturating_add(100_000_000)
            .min(key.deadline_ns);
        w.io.submit_on(owner, key.tag, now, deadline, fd, command)
    }

    fn next(&mut self, _: u32) -> Result<Option<Row>> {
        Err(Error::Unsupported)
    }
}

struct Snapshot {
    ring: Ring,
    key: Reservation,
}
impl Port for Snapshot {
    fn submit(&mut self, _: Reservation, _: Command<'_>) -> Result<Delivery> {
        Err(Error::Unsupported)
    }
    fn next(&mut self, after: u32) -> Result<Option<Row>> {
        if after < self.key.floor {
            return Err(Error::Stale);
        }
        let Some(row) = self.ring.since(after)?.first() else {
            return Ok(None);
        };
        let bytes = decode(self.ring.fields(row).next().ok_or(Error::Protocol)?)?;
        Ok(Some(Row::parse(self.key, row.sequence, &bytes)))
    }
}

impl Wire {
    pub(crate) fn pdn_ready(&self, owner: a22x_n084_io::Binding, sample: Sample) -> Result<()> {
        if !self.events.is_empty() {
            return Err(Error::InProgress);
        }
        self.confirm_packet(owner, sample)?;
        let fd = self.nodes.open(Node::Command)?;
        self.nodes.confirm_initial(&fd)
    }

    fn confirm_pdn(&self, intent: Intent, sample: Sample) -> Result<()> {
        if sample.generation != intent.generation {
            return Err(Error::Stale);
        }
        self.confirm_packet(intent.binding, sample)
    }

    fn confirm_packet(&self, owner: a22x_n084_io::Binding, sample: Sample) -> Result<()> {
        if owner.slot != Slot::Two
            || self.run != sample.generation.run_ns
            || self.sms_open.is_some()
            || self.io.uncertain().is_some()
        {
            return Err(Error::Stale);
        }
        self.confirm_line(owner)?;
        if !crate::profiles::working_port(&self.nodes.read(Node::State)?, self.run)
            || !packet_matches(
                Observation::parse(&self.nodes.read(Node::Secondary)?)?,
                sample,
            )
        {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub(crate) fn submit_pdn(
        &mut self,
        machine: &mut Interface,
        tag: u64,
        intent: Intent,
        sample: Sample,
        now: u64,
        expires: u64,
    ) -> Result<Reservation> {
        // Nothing is written up to here, so the same command may be handed
        // over again once the port is free.
        if self.pdn_ready(intent.binding, sample).is_err() {
            return Err(Error::InProgress);
        }
        let key = Reservation {
            intent,
            tag,
            floor: self.voice_cut(intent.binding)?.calls,
            channel: FileName::Calls1,
            deadline_ns: expires,
        };
        // The command has a tenth of a second to reach the port. That time
        // begins here and not with the turn: the turn has just put two claims
        // on the disk, and right after a change of the card that alone takes
        // longer (24.12., SIM2 without VoLTE until the service was restarted).
        let issued = clock()?.boot_ns.max(now);
        let mut writer = Writer {
            wire: self,
            sample,
            issued_ns: issued,
            allowed: Some(key),
        };
        // Every refusal comes before the write. `Aborted` alone says that
        // something may have left.
        match machine.submit_pdn(key, issued, sample, &mut writer) {
            Ok(Delivery::Written) => Ok(key),
            Ok(_) => Err(Error::Aborted),
            Err(Error::Aborted) => Err(Error::Rejected),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn poll_pdn(
        &self,
        machine: &mut Interface,
        key: Reservation,
        sample: Sample,
        now: u64,
    ) -> Result<Option<Outcome>> {
        self.confirm_pdn(key.intent, sample)?;
        let ring = Ring::read(&self.nodes, Node::calls(Slot::Two))?;
        let stamp = clock()?.boot_ns;
        if stamp < now || stamp >= key.deadline_ns {
            return Err(Error::Timeout);
        }
        machine.poll_pdn(key, stamp, Some(sample), &mut Snapshot { ring, key })
    }
}
