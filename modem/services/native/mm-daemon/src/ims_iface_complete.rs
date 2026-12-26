//! A configuration of a22x2 whose helper ended before the network had
//! announced an address. The helper has read back every change of its own
//! (exit 74), the one journal claim is settled, and nothing was written to
//! the modem. What is missing is local: the same admitted helper runs again
//! on the same link of the same card. It takes no reservation, so the other
//! line, data and calls do not wait for it, exactly as for a renewal.
//! The number of runs is bounded and the pause between them grows. Without
//! an address the kernel goes on asking for one by itself; when it shows,
//! the next run does not wait for the end of a pause.
use super::*;

const PAUSE_NS: u64 = 20_000_000_000;
const MAX_PAUSE_NS: u64 = 300_000_000_000;
/// Between the end of the previous run and one for an address just seen.
const GAP_NS: u64 = 1_000_000_000;
/// Runs which start without an address, and runs which start with one.
const LIMIT: u32 = 6;

pub(super) struct Completion<P> {
    generation: Generation,
    link: Link,
    image: P,
    /// The next run without an address, and the earliest one with it.
    due: u64,
    not_before: u64,
    blind: u32,
    addressed: u32,
    /// No address ever came. The session is closed before anything else.
    close: bool,
    /// The state of the interface is not known: no run until it is closed.
    doubt: bool,
}

impl<P> Completion<P> {
    pub(super) fn new(generation: Generation, link: Link, image: P, now: u64) -> Self {
        Self {
            close: link.session().is_none(),
            doubt: false,
            generation,
            link,
            image,
            due: now.saturating_add(PAUSE_NS),
            not_before: now.saturating_add(GAP_NS),
            blind: 0,
            addressed: 0,
        }
    }

    pub(super) fn runs(&self) -> (u32, u32) {
        (self.blind, self.addressed)
    }

    pub(super) fn doubt(&mut self, now: u64) {
        (self.doubt, self.due) = (true, now);
    }

    fn started(&mut self, now: u64, address: bool) {
        let earlier = self.blind + self.addressed;
        let pause = (PAUSE_NS << earlier.min(8)).min(MAX_PAUSE_NS);
        self.due = now.saturating_add(pause);
        if address {
            self.addressed += 1;
            self.not_before = self.due;
        } else {
            self.blind += 1;
        }
    }
}

impl<C: Job, P> State<C, P> {
    /// The line is withdrawn or its interface has changed. A later owner
    /// may configure it in the ordinary way, with a new journal claim.
    pub(super) fn drop_completion(&mut self) {
        if self.completion.take().is_some() {
            if let Some(lane) = self.lane.as_mut() {
                lane.used[offset(Action::Configure)] = false;
            }
        }
    }

    /// The close command is out. Should the modem not report the end, the
    /// runs below go on as for any other missing address.
    pub(super) fn close_sent(&mut self) {
        let now = self.renew_now;
        if let Some(job) = self.completion.as_mut() {
            job.close = false;
            if job.doubt {
                // Nothing else can be done with it: ask again later.
                job.due = now.saturating_add(PAUSE_NS);
            }
        }
    }

