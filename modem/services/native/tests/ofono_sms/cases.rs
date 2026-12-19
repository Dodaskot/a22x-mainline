//! Both runners start immediately after registration and a single submission.
//! Each turn includes GetProperties and GetMessages before any idle callback.
#[derive(Clone, Copy, Debug)]
pub enum Action {
    Inspect,
    Return4,
    State(u32),
    Deleted,
    Idle,
}

use Action::*;

pub const CASES: &[(&str, &[Action])] = &[
    (
        "queued_sent",
        &[
            Inspect,
            Return4,
            Return4,
            Inspect,
            State(5),
            Inspect,
            Idle,
            Idle,
        ],
    ),
    (
        "queued_failed",
        &[Inspect, Return4, Inspect, State(0), State(5), Idle, Idle],
    ),
    (
        "late_zero",
        &[
            Inspect,
            Return4,
            State(4),
            State(5),
            State(0),
            Inspect,
            Idle,
            State(5),
            Idle,
        ],
    ),
    (
        "deleted_pending",
        &[Inspect, Return4, Deleted, State(5), Return4, Deleted, Idle],
    ),
    (
        "deleted_before_ack",
        &[Inspect, Deleted, Return4, State(5), Idle],
    ),
    (
        "deleted_sent",
        &[Inspect, Return4, State(5), Deleted, Idle, Deleted, Idle],
    ),
    (
        "deleted_failed",
        &[Inspect, Return4, State(0), Deleted, Idle, Deleted, Idle],
    ),
];

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Quiet,
    PropertyChanged(String),
    MessageRemoved,
}

#[derive(Debug)]
pub struct Observation {
    pub event: Event,
    pub properties: Option<String>,
    pub listing: Option<String>,
    pub sending: bool,
    pub inspections: usize,
}

impl Observation {
    pub fn tsv(&self, slot: u8, name: &str, step: usize, action: Action) -> String {
        assert_eq!(self.properties, self.listing);
        format!(
            "{slot}\t{name}\t{step}\t{action:?}\t{:?}\t{}\t{}\t{}\t{}",
            self.event,
            self.properties.as_deref().unwrap_or("-"),
            self.listing.as_deref().unwrap_or("-"),
            self.sending,
            self.inspections
        )
    }
}
