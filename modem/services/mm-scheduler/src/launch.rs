//! Checked callback order for one existing MM owner. No environment reads,
//! bus access, timer threads, or automatic re-entry on startup failure.

use crate::{
    Claim, Clock, Config, Error, Exit, Scheduler, Shutdown, Start, Startup, CLAIM_ORDER,
    INITIAL_NS, RADIO_NS, SMS_NS,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Secondary {
    #[default]
    Absent,
    Card,
    V1,
    V2,
    Local,
    Settings,
    Automatic,
}

/// Already supplied by the owner at startup. The local profile itself never
/// enters this interface. The distinction between unset and empty matters.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options<'a> {
    pub read_only: Option<&'a str>,
    pub local: bool,
    pub local_selected: bool,
    pub reads: Option<&'a str>,
    pub automatic: bool,
    pub profile: bool,
    pub data: bool,
    pub per_sim: bool,
    pub cs_multi: bool,
    pub ims_multi: bool,
    pub radio_events: bool,
    pub native_source: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    /// The local constructor may reject its selection. That does not grant
    /// a fallback to an automatic line.
    candidate: Secondary,
    pub secondary: Secondary,
    pub config: Config,
    pub per_sim: bool,
    pub cs_multi: bool,
    pub ims_multi: bool,
    pub ignored_data: bool,
    pub ignored_per_sim: bool,
}

impl Options<'_> {
    pub fn resolve(self) -> Setup {
        use Secondary::*;
        let candidate = match self.read_only {
            Some("card") => Card,
            Some("v1") => V1,
            Some("v2") => V2,
            Some(_) => Absent,
            None if self.local && self.reads == Some("1") => Settings,
            None if self.local => Local,
            None if self.automatic && self.reads.unwrap_or_default().is_empty() => Automatic,
            _ => Absent,
        };
        let secondary = if matches!(candidate, Local | Settings) && !self.local_selected {
            Absent
        } else {
            candidate
        };
        let automatic = secondary == Automatic;
        Setup {
            candidate,
            secondary,
            config: Config {
                radio_events: self.radio_events,
                secondary: secondary != Absent,
                secondary_profile: automatic && self.profile,
                secondary_data: automatic && self.data,
                native_source: self.native_source,
            },
            per_sim: automatic && self.per_sim,
            cs_multi: self.cs_multi,
            ims_multi: self.ims_multi,
            ignored_data: self.data && !automatic,
            ignored_per_sim: self.per_sim && !automatic,
        }
    }
}

/// Initialization order of the existing adapters before requesting a name.
/// OwnerLoop denotes setting up the existing context, never a second loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Init {
    Select(Secondary),
    SecondaryData,
    IgnoreData,
    PerSim,
    IgnorePerSim,
    OwnerLoop,
    CallManagement(bool),
    ClearDialogs,
    Mms,
}

impl Setup {
    pub fn call_management(self) -> bool {
        self.cs_multi || self.ims_multi
    }

