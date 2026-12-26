//! One MM owner, two initially empty lanes. Keep the same ports across card
//! changes so dialog and delivery watermarks survive a registration close.
//!
//! The constructor needs only owner callbacks and an immutable public dial
//! plan. No card, registration, CP profile or endpoint exists at startup.
//!
//! ```
//! use a22x_ims_live_ports as live;
//! use a22x_ims_runtime as rt;
//!
//! fn start<'a, E: live::Entropy, I: live::Inline>(
//!     entropy: E, inline: I, branch: fn() -> u64, now_ns: u64,
//! ) -> Result<live::LivePorts<'a, E, I>, live::Error> {
//!     // Use an empty plan if the public numbering tables are unavailable.
//!     let mut ports = live::new(entropy, inline, Default::default(),
//!                               live::normalize_national, branch);
//!     ports.advance(now_ns)?;
//!     fn accept_runtime_ports(_: &mut impl rt::Ports) {}
//!     accept_runtime_ports(&mut ports);
//!     Ok(ports)
//! }
//!
//! fn accepted<E: live::Entropy, I: live::Inline>(
//!     ports: &mut live::LivePorts<'_, E, I>, registration: &live::Registration,
//!     owner: live::Binding, epoch: u64, now_ns: u64,
//!     observed: live::Availability, policy: &[(&str, &str)],
//! ) -> Result<(), live::Error> {
//!     live::grant(ports, registration, owner, epoch, now_ns, observed, policy)
//! }
//! ```
//!
//! Before each runtime turn advance the clock and update availability. Set
//! registered only on CP confirmation. Supply voice templates with set_voice,
//! route every SDP version output through observe, and close after group
//! cleanup. Unknown inline delivery needs the exact terminal receipt both in
//! the owner's journal and in reconcile, even after closing the registration.

#![forbid(unsafe_code)]

use a22x_ims_incoming::State;
pub use a22x_ims_media::{self as media, Group, Local};
pub use a22x_ims_outgoing::{AccessReplies, AccessReply, AccessRequest, AccessSource};
use a22x_ims_outgoing::{Calls, LiveAccess};
use a22x_ims_ports::Ports;
pub use a22x_ims_ports::{
    dispatch, Availability, Binding, Entropy, Error, Inline, Key, Network, Outcome, ProfileView,
    Session, Slot, Source,
};
pub use a22x_ims_registration::Registration;
pub use ims_dialplan::{normalize_national, DialPlan};
use std::sync::Arc;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::{linux, LinuxEntropy};

pub type Formatter = fn(&str, &str) -> Option<String>;

/// The dispatch trait implemented by this composition is also runtime::Ports.
/// The borrow is only needed for a group's CP profile and media owner.
pub type LivePorts<'a, E, I> = Ports<E, I, Calls<Formatter, LiveAccess>, State, Group<'a>>;

/// Create both voice adapters without assigning a binding to either slot.
/// The owner supplies a fresh branch on demand, and a synchronous inline
/// handoff returning Confirmed, Rejected or Unknown. A queue admission is
/// insufficient evidence of delivery. No callback runs in the constructor.
pub fn new<'a, E: Entropy, I: Inline>(
    entropy: E,
    inline: I,
    plan: Arc<DialPlan>,
    format: Formatter,
    fresh_branch: fn() -> u64,
) -> LivePorts<'a, E, I> {
    let outgoing = std::array::from_fn(|_| {
        Calls::new(Arc::clone(&plan), format, fresh_branch).with_access(LiveAccess::default())
    });
    let incoming = std::array::from_fn(|_| State::new());
    Ports::with_calls(entropy, inline, outgoing, incoming).with_groups()
}

/// Install the owner's current public XML table before the initial grant.
/// Use an empty table if it was withdrawn. The registration supplies each
/// exact HOME independently, without a subscriber prefix or serving PLMN.
pub fn install_plan<E: Entropy, I: Inline>(ports: &mut LivePorts<'_, E, I>, plan: Arc<DialPlan>) {
    for slot in Slot::ALL {
        ports.outgoing_mut(slot).install_plan(Arc::clone(&plan));
    }
}

/// Borrow the accepted registration for precisely the observed bearer.
/// Keep the requested binding and epoch explicit to reject late notifications.
pub fn checked_view(
    registration: &Registration,
    binding: Binding,
    epoch: u64,
    now_ns: u64,
    observed: Availability,
) -> Result<ProfileView<'_>, Error> {
    let session = observed.network.session.ok_or(Error::Stale)?;
    registration.profile(binding, epoch, session, now_ns)
}

/// Publish the accepted initial path. Registration owns its metadata.
/// The snapshot is copied only by the existing two-slot dispatcher ports.
pub fn grant<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    registration: &Registration,
    binding: Binding,
    epoch: u64,
    now_ns: u64,
    observed: Availability,
    policy_rows: &[(&str, &str)],
) -> Result<(), Error> {
    let view = checked_view(registration, binding, epoch, now_ns, observed)?;
    ports.grant(view, now_ns, observed, policy_rows)?;
    ports.outgoing_mut(binding.slot).accepted(view, now_ns);
    Ok(())
}

/// Replace the path within the same epoch. A refused refresh preserves the
/// previous path, SDP cursor, voice profile and any uncertain delivery.
pub fn refresh<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    registration: &Registration,
    binding: Binding,
    epoch: u64,
    now_ns: u64,
    observed: Availability,
) -> Result<(), Error> {
    let view = checked_view(registration, binding, epoch, now_ns, observed)?;
    ports.refresh(view, now_ns, observed)?;
    ports.outgoing_mut(binding.slot).revoke_access(Some(now_ns));
    Ok(())
}

/// A new availability observation invalidates a prior turn's access offer,
/// even if both observations happen to use the same clock tick.
pub fn availability<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    binding: Binding,
    epoch: u64,
    now_ns: u64,
    observed: Availability,
) -> Result<(), Error> {
    let prior = ports.usable(binding, epoch);
    ports.availability(binding, epoch, now_ns, observed)?;
    let gap = !prior || !ports.usable(binding, epoch);
    ports
        .outgoing_mut(binding.slot)
        .revoke_access(gap.then_some(now_ns));
    Ok(())
}

/// Roll back no cursors. A stale close must not revoke a replacement SIM.
pub fn close<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    binding: Binding,
    epoch: u64,
) -> Result<(), Error> {
    ports.close(binding, epoch)?;
    ports.outgoing_mut(binding.slot).released(binding, epoch);
    Ok(())
}

/// The owner has closed the registration of a client that ended for good. The
/// next client of the same card starts its own count of calls.
pub fn next_client<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    binding: Binding,
) -> Result<(), Error> {
    ports.next_client(binding)?;
    ports.outgoing_mut(binding.slot).next_client(binding);
    Ok(())
}

/// Offer a completed, authorized snapshot for this outbound call only.
/// The owner supplies None on loss of its source. Without an offer a call
/// can proceed normally, with no P-Access-Network-Info header.
pub fn offer_access<E: Entropy, I: Inline>(
    ports: &mut LivePorts<'_, E, I>,
    request: AccessRequest,
    source: Option<AccessSource>,
) -> Result<(), Error> {
    let b = request.binding;
    if source.is_some() {
        if !ports.usable(b, request.epoch) {
            return Err(Error::Stale);
        }
        ports.advance(request.now_ns)?;
        if !ports.usable(b, request.epoch) {
            ports
                .outgoing_mut(b.slot)
                .revoke_access(Some(request.now_ns));
            return Err(Error::Stale);
        }
    }
    ports.outgoing_mut(b.slot).offer_access(request, source)
}
