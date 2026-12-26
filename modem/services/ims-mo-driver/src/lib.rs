//! Permission-gated persistent outgoing call driver for one immutable dialog.
//! The caller owns the only reader, clock, media queue and packet transport.
//! Hand each effect to the owner once, then return its correlated completion.
#![forbid(unsafe_code)]

use a22x_ims_adapters::{
    cp, incoming_sdp, multi, outgoing as mo, sip, voice,
    worker::{
        marker::Store,
        service::{Failure, Intent, Service, Voice},
        Clock,
    },
};
pub use a22x_telephony::{backend::Outcome, subscription::Binding, Error};
use std::collections::VecDeque;
use std::sync::Arc;

mod drive;

/// A normalized destination and an already selected, generation-bound profile.
/// No subscriber information, SIP bytes or modem parameters belong in logs.
pub struct Config {
    pub session: mo::Session,
    pub normalized: Option<String>,
    pub policy: sip::VoicePolicy,
    pub multi: bool,
    pub profile: Arc<cp::Profile>,
}

pub enum Input<'a> {
    Tick,
    Packet(&'a str),
    /// The owner received an INVITE response and the matching local hangup
    /// together. Do not separately submit the same response or hangup.
    HangupWithResponse(&'a str),
    Control {
        action: &'a Voice,
        rejected: bool,
    },
    Permit(bool),
    Complete {
        serial: u64,
        outcome: Outcome,
    },
}

/// The serial space is local to the (binding, dialog) pair. Every Plan,
/// Packet or Handoff requires exactly one Complete. Inviting needs Permit.
pub enum Output {
    Plan {
        serial: u64,
        plan: cp::Plan,
    },
    Packet {
        serial: u64,
        answer: bool,
        text: String,
    },
    Inviting,
    Report(mo::Report),
    Handoff {
        serial: u64,
        value: Box<multi::Handoff>,
    },
    Idle(String),
    Failed {
        serial: u64,
        error: Error,
        uncertain: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dialing,
    Prepare,
    Media,
    List,
    Cleanup,
    Packet,
    Prack,
    InitialAck,
    Release,
    ForeignReply,
    Handoff,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    Rejected,
    Hangup,
    Quit,
    Lost,
}

pub struct Driver {
    owner: Binding,
    dialog: u64,
    now: u64,
    call: mo::Outgoing,
    identity: String,
    profile: Arc<cp::Profile>,
    sdp: incoming_sdp::Session,
    /// Our description in the last accepted update of the answered call.
    local_sdp: Option<Box<str>>,
    last_offer: Option<(Box<str>, Box<str>)>,
    queue: VecDeque<mo::Intent>,
    flight: Option<Kind>,
    serial: u64,
    awaiting_permit: bool,
    /// The refused preparation has had its second attempt.
    prepared_again: bool,
    stopped: Option<Stop>,
    quiet: bool,
    retired: bool,
    closed: bool,
    unpublished: Option<mo::Report>,
}

/// A short local exception is distinct from a network refusal or a failed
/// media start. Both the direct and the private-pipe owner use this mapping.
pub fn worker_failure(report: mo::Report) -> Option<Failure> {
    match report {
        mo::Report::Ended(mo::End::RuntimeError) => Some(Failure::Runtime),
        mo::Report::Ended(mo::End::InvalidMedia) => Some(Failure::Invalid),
        _ => None,
    }
}

impl Driver {
    /// This is a read-only check. The owner still holds the packet.
    pub fn pending_invite_response(&self, text: &str) -> bool {
        !self.closed
            && !self.quiet
            && self.flight.is_none()
            && !self.awaiting_permit
            && text.starts_with("SIP/2.0 ")
            && a22x_ims_adapters::packet::response(text, &mut Vec::new())
                .is_ok_and(|r| self.call.pending_invite_response(&r))
    }

    pub fn new(
        owner: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
    ) -> Result<(Self, Vec<Output>), Error> {
        Self::new_with_sdp_version(owner, dialog, now_ns, config, 2)
    }

    /// The original offer always uses version 1. Answers to UPDATE and
    /// re-INVITE use the next version shared by this registration's calls.
    pub fn new_with_sdp_version(
        owner: Binding,
        dialog: u64,
        now_ns: u64,
        config: Config,
        version: u64,
    ) -> Result<(Self, Vec<Output>), Error> {
        if version < 2 {
            return Err(Error::InvalidArgs);
        }
        Self::start(owner, dialog, now_ns, config, version)
    }

    /// The peer holds this answered call. Read it after each step.
    pub fn peer_holds(&self) -> bool {
        self.call.peer_holds()
    }

    /// Preserve this ceiling on completion or transfer to a group.
    pub fn next_sdp_version(&self) -> u64 {
        self.sdp.sdp_ver
    }

    pub fn step(
        &mut self,
        owner: Binding,
        dialog: u64,
        now_ns: u64,
        event: Input<'_>,
    ) -> Result<Vec<Output>, Error> {
        if owner != self.owner
            || dialog != self.dialog
            || now_ns < self.now
            || self.done()
            || (self.retired && !matches!(event, Input::Complete { .. }))
        {
            return Err(Error::Stale);
        }
        self.advance(now_ns, event)
    }

    /// Absolute deadline of the BYE request currently being submitted. The
    /// delivery receipt still takes precedence over any timeout tick.
    pub fn pending_release_deadline_ns(&self) -> Option<u64> {
        (self.flight == Some(Kind::Release))
            .then(|| self.call.deadline_ns())
            .flatten()
    }

    /// Publish the last emitted report once to a co-located worker before
    /// the next step. The caller supplies the original registration epoch.
    /// A definitive local exception releases its registration after cleanup.
    /// A worker on a separate link needs the corresponding Failure observation.
    pub fn publish<S: Store>(
        &mut self,
        service: &mut Service<S>,
        epoch: u64,
        now: Clock,
        report: mo::Report,
        out: &mut Vec<Intent>,
    ) -> Result<(), Error> {
        if self.unpublished != Some(report)
            || self.closed
            || self.quiet
            || now.boot_ns < self.now
            || service.registration().owner() != self.owner
            || service.voice() != Some(self.dialog)
            || service.registration().epoch() != epoch
            || epoch == 0
        {
            return Err(Error::Stale);
        }
        self.unpublished = None;
        let Some(cause) = worker_failure(report) else {
            return voice::report(
                service,
                self.owner,
                self.dialog,
                voice::Report::Outgoing(report),
                out,
            );
        };
        if !self.done() {
            return Err(Error::WrongState);
        }
        service.failure(self.owner, now, epoch, Some(self.dialog), cause, out)
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.flight.is_some() || self.awaiting_permit || self.done() {
            None
        } else {
            self.call.deadline_ns()
        }
    }

    pub fn done(&self) -> bool {
        self.closed
            || (self.flight.is_none()
                && self.queue.is_empty()
                && (self.retired
                    || matches!(self.call.phase(), mo::Phase::Done | mo::Phase::Delegated)))
    }

    pub fn detached(&self) -> bool {
        !self.closed && self.call.phase() == mo::Phase::Detached
    }

    pub fn local_identity(&self) -> Option<&str> {
        (!self.done()).then_some(self.identity.as_str())
    }

    pub fn call_id(&self) -> Option<&str> {
        if self.retired {
            return None;
        }
        self.call.call_id()
    }

    /// The registration epoch has closed after local release. Keep ownership
    /// of an issued operation and the remaining local CP cleanup, without
    /// admitting a late packet or issuing any unsent dialog action.
    pub fn retire_detached(&mut self, owner: Binding, dialog: u64) -> Result<(), Error> {
        if owner != self.owner || dialog != self.dialog || !self.detached() {
            return Err(Error::Stale);
        }
        self.retired = true;
        self.quiet = true;
        self.unpublished = None;
        self.queue.retain(|action| {
            matches!(
                action,
                mo::Intent::CallList(mo::CallState::Clear)
                    | mo::Intent::StopMedia
                    | mo::Intent::DisableVoice
                    | mo::Intent::EndVoice
            )
        });
        Ok(())
    }

    pub fn pending(&self) -> Option<u64> {
        self.flight.map(|_| self.serial)
    }

    pub fn awaiting_permit(&self) -> bool {
        self.awaiting_permit
    }
}
