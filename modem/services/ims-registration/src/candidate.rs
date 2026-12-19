//! An owner may correlate the public snapshot with its external resources.
//! References are arbitrary owner-local table indices. Only the owner can
//! resolve them. These APIs never receive the underlying material.
use super::*;
use std::num::{NonZeroU16, NonZeroU64};

/// The client's two local references and its description, in that order.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ClientRefs(pub [NonZeroU64; 3]);

/// The rest of the accepted local/peer association lives outside this crate.
/// Four independent context references travel together on a replacement.
/// No handler, media state or dialog table belongs to a candidate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EndpointRefs {
    pub client: ClientRefs,
    pub peer: [NonZeroU64; 2],
    pub peer_client_port: NonZeroU16,
    pub context: [NonZeroU64; 4],
}

/// The public profile supplies the client port, peer server port, server,
/// identity and routes. The path, consumed sequence and ten remaining owner
/// fields complete the state for a single validated registration.
pub struct RegistrationState<'a> {
    pub profile: ProfileView<'a>,
    pub path: Path,
    pub sequence: u32,
    pub refs: EndpointRefs,
}

/// A candidate inherits the current path, profile and context. Only the
/// proposed client changes. Its pre-offer sequence predates the new live leg.
#[derive(Clone, Copy)]
pub struct RefreshOffer {
    pub ticket: Ticket,
    pub epoch: u64,
    pub path: Path,
    pub previous_sequence: u32,
    pub sequence: u32,
    pub requested: u32,
    pub server_port: u16,
    pub client_port: u16,
    pub candidate: EndpointRefs,
}

/// Both calls are local. The owner returns an opaque reference to the
/// composed message. Dispatch and delivery remain separate explicit steps.
pub trait OfferPort {
    fn new_client(&mut self, ticket: Ticket, client_port: u16) -> Result<ClientRefs, Error>;
    fn compose(&mut self, offer: RefreshOffer, metadata: &str) -> Result<NonZeroU64, Error>;
}

impl Registration {
    /// Full borrowed offer before a replacement path has been created.
    /// Copy the profile, never the active dialog/media owner. A challenge
    /// advances the candidate to the consumed live sequence.
    pub fn refresh_candidate(
        &self,
        ticket: Ticket,
        session: Session,
        now_ns: u64,
    ) -> Result<RegistrationState<'_>, Error> {
        let client_port = self.refresh_client_port(ticket, now_ns)?;
        let x = self.exchange.as_ref().ok_or(Error::Stale)?;
        let offer = x.offer.ok_or(Error::WrongState)?;
        let mut candidate = self.registration_state(ticket.owner, offer.epoch, session, now_ns)?;
        candidate.profile.registration.port = client_port;
        candidate.sequence = if matches!(x.phase, Phase::Handoff { .. }) {
            offer.sequence
        } else {
            offer.previous_sequence
        };
        candidate.refs = offer.candidate;
        Ok(candidate)
    }

    /// Include the owner references only after the same checks as profile().
    pub fn registration_state(
        &self,
        owner: Binding,
        epoch: u64,
        session: Session,
        now_ns: u64,
    ) -> Result<RegistrationState<'_>, Error> {
        let profile = self.profile(owner, epoch, session, now_ns)?;
        let a = self.active.as_ref().ok_or(Error::WrongState)?;
        Ok(RegistrationState {
            profile,
            path: a.snapshot.path(),
            sequence: a.sequence,
            refs: a.refs.ok_or(Error::WrongState)?,
        })
    }

    /// After prepare, before the first submit. The same candidate is kept
    /// for the whole exchange. A cancelled or refused handoff never replaces
    /// the live references. A failed external owner must reconcile once.
    pub fn refresh_offer(
        &mut self,
        ticket: Ticket,
        now_ns: u64,
        port: &mut impl OfferPort,
    ) -> Result<(RefreshOffer, NonZeroU64), Error> {
        self.advance(ticket.owner, now_ns)?;
        let client_port = self.refresh_client_port(ticket, now_ns)?;
        let x = self.exchange.as_ref().ok_or(Error::WrongState)?;
        if !matches!(x.phase, Phase::Ready) || x.offer.is_some() {
            return Err(Error::InProgress);
        }
        let active = self.active.as_ref().ok_or(Error::WrongState)?;
        let refs = active.refs.ok_or(Error::WrongState)?;
        let Input::Begin { metadata, .. } = x.prepared.input(ticket.owner, now_ns)? else {
            return Err(Error::WrongState);
        };
        let mut build = || -> Result<_, Error> {
            let client = port.new_client(ticket, client_port)?;
            let offer = RefreshOffer {
                ticket,
                epoch: active.snapshot.epoch(),
                path: active.snapshot.path(),
                previous_sequence: x.previous_sequence,
                sequence: x.sequence,
                requested: x.requested,
                server_port: active.snapshot.policy().server,
                client_port,
                candidate: EndpointRefs { client, ..refs },
            };
            let handle = port.compose(offer, metadata)?;
            Ok((offer, handle))
        };
        match build() {
            Ok((offer, handle)) => {
                self.exchange.as_mut().ok_or(Error::Stale)?.offer = Some(offer);
                Ok((offer, handle))
            }
            Err(error) => {
                self.interrupt(ticket.owner)?;
                Err(error)
            }
        }
    }
}
