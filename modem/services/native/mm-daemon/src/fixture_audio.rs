//! No process, control path or hardware endpoint exists in this private
//! datagram test. The actual CS state machine schedules and terminates tones.
use super::*;

#[derive(Default)]
pub(crate) struct Fixture {
    state: Option<(Binding, State)>,
    last: AudioSnapshot,
}

impl Fixture {
    pub fn local(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|(_, state)| state.local_audio_ready() && !state.uncertain())
    }

    pub fn busy(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|(_, state)| state.tone_on())
    }

    pub fn wait(&self) -> Option<Duration> {
        let (_, state) = self.state.as_ref()?;
        Some(Duration::from_nanos(
            state.deadline_ns()?.saturating_sub(now().ok()?),
        ))
    }

    fn drive(
        t: &mut Transport,
        owner: Binding,
        state: &mut State,
        mut update: Update,
    ) -> Result<Option<Reply>> {
        let mut reply = None;
        loop {
            if let Some(answer) = update.reply {
                if answer.binding != owner || reply.replace(answer).is_some() {
                    return Err(Error::Protocol);
                }
            }
            let Some(effect) = update.effect else {
                if let Some(error) = update.fault {
                    return Err(error);
                }
                return Ok(reply);
            };
            let ticket = effect.ticket;
            if ticket.binding() != owner {
                return Err(Error::Stale);
            }
            let outcome = match effect.command {
                Command::Dtmf { signal, .. } => {
                    Controller::tone(t, owner, effect.serial.ok_or(Error::Protocol)?, signal)?
                }
                Command::Start(_)
                | Command::PrepareReceive { .. }
                | Command::ActivateReceive(_)
                | Command::Stop { .. }
                | Command::Control(_)
                | Command::Ringback(_) => Outcome::Confirmed,
            };
            update = state.observe(
                owner,
                now()?,
                Event::Completed {
                    ticket,
                    outcome,
                    status: None,
                },
            )?;
        }
    }

    pub fn sync(&mut self, t: &mut Transport, b: &Backend, voice: &voice::Service) -> Result<()> {
        // The private datagram transport models circuit calls, and the calls
        // of a worker where the fixture has several of them on one SIM.
        let rows = media::roster(b, voice, voice.call_management(false))?;
        let desired = rows.owner;
        if let Some((owner, state)) = &mut self.state {
            if desired != Some(*owner) {
                let update = state.interrupt(*owner)?;
                Self::drive(t, *owner, state, update)?;
                if !state.released() {
                    return Err(Error::Aborted);
                }
                self.state = None;
                self.last = AudioSnapshot::default();
            }
        }
        let Some(owner) = desired else { return Ok(()) };
        let (_, state) = self.state.get_or_insert_with(|| (owner, State::new(owner)));
        if self.last != rows {
            let update = rows.apply(state, owner, now()?)?;
            if Self::drive(t, owner, state, update)?.is_some() {
                return Err(Error::Protocol);
            }
            self.last = rows;
        }
        let time = now()?;
        if state.deadline_ns().is_some_and(|deadline| time >= deadline) {
            let update = state.observe(owner, time, Event::Tick)?;
            Self::drive(t, owner, state, update)?;
        }
        Ok(())
    }

    pub fn tones(
        &mut self,
        t: &mut Transport,
        b: &Backend,
        voice: &mut voice::Service,
        intent: voice::Intent<'_>,
    ) -> Result<()> {
        let voice::Intent::Tone {
            binding: owner,
            serial,
            ..
        } = intent
        else {
            return Err(Error::Protocol);
        };
        let (_, state) = self
            .state
            .as_mut()
            .filter(|(o, _)| *o == owner)
            .ok_or(Error::Stale)?;
        let update = voice.send_tone(b, state, now()?, intent)?;
        let answer = Self::drive(t, owner, state, update)?.ok_or(Error::Protocol)?;
        if answer.serial != serial {
            return Err(Error::Protocol);
        }
        if !answer.accepted {
            return Err(Error::Rejected);
        }
        Ok(())
    }
}
