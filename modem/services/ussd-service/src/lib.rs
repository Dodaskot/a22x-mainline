//! Single MM owner for CS USSD and SIM1 USSI. No bus, device, file,
//! thread, sleep, automatic fallback, retry or second transport writer.
#![forbid(unsafe_code)]
pub use a22x_ims_service as ims;
pub use a22x_n084_io as n084;
pub use a22x_ussd_core::{
    self as core, Action, Availability, Binding, Changed, Cleanup, Clock, Completion, Error, Event,
    Failure, Intent, Mode, Outcome, Phase, Properties, Reason, Request, Sec, Slot, Uncertain,
    Update, UssiCommand, UssiEvent, WAIT_NS,
};

mod ports;
mod registration;
mod sec;
mod state;

pub use ports::*;
pub use registration::*;
pub use sec::*;
pub use state::{Ownership, State};
pub type Service = State;

type Result<T> = std::result::Result<T, Error>;
