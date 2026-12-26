//! One set of queues shared by the process' poll and timeout paths.
use super::{err, idle, Actions, Notice, Port};
use a22x_ims_worker::{
    lifecycle::Output,
    link::{self, Reply},
    marker::Store,
    registration::{Action, Lease},
    service::{Intent, Service},
    wake::{Alarm, AlarmTimer, Outcome},
    wire::{Commands, Lines, MAX_LINE},
    Binding, Clock, Error,
};
use std::io::{self, Read, Write};

#[derive(Default)]
pub(super) struct Ready {
    pub commands: bool,
    pub events: bool,
    pub stop: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    Done,
    Again,
    Wait {
        stopping: bool,
        deadline: Option<u64>,
    },
}

pub(super) struct Reader<S: Store> {
    service: Service<S>,
    commands: Commands,
    frames: Lines,
    buffer: [u8; MAX_LINE],
    intents: Vec<Intent>,
}

impl<S: Store> Reader<S> {
    pub fn new(owner: Binding, clock: Clock, store: S, floor: u64) -> io::Result<Self> {
        Ok(Self {
            service: Service::after_ticket(owner, clock, store, floor)?,
            commands: Commands::new(),
            frames: Lines::default(),
            buffer: [0; MAX_LINE],
            intents: Vec::new(),
        })
    }

    pub fn receive(
        &mut self,
        now: Clock,
        ready: Ready,
        read_commands: impl FnOnce(&mut [u8; MAX_LINE]) -> io::Result<usize>,
        events: &mut impl Read,
        actions: &mut Actions<impl Write, impl Port>,
    ) -> io::Result<()> {
        if ready.stop {
            self.commands.close();
        } else {
            // A malformed batch becomes a single quit with no valid prefix.
            let _ = self
                .commands
                .poll(Ok(ready.commands), &mut self.buffer, read_commands);
        }
        let count = if ready.events {
            match events.read(&mut self.buffer) {
                // A stop can race the supervisor closing its event pipe
                // immediately after Ready. Let the queued Quit finish a
                // cold, idle worker. Never mask a truncated frame or a
                // missing receipt from an established or pending owner.
                Ok(0)
                    if ready.stop
                        && !self.frames.is_partial()
                        && !actions.held
                        && self.service.registration().epoch() == 0
                        && self.service.registration().pending().is_none() =>
                {
                    0
                }
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => n,
                // Keep both partial lines on a readiness race. Commands
                // and the mandatory timeout still get their normal turn.
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
                Err(e) => return Err(e),
            }
        } else {
            0
        };
        link::turn(
            &mut self.service,
            actions.owner,
            now,
            self.commands.take(),
            (&mut self.frames, &self.buffer[..count]),
            &mut self.intents,
            |reply| {
                let body = match reply {
                    Reply::Permit(id) => format!("permit {id}"),
                    Reply::Deny(id) => format!("deny {id}"),
                    Reply::Decline(epoch, code) => format!("decline {epoch} {code}"),
                    Reply::None => return Ok(()),
                };
                actions.status(&body).map_err(|_| Error::Aborted)
            },
        )
        .map_err(err)
    }

    pub fn advance(
        &mut self,
        now: Clock,
        actions: &mut Actions<impl Write, impl Port>,
        alarm: &mut Alarm<impl AlarmTimer>,
        output: &mut Output<'_, impl Write>,
    ) -> io::Result<Next> {
        let owner = actions.owner;
        if !output.open() {
            self.service
                .stop(owner, now, &mut self.intents)
                .map_err(err)?;
        }
        self.service
            .tick(owner, now, &mut self.intents)
            .map_err(err)?;
        let registration = self.service.registration();
        let stopping = registration.stopping();
        if stopping {
            // Close the wake owner before deregistration, including EOF
            // while a refresh still holds the timed lease.
            alarm.close(|| actions.release_observed(output))?;
        }
        // A saved grant must have its renewal alarm before the owner's
        // first subscription or CP confirmation, and before releasing the
        // held renewal lease. Equal deadlines do not rearm the timer.
        if let Some(deadline) = registration.alarm_ns() {
            actions.plan_alarm(alarm, Some(deadline), output)?;
        }
        for intent in self.intents.drain(..) {
            if let Intent::Registration(Action::Lease(lease)) = intent {
                if lease == Lease::Release {
                    actions.release_observed(output)?;
                } else if !stopping
                    && matches!(
                        actions.hold(lease)?,
                        Some(Outcome::Refused | Outcome::Unknown)
                    )
                {
                    idle(output, Notice::WakeLeaseUnavailable)?;
                }
                continue;
            }
            let reset = matches!(
                intent,
                Intent::ResetUssi {
                    withdraw: false,
                    ..
                }
            );
            link::dispatch(owner, intent, |legacy, text| {
                if legacy {
                    output.say(text);
                    Ok(())
                } else {
                    actions.write(text)
                }
            })?;
            if reset {
                actions.plan_alarm(alarm, None, output)?;
            }
        }
        if registration.stopped() {
            return Ok(Next::Done);
        }
        if !output.open() && !stopping {
            return Ok(Next::Again);
        }
        actions.plan_alarm(alarm, registration.alarm_ns(), output)?;
        // A zero timer value disarms timerfd. An already-due mandatory
        // deadline must instead wake the loop immediately.
        let deadline = self
            .service
            .deadline_ns()
            .map(|t| t.clamp(1, i64::MAX as u64));
        Ok(Next::Wait { stopping, deadline })
    }
}

#[cfg(test)]
pub(crate) mod tests;