    pub fn initialization(self) -> impl Iterator<Item = Init> {
        use Init::*;
        [
            (self.candidate != Secondary::Absent).then_some(Select(self.candidate)),
            self.config.secondary_data.then_some(SecondaryData),
            self.ignored_data.then_some(IgnoreData),
            self.per_sim.then_some(PerSim),
            self.ignored_per_sim.then_some(IgnorePerSim),
            Some(OwnerLoop),
            Some(CallManagement(self.call_management())),
            Some(ClearDialogs),
            Some(Mms),
        ]
        .into_iter()
        .flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Root {
    ModemManager,
    CallAudio,
    Authority,
    ObjectManager,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Completion {
    Blocked(bool),
    /// A failed initial read is recoverable. It grants no Enable action.
    Wwan(Option<bool>),
    Reader {
        timer_armed: bool,
    },
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Claiming,
    Exported,
    Starting(Start),
    Running,
    Failed,
    Stopped,
}

/// Owns the sole Scheduler until all startup callbacks have completed.
/// An action is issued once, then its receipt must match the epoch and step.
/// Failed writes must enter the owner's journal before calling finish().
pub struct Launch {
    scheduler: Scheduler,
    phase: Phase,
    per_sim: bool,
    epoch: u32,
    blocked: bool,
    paired_off_ns: Option<u64>,
    wwan: Option<bool>,
    reader: bool,
}

impl Launch {
    pub fn begin(options: Options<'_>) -> (Self, [Claim; 3]) {
        let setup = options.resolve();
        (
            Self {
                scheduler: Scheduler::claiming(setup.config),
                per_sim: setup.per_sim,
                phase: Phase::Claiming,
                epoch: 0,
                blocked: false,
                paired_off_ns: None,
                wwan: None,
                reader: false,
            },
            CLAIM_ORDER,
        )
    }

    /// The bus callback is earlier than the name grant. Export only roots.
    /// On any export error call finish(StartupFailed) instead of name_acquired.
    pub fn acquired(&mut self, epoch: u32) -> Result<impl Iterator<Item = Root> + use<>, Error> {
        if self.phase != Phase::Claiming {
            return Err(Error::WrongState);
        }
        if epoch == 0 {
            return Err(Error::InvalidArgs);
        }
        self.epoch = epoch;
        self.phase = Phase::Exported;
        Ok([
            Some(Root::ModemManager),
            Some(Root::CallAudio),
            self.per_sim.then_some(Root::Authority),
            Some(Root::ObjectManager),
        ]
        .into_iter()
        .flatten())
    }

    pub fn name_acquired(&mut self, epoch: u32) -> Result<Start, Error> {
        if self.phase != Phase::Exported {
            return Err(Error::WrongState);
        }
        self.check_epoch(epoch)?;
        self.phase = Phase::Starting(Start::SampleBlock);
        Ok(Start::SampleBlock)
    }

    fn check_epoch(&self, epoch: u32) -> Result<(), Error> {
        if epoch == 0 || self.epoch != epoch {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn paired_off_ns(&self) -> Option<u64> {
        self.paired_off_ns
    }

    pub fn blocked(&self) -> bool {
        self.blocked
    }

    /// Treat a malformed acknowledgement or a time reversal as terminal.
    /// A late receipt for a different action cannot consume the live action.
    pub fn complete(
        &mut self,
        epoch: u32,
        action: Start,
        receipt: Completion,
        now: Clock,
    ) -> Result<Option<Start>, Error> {
        self.check_epoch(epoch)?;
        if self.phase != Phase::Starting(action) {
            return Err(Error::Stale);
        }
        self.phase = Phase::Failed;
        // A successfully constructed event reader also needs cleanup if
        // a clock check or a subsequent startup step fails.
        if matches!(
            (action, receipt),
            (Start::EventReader, Completion::Reader { .. })
        ) {
            self.reader = true;
        }
        let scheduler = &mut self.scheduler;
        now.check(scheduler.clock)?;
        scheduler.clock = now;
        let mono = now.monotonic_ns;
        match (action, receipt) {
            (Start::SampleBlock, Completion::Blocked(on)) => self.blocked = on,
            (Start::ReadWwan, Completion::Wwan(value)) => {
                self.wwan = value;
                if self.blocked && value == Some(false) {
                    self.paired_off_ns = Some(mono);
                }
            }
            (Start::GeneralTimer, Completion::Done) => {
                scheduler.start_owned(epoch, now, scheduler.config)?;
            }
            (Start::InitialTimer, Completion::Done) => scheduler.initial = Some(mono + INITIAL_NS),
            (Start::EventReader, Completion::Reader { timer_armed }) => {
                scheduler.radio = timer_armed.then_some(mono + RADIO_NS);
                scheduler.activity.radio_timer = timer_armed;
            }
            (Start::CallTimer, Completion::Done) => scheduler.radio = Some(mono + RADIO_NS),
            (Start::MessageTimer, Completion::Done) => scheduler.sms = mono + SMS_NS,
            (Start::SampleBlock | Start::ReadWwan | Start::EventReader, _) => {
                return Err(Error::Protocol)
            }
            (_, Completion::Done) => (),
            _ => return Err(Error::Protocol),
        }
        // Keep one canonical order, including the optional Enable action.
        let startup = Startup {
            epoch,
            config: scheduler.config,
        };
        let mut order = startup.order(self.wwan);
        order.find(|s| *s == action).ok_or(Error::Protocol)?;
        let next = order.next();
        self.phase = next.map_or(Phase::Running, Phase::Starting);
        Ok(next)
    }

    /// Consume the immediate poll on this very scheduler if the manager
    /// does not already perform it. The next step is the separate IMS poll.
    /// A failed initial pass terminates startup and cannot be re-entered.
    pub fn first_poll<'a>(
        &mut self,
        frame: crate::cycle::Frame<'a>,
        primary: &mut crate::cycle::Primary,
        callback: impl FnMut(
            &mut Scheduler,
            crate::Step,
            crate::cycle::View<'a>,
        ) -> Result<crate::cycle::Reply, crate::cycle::Fault>,
    ) -> Result<(crate::cycle::View<'a>, Start), Error> {
        self.check_epoch(frame.epoch)?;
        if self.phase != Phase::Starting(Start::Poll) {
            return Err(Error::WrongState);
        }
        self.phase = Phase::Failed;
        if frame.primary.slot != crate::Slot::One
            || frame.secondary.is_some_and(|b| b.slot != crate::Slot::Two)
        {
            return Err(Error::Stale);
        }
        self.scheduler.bind(frame.primary)?;
        if let Some(line) = frame.secondary {
            self.scheduler.bind(line)?;
        }
        let view = self.scheduler.dispatch_poll(frame, primary, callback)?;
        self.phase = Phase::Starting(Start::Poll);
        let next = self
            .complete(
                self.epoch,
                Start::Poll,
                Completion::Done,
                self.scheduler.clock,
            )?
            .ok_or(Error::Protocol)?;
        Ok((view, next))
    }

    pub fn running(&mut self, epoch: u32) -> Result<&mut Scheduler, Error> {
        self.check_epoch(epoch)?;
        if self.phase != Phase::Running {
            return Err(Error::WrongState);
        }
        self.scheduler.owned()?;
        Ok(&mut self.scheduler)
    }

    /// An owner loss before a grant is a conflict only on an open bus.
    /// CancelPrepare precedes quit. Other cleanup follows loop termination.
    pub fn finish(&mut self, exit: Exit) -> Option<Shutdown> {
        let had_name = !matches!(self.phase, Phase::Claiming | Phase::Exported);
        let failed = self.phase == Phase::Failed || self.scheduler.failed;
        self.phase = Phase::Stopped;
        let mut stop = self.scheduler.shutdown(exit)?;
        if failed || had_name && matches!(exit, Exit::NameLost { .. }) {
            stop.code = 1;
        }
        stop.stop_radio = self.reader;
        stop.request_quit |= failed;
        Some(stop)
    }
}
