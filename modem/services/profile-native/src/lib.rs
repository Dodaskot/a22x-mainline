// SPDX-License-Identifier: MIT
//! Evidence and policy on borrowed input. No bus, device, timer or storage.
#![forbid(unsafe_code)]

use a22x_telephony::passive::projection;
use a22x_telephony::registration::Observer;
pub use a22x_telephony::registration::{
    BadRecord, CardKey, Domain, Registration, Snapshot, Status,
};

/// Independent evidence supplied by the single authority. No permission is
/// implied by a valid SIM record alone. All defaults are inactive.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Services {
    pub owns_line: bool,
    pub radio_on: bool,
    pub circuit_free: bool,
    pub ims_voice: bool,
    pub sms_free: bool,
    pub ussd_free: bool,
    pub data_selected: bool,
    pub data_connected: bool,
    pub data_allowed: bool,
}

/// Only pass a verified record after the MM owner has confirmed source
/// stability. The cross-checked run belongs to the current driver, and the
/// published card token must come from an independent slot observation.
pub struct Input<T> {
    pub monotonic_ns: u64,
    pub record: T,
    pub expected_run_ns: u64,
    pub confirmed: Option<CardKey>,
    pub services: Services,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Invalid(BadRecord),
    WrongRun,
    StaleCard,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation {
    pub card: CardKey,
    /// Never reuse across withdrawal and republication on the same MM owner.
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Readiness {
    pub circuit: bool,
    pub voice: bool,
    pub sms: bool,
    pub ussd: bool,
    /// Existing PS evidence for the selected data lane. Never authorizes a
    /// new bearer or a move to the other SIM.
    pub data: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub generation: Option<Generation>,
    pub status: Status,
    pub available: bool,
    pub registered: bool,
    pub roaming: Option<bool>,
    pub registration: u32,
    pub access_technologies: u32,
    pub modem_state: i32,
    pub unlock_required: u32,
    pub ready: Readiness,
    /// Prerequisite for resolving home network policy, never a request to
    /// send a command. May become Circuit only after uninterrupted grace.
    pub prerequisite: Registration,
    pub legacy_attach: bool,
}

impl View {
    fn new(
        sample: Snapshot,
        via: Registration,
        generation: Option<Generation>,
        s: Services,
    ) -> Self {
        let card = sample.key();
        let status = sample.status();
        let locked = matches!(
            status,
            Status::Pin | Status::Puk | Status::Blocked | Status::Locked
        );
        let available =
            generation.is_some() && status == Status::Ready && s.owns_line && s.radio_on;
        let current = |d: &Domain| d.registered() && d.event > card.card_event;
        let cs = sample.cs().filter(current);
        let ps = sample.ps().filter(current);
        let projection = projection(sample, via);
        let registered = available && (cs.is_some() || ps.is_some());
        // MM reports unknown on conflicting domains even when the underlying
        // modem reports a registration. Ignore any cached, unowned bearer.
        let registration = if registered {
            projection.registration
        } else {
            4
        };
        let roaming = match registration {
            1 => Some(false),
            5 => Some(true),
            _ => None,
        };
        let connected = available && s.data_selected && s.data_connected;
        let modem_state = if generation.is_none() {
            0
        } else if locked {
            2
        } else if !s.owns_line || !s.radio_on {
            3
        } else if connected {
            11
        } else if registered {
            8
        } else {
            6
        };
        let unlock_required = match status {
            Status::Ready => 1,
            Status::Pin => 2,
            Status::Puk => 4,
            _ => 0,
        };
        let prerequisite = if available && roaming.is_some() {
            via
        } else {
            Registration::Wait
        };
        let legacy_attach = match prerequisite {
            Registration::Wait => false,
            Registration::Circuit => cs.is_some_and(|c| matches!(c.act, 1..=3)),
            Registration::Packet => matches!((cs, ps), (Some(c), Some(p))
                if c.code == p.code && c.act == p.act && matches!(p.act, 1..=3)),
        };
        let circuit = available && cs.is_some() && s.circuit_free;
        let ready = Readiness {
            circuit,
            voice: circuit || (available && s.circuit_free && s.ims_voice),
            sms: available && s.sms_free,
            ussd: available && s.ussd_free,
            data: s.data_selected && s.data_allowed && prerequisite == Registration::Packet,
        };
        Self {
            generation,
            status,
            available,
            registered,
            roaming,
            registration,
            access_technologies: if registered {
                projection.access_technologies
            } else {
                0
            },
            modem_state,
            unlock_required,
            ready,
            prerequisite,
            legacy_attach,
        }
    }
}

#[derive(Default)]
pub struct Profile {
    observer: Observer,
    published: Option<CardKey>,
    serial: u64,
}

impl Profile {
    /// Withdraw pending operations on an owner change, bad evidence or suspend.
    /// The clock and same-run high water mark remain in force.
    pub fn interrupt(&mut self) {
        self.observer.interrupt();
        self.published = None;
    }

    pub fn current(&self, token: Generation) -> bool {
        self.published == Some(token.card) && self.serial == token.serial
    }

    pub fn observe(&mut self, input: Input<&[u8]>) -> Result<View, Error> {
        self.checked(input, Snapshot::parse)
    }

    /// Reuse the authority's parsed record without decoding it a second time.
    /// Run, card, freshness and withdrawal rules are identical to `observe`.
    pub fn observe_snapshot(&mut self, input: Input<Snapshot>) -> Result<View, Error> {
        self.checked(input, Ok)
    }

    fn checked<T>(
        &mut self,
        input: Input<T>,
        decode: impl FnOnce(T) -> Result<Snapshot, BadRecord>,
    ) -> Result<View, Error> {
        let result = self.advance(input, decode);
        if result.is_err() {
            self.interrupt();
        }
        result
    }

    fn advance<T>(
        &mut self,
        input: Input<T>,
        decode: impl FnOnce(T) -> Result<Snapshot, BadRecord>,
    ) -> Result<View, Error> {
        let sample = decode(input.record).map_err(Error::Invalid)?;
        let key = sample.key();
        if key.run_ns != input.expected_run_ns {
            return Err(Error::WrongRun);
        }
        let visible = matches!(
            sample.status(),
            Status::Ready | Status::Pin | Status::Puk | Status::Blocked | Status::Locked
        );
        if visible && input.confirmed != Some(key) {
            return Err(Error::StaleCard);
        }
        let mut via = self
            .observer
            .observe_snapshot(input.monotonic_ns, sample)
            .map_err(Error::Invalid)?;
        let generation = if visible && input.services.owns_line && input.services.radio_on {
            if self.published != Some(key) {
                self.serial = self.serial.checked_add(1).ok_or(Error::Exhausted)?;
                self.published = Some(key);
            }
            Some(Generation {
                card: key,
                serial: self.serial,
            })
        } else {
            self.interrupt();
            via = Registration::Wait;
            None
        };
        Ok(View::new(sample, via, generation, input.services))
    }
}
