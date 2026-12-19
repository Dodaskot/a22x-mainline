//! Pure per-line IMS audio negotiation and control plans.
//!
//! The owner supplies a [Profile] and a [State] scoped to an immutable
//! [Binding]. [State::prepare] consumes a [Plan] and returns one [Intent].
//! Feed transport events to [State::observe] until [Update::Complete].
//! [State::interrupt] cancels a pending operation without resending it.
//! No file, device, timer or network access occurs inside the library.
#![forbid(unsafe_code)]

mod sdp;
pub use sdp::{audio_codec, sdp_endpoint, sdp_remote, AudioCodec};

pub const RTP: u16 = 1234;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    InvalidSdp,
    UnsupportedTransport,
    UnsupportedCodec,
    UnsupportedMode,
    InvalidProfile,
    InvalidPort,
    InvalidTimestamp,
    InvalidNumber,
    Stale,
    Busy,
    InvalidEvent,
}

pub use a22x_telephony::subscription::{Binding, Slot};
mod profile;
pub use profile::{
    channel_profile, negotiated, ChannelProfile, MediaParameters, Profile, Selection, Templates,
};

mod plan;
pub use plan::{
    activity, call_list, idle, ims_state, incoming_prepare, media_start, media_stop,
    outgoing_prepare, Command, Plan, Registration, Wait,
};

mod state;
pub use state::{Event, Intent, MediaState, Receipt, Report, State, Token, Update, Verdict};

impl std::fmt::Display for Error {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::InvalidSdp => "invalid SDP input",
            Self::UnsupportedTransport => "unsupported audio transport",
            Self::UnsupportedCodec => "unsupported audio codec",
            Self::UnsupportedMode => "unsupported AMR mode",
            Self::InvalidProfile => "invalid media profile",
            Self::InvalidPort => "invalid audio port",
            Self::InvalidTimestamp => "invalid registration timestamp",
            Self::InvalidNumber => "invalid call-list number",
            Self::Stale => "stale binding, token or clock",
            Self::Busy => "an operation is pending",
            Self::InvalidEvent => "unexpected control event",
        })
    }
}

impl std::error::Error for Error {}