    /// Start the next run when it is due. Only `renew` calls this, while no
    /// helper runs.
    pub(super) fn complete<L: Launch<Process = C, Program = P>>(
        &mut self,
        now: u64,
        current: Option<&Observation>,
        launch: &L,
    ) -> Renew {
        let recheck = now.saturating_add(RECHECK_NS);
        let Some(job) = self.completion.as_mut() else {
            return Renew::Idle;
        };
        if self.fault {
            return Renew::Idle;
        }
        let Some(obs) = current else {
            self.renew_wake = Some(recheck);
            return Renew::Waiting;
        };
        // A closed session is not configured any more. Opening it again is
        // a command to the modem and has its own rules.
        if obs.generation != job.generation || obs.closed.is_some() {
            self.completion = None;
            return Renew::Ended;
        }
        let Some(link) = obs.link.as_ref() else {
            self.renew_wake = Some(recheck);
            return Renew::Waiting;
        };
        if !link.same_owner(&job.link) {
            self.drop_completion();
            return Renew::Ended;
        }
        let address = link.session().is_some();
        let eligible = obs.sim_ready && obs.ps_act == 33 && matches!(obs.ps, 2 | 6);
        let bound = self
            .lane
            .as_ref()
            .is_some_and(|l| l.binding == obs.binding && !l.interrupted);
        if job.doubt && now < job.due {
            self.renew_wake = Some(job.due);
            return Renew::Idle;
        }
        job.close &= !address;
        if (job.close || job.doubt) && eligible && bound && self.pending.is_none() {
            self.renew_wake = Some(recheck);
            return Renew::Dead;
        }
        if job.doubt {
            self.renew_wake = Some(recheck);
            return Renew::Waiting;
        }
        let at = match address {
            true if job.addressed < LIMIT => job.not_before,
            true => {
                // The address is there and the routes still cannot be set.
                job.doubt(now);
                if let Some(lane) = self.lane.as_mut() {
                    lane.dead = true;
                }
                self.renew_wake = Some(recheck);
                return Renew::Retry;
            }
            false if job.blind < LIMIT => job.due,
            // From here on only an address starts another run.
            false => return Renew::Idle,
        };
        if now < at {
            self.renew_wake = Some(at);
            return Renew::Idle;
        }
        if !eligible || !bound || self.pending.is_some() || self.process.is_some() {
            self.renew_wake = Some(recheck);
            return Renew::Waiting;
        }
        job.started(now, address);
        match launch.submit(&job.image) {
            Ok(child) => {
                self.refresh = Some(Refresh {
                    child,
                    before: obs.clone(),
                    expires: now.saturating_add(LIMIT_NS),
                    cancelled: false,
                    completes: true,
                });
                self.renew_wake = Some(now.saturating_add(POLL_NS));
                Renew::Started
            }
            // The pinned image has changed: never run another one.
            Err(Error::Stale) => {
                self.completion = None;
                Renew::Stopped
            }
            Err(_) => Renew::Retry,
        }
    }

    /// Collect a run of `complete`.
    pub(super) fn completed(&mut self, now: u64, current: Option<&Observation>) -> Renew {
        let Some(run) = self.refresh.as_mut() else {
            return Renew::Idle;
        };
        let poll_at = now.saturating_add(POLL_NS);
        let same = current.is_none_or(|c| {
            c.generation == run.before.generation
                && c.closed.is_none()
                && c.link
                    .as_ref()
                    .zip(run.before.link.as_ref())
                    .is_none_or(|(now, old)| now.same_owner(old))
        });
        let polled = if same && now < run.expires {
            run.child.poll()
        } else {
            Err(Error::Stale)
        };
        let exit = match polled {
            Ok(None) => {
                self.renew_wake = Some(poll_at.min(run.expires));
                return Renew::Waiting;
            }
            Ok(Some(exit)) => exit,
            Err(_) => {
                // Reaped before anything else starts. All its requests were
                // synchronous and local, and a next run reads them first.
                run.child.cancel();
                run.cancelled = true;
                self.renew_wake = Some(poll_at);
                return Renew::Waiting;
            }
        };
        self.refresh = None;
        self.last_exit = Some(exit);
        let Some(job) = self.completion.as_mut() else {
            return Renew::Idle;
        };
        job.not_before = job.not_before.max(now.saturating_add(GAP_NS));
        match exit.outcome() {
            // Exit 0 is the proof of the address and all routes. It is worth
            // something only for a session seen now, on this very link.
            Outcome::Confirmed => {
                let seen = current.filter(|c| {
                    c.link
                        .as_ref()
                        .is_some_and(|l| l.session().is_some() && l.same_owner(&job.link))
                });
                let lane = self
                    .lane
                    .as_mut()
                    .filter(|l| seen.is_some_and(|c| l.binding == c.binding));
                let (Some(obs), Some(lane)) = (seen, lane) else {
                    self.renew_wake = Some(job.not_before);
                    return Renew::Retry;
                };
                let (Some(link), Some(job)) = (obs.link.clone(), self.completion.take()) else {
                    return Renew::Idle;
                };
                lane.approved = Some(link.clone());
                lane.dead = false;
                self.doubted = false;
                self.renewal = Some(Renewal {
                    binding: obs.binding,
                    generation: obs.generation,
                    link,
                    image: job.image,
                    due: now.saturating_add(RENEW_NS),
                    not_before: now,
                    stopped: false,
                    verified: true,
                    seen: false,
                });
                self.renew_wake = Some(now.saturating_add(RENEW_NS));
                Renew::Completed
            }
            Outcome::Rejected => {
                self.renew_wake = Some(job.not_before);
                Renew::Retry
            }
            Outcome::Unknown => {
                job.doubt(now);
                if let Some(lane) = self.lane.as_mut() {
                    lane.dead = true;
                }
                self.renew_wake = Some(now.saturating_add(POLL_NS));
                Renew::Retry
            }
        }
    }
}
