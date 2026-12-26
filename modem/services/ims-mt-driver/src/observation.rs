//! Optional single-dialog diagnostics. The owner samples clocks and supplies
//! any receive timestamps. None of these observations can affect signaling.
use super::{incoming, sip, Wait};
pub use a22x_ims_adapters::incoming_sdp::observation::*;
use a22x_ims_adapters::worker::Clock;
use std::fmt;

/// The protocol uses BOOTTIME including suspend. Preserve a clock failure.
pub fn elapsed<E>(read: impl FnOnce() -> Result<Clock, E>) -> Result<f64, E> {
    read().map(|c| c.boot_ns as f64 / 1_000_000_000.0)
}

/// Diagnostic clock failures only remove the corresponding duration.
pub fn mt_clock<E>(read: impl FnOnce() -> Result<Clock, E>) -> Option<u64> {
    read().ok().map(|c| c.boot_ns)
}

#[derive(Default, Clone, Copy)]
pub struct Sample {
    pub boot_ns: Option<u64>,
    pub mono_ns: Option<u64>,
    pub wall_seconds: Option<f64>,
    pub timing: Option<Timing>,
}

impl Sample {
    pub fn from_clock<E>(
        reading: Result<Clock, E>,
        wall_seconds: Option<f64>,
        timing: Option<Timing>,
    ) -> Self {
        let mono_ns = reading.as_ref().ok().map(|c| c.mono_ns);
        Self {
            boot_ns: mt_clock(|| reading),
            mono_ns,
            wall_seconds,
            timing,
        }
    }

    pub(super) fn boot(now: u64) -> Self {
        Self {
            boot_ns: Some(now),
            ..Self::default()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancellation {
    relation: &'static str,
    sip: Cause,
    q850: Cause,
    elapsed_ms: Option<i64>,
}

impl fmt::Display for Cancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "MT CANCEL relation {} sip {} q850 {} elapsed_ms ",
            self.relation, self.sip, self.q850
        )?;
        match self.elapsed_ms {
            Some(ms) => write!(f, "{ms}"),
            None => f.write_str("unknown"),
        }
    }
}

#[derive(Default, Debug)]
pub struct Observations {
    pub cancellation: Option<Cancellation>,
    pub timing: Option<MtTiming>,
    pub offer: Option<Offer>,
}

impl Observations {
    /// Deliver only the bounded summaries in dialog order. An unavailable
    /// diagnostic sink cannot block teardown or repeat a previous record.
    pub fn publish<E>(self, mut record: impl FnMut(&dyn fmt::Display) -> Result<(), E>) {
        if let Some(cancel) = self.cancellation {
            let _ = record(&cancel);
        }
        if let Some(timing) = self.timing {
            let _ = record(&timing);
        }
        if let Some(offer) = self.offer {
            let _ = record(&offer);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Reply {
    Trying,
    Ring,
    Answer,
    Cancel,
    Other,
}

impl Reply {
    pub(super) fn from_response(text: &str) -> Self {
        match sip::status(text) {
            100 => Self::Trying,
            180 => Self::Ring,
            200 if sip::header(text, "CSeq").ends_with(" INVITE") => Self::Answer,
            200 if sip::header(text, "CSeq").ends_with("CANCEL") => Self::Cancel,
            _ => Self::Other,
        }
    }
}

#[derive(Default)]
pub(super) struct Timeline {
    offer: Sample,
    pub now: Sample,
    st: Milestones,
    tried: bool,
    rang: bool,
    pending: Option<(Cancellation, Option<Sample>)>,
    cancelled: Option<Sample>,
    result: Observations,
}

impl Timeline {
    pub fn new(offer: Sample) -> Self {
        Self {
            offer,
            now: offer,
            ..Self::default()
        }
    }

    pub fn preparing(&mut self) {
        self.st.prepare_boot = self.now.boot_ns;
    }

    pub fn confirmed(&mut self, wait: Wait) {
        let boot = self.now.boot_ns;
        match wait {
            Wait::Preparation => self.st.prepared_boot = boot,
            Wait::Packet(Reply::Trying) => {
                self.tried = true;
                self.st.trying_boot = boot;
            }
            Wait::Packet(Reply::Ring) if !self.rang => {
                self.rang = true;
                self.st.ring_boot = boot;
            }
            Wait::Packet(Reply::Cancel) => {
                if let Some((info, sample)) = self.pending.take() {
                    self.result.cancellation = Some(info);
                    self.cancelled = sample;
                }
            }
            _ => {}
        }
    }

    pub fn matched(&mut self, invite: &str, packet: &str, talking: bool) {
        let (sip, q850) = cancel_codes(packet);
        let ms = |ns: u64| (ns / 1_000_000) as i64;
        let elapsed_ms = self
            .now
            .mono_ns
            .zip(self.offer.mono_ns)
            .map(|(now, start)| ms(now) - ms(start));
        let info = Cancellation {
            relation: cancel_relation(invite, packet),
            sip,
            q850,
            elapsed_ms,
        };
        // A late CANCEL is acknowledged but cannot terminate the active call.
        self.pending = Some((info, (!talking).then_some(self.now)));
    }

    pub fn published(&mut self, report: &incoming::Report) {
        match report {
            incoming::Report::Incoming(_) => self.st.notified_boot = self.now.boot_ns,
            incoming::Report::Ended(incoming::End::Remote) => {
                if let Some(cancel) = self.cancelled {
                    self.st.cancel_arrival = arrival(cancel.timing);
                    self.result.timing = Some(report_mt_timing(
                        self.offer.timing,
                        cancel.timing,
                        self.offer.boot_ns,
                        cancel.boot_ns,
                        self.st.ring_boot,
                        self.st.notified_boot,
                    ));
                }
            }
            _ => {}
        }
    }

    pub fn finish(self, invite: &str, flags: (bool, bool)) -> Observations {
        let mut result = self.result;
        if self.tried {
            result.offer = Some(report_offer(
                invite,
                self.offer.timing,
                self.offer.wall_seconds,
                self.offer.boot_ns,
                &self.st,
                flags.0,
                flags.1,
            ));
        }
        result
    }
}
