//! Shared synchronous IMS dispatcher ports for two independent bindings.
#![forbid(unsafe_code)]
pub use a22x_ims_dispatch as dispatch;
use dispatch::{adapters::sip, cp, ussi};
pub use dispatch::{Binding, Error, Key, Outcome, Source};
use std::sync::Arc;
#[derive(Clone, Copy)]
pub struct Context<'a> {
    pub binding: Binding,
    pub epoch: u64,
    pub dialog: u64,
    pub now_ns: u64,
    pub registration: ussi::Registration<'a>,
    pub ps: u16,
    pub policy: sip::VoicePolicy,
    pub profile: &'a Arc<cp::Profile>,
    pub sdp_id: u64,
    pub sdp_ver: u64,
}
pub trait Entropy {
    fn fill(&mut self, binding: Binding, dest: &mut [u8]) -> Result<(), Error>;
}
pub trait Outgoing {
    fn outgoing(
        &mut self,
        context: Context<'_>,
        number: &str,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<dispatch::mo::Config, Error>;
    /// Another call inside the group that already owns context.dialog.
    fn second(
        &mut self,
        _context: Context<'_>,
        _number: &str,
        _entropy: &mut dyn Entropy,
    ) -> Result<dispatch::mo::Config, Error> {
        Err(Error::Unsupported)
    }
    /// Entropy for the dialogs of a queued group. None keeps groups off.
    fn fresh(&self) -> Option<fn() -> u64> {
        None
    }
}
pub trait Incoming {
    fn incoming(
        &mut self,
        context: Context<'_>,
        invite: String,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<dispatch::mt::Config, Error>;
}

/// Live projection of already accepted registration metadata. No subscriber
/// credentials, full REGISTER message or transport handles belong here.
#[derive(Clone, Copy)]
pub struct ProfileView<'a> {
    pub binding: Binding,
    pub epoch: u64,
    pub registration: ussi::Registration<'a>,
    pub ps: u16,
    pub policy: sip::VoicePolicy,
    pub until_ns: u64,
    pub home: &'a str,
}

pub use dispatch::client::{Network, Session, Slot};
pub use dispatch::ussi::wire::Mode;

mod ports;
mod profile;
pub use ports::Ports;

/// Last observation from the current service owner. Set registered only
/// after confirmation, and clear the whole epoch on loss or withdrawal.
#[derive(Clone, Copy, Default)]
pub struct Availability {
    pub network: Network,
    pub registered: bool,
    pub cs_return_until_ns: Option<u64>,
}

/// Exactly one terminal disposition per dispatch key. The owner journals an
/// attempt before execution. An ambiguous send must return Unknown.
pub trait Inline {
    fn submit(
        &mut self,
        key: Key,
        epoch: u64,
        source: Source,
        answer: bool,
        packet: &str,
    ) -> Outcome;
}

impl Entropy for () {
    fn fill(&mut self, _: Binding, _: &mut [u8]) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}
impl<F: FnMut(Binding, &mut [u8]) -> Result<(), Error>> Entropy for F {
    fn fill(&mut self, binding: Binding, dest: &mut [u8]) -> Result<(), Error> {
        self(binding, dest)
    }
}
impl Inline for () {
    fn submit(&mut self, _: Key, _: u64, _: Source, _: bool, _: &str) -> Outcome {
        Outcome::Rejected
    }
}
impl<F: FnMut(Key, u64, Source, bool, &str) -> Outcome> Inline for F {
    fn submit(
        &mut self,
        key: Key,
        epoch: u64,
        source: Source,
        answer: bool,
        packet: &str,
    ) -> Outcome {
        self(key, epoch, source, answer, packet)
    }
}
impl Outgoing for () {
    fn outgoing(
        &mut self,
        _: Context<'_>,
        _: &str,
        _: bool,
        _: &mut dyn Entropy,
    ) -> Result<dispatch::mo::Config, Error> {
        Err(Error::Unsupported)
    }
}
impl Incoming for () {
    fn incoming(
        &mut self,
        _: Context<'_>,
        _: String,
        _: bool,
        _: &mut dyn Entropy,
    ) -> Result<dispatch::mt::Config, Error> {
        Err(Error::Unsupported)
    }
}

pub mod inbound;
