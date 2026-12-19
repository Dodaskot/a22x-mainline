//! D11 Cell Broadcast. All clocks, local witnesses and rows are supplied by the
//! owner. This library never opens a file or delivers a message.
#![forbid(unsafe_code)]

mod page;
pub use page::{cb_page_parse, cb_text, Alert, Page, Reassembler};

mod context;
pub use context::{cb_context, ActiveContext, CBContext, Conditions, Network, Observation};

mod policy;
pub use policy::{cb_select, CBOffer, Document, FileIdentity, FileStamp, MAX_DOCUMENT};

mod ring;
pub use ring::cb_head;

mod state;
pub use state::{
    Boundary, Change, ChannelSource, Check, Event, Intent, Notice, Reason, Receipt, Request,
    RingSource, State, Update, Verdict,
};
