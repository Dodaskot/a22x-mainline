//! Selected private-bus fixture only. No worker, radio request or NM
//! activation can be authorized by these read-only observations.
use super::{ims_adapter, radio_adapter as radio, Backend, Binding, Error, Result, Work};
use a22x_ims_runtime::{Decision, Demand};
use a22x_radio_service::{Action, Authority, Observation, Slot};
use std::fs::File;

#[path = "enable.rs"]
mod enable;

pub(super) struct Adapters {
    radio: radio::Controller,
    epoch: u32,
}

impl Adapters {
    fn observation(&self) -> Authority {
        Authority {
            epoch: self.epoch,
            owns_name: true,
            authorized: true,
            // No mutation is admitted from this observer, even on an empty journal.
            journal_clear: false,
        }
    }

    pub(super) fn bind(&mut self, owner: Binding) -> Result<()> {
        self.radio.bind(self.observation(), owner)
    }

    fn passive(update: radio::Update) -> Result<()> {
        if !matches!(update.effects.action, Action::None)
            || update.effects.uncertain.is_some()
            || update.reply.is_some()
        {
            Err(Error::Aborted)
        } else {
            Ok(())
        }
    }

    pub(super) fn interrupt(&mut self, owner: Binding) -> Result<()> {
        Self::passive(self.radio.interrupt(owner)?)
    }
}

impl Work {
    pub(crate) fn enable_adapter_fixture(
        &mut self,
        core: &Backend,
        epoch: u32,
        markers: File,
    ) -> Result<()> {
        if self.lab.is_some() || self.incoming.is_none() {
            return Err(Error::WrongState);
        }
        self.io()?.ready()?;
        let mut lab = Adapters {
            radio: radio::Controller::open(markers, epoch)?,
            epoch,
        };
        for slot in Slot::ALL {
            let line = core.line(slot);
            if line.state.unlocked() {
                lab.bind(line.owner)?;
            }
        }
        self.lab = Some(lab);
        Ok(())
    }

    pub(crate) fn observe_adapters(&mut self, core: &Backend, radio_on: bool) -> Result<()> {
        let idle = self.profile_idle(core);
        let lab = self.lab.as_mut().ok_or(Error::WrongState)?;
        let clock = a22x_n084_io::clock()?;
        let observation = Observation {
            boot_ns: clock.boot_ns,
            monotonic_ns: clock.monotonic_ns,
            blocked: !radio_on,
            idle,
        };
        for slot in Slot::ALL {
            let line = core.line(slot);
            if !line.state.unlocked() {
                continue;
            }
            Adapters::passive(
                lab.radio
                    .sample(lab.observation(), line.owner, observation)?,
            )?;
            let demand = Demand {
                radio_blocked: !radio_on,
                sim_ready: line.state.unlocked(),
                ..Demand::default()
            };
            if self.ims.update(line.owner, demand)? != Decision::Disabled
                || self.ims.readiness(line.owner) != ims_adapter::Readiness::default()
            {
                return Err(Error::Aborted);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use a22x_telephony::subscription::{Line, LineState};
    use std::{fs, num::NonZeroU32, os::unix::fs::DirBuilderExt};

    #[test]
    fn observer_has_no_dispatch_rights_and_retires_each_line() {
        let path = std::env::temp_dir().join(format!(
            "a22x-observer-{}-{}",
            std::process::id(),
            a22x_n084_io::clock().unwrap().boot_ns
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let radio = radio::Controller::open(File::open(&path).unwrap(), 9).unwrap();
        let mut work = Work::new(None);
        work.lab = Some(Adapters { radio, epoch: 9 });
        let mut core = Backend::new(NonZeroU32::new(9).unwrap());
        for slot in Slot::ALL {
            let b = Binding {
                slot,
                generation: 1,
            };
            core.update_line(Line {
                owner: b,
                state: LineState::Home,
            })
            .unwrap();
            work.lab.as_mut().unwrap().bind(b).unwrap();
        }
        work.observe_adapters(&core, true).unwrap();
        let lab = work.lab.as_mut().unwrap();
        let clock = a22x_n084_io::clock().unwrap();
        let obs = Observation {
            boot_ns: clock.boot_ns,
            monotonic_ns: clock.monotonic_ns,
            idle: true,
            blocked: false,
        };
        let auth = lab.observation();
        for slot in Slot::ALL {
            let b = core.line(slot).owner;
            let sample = lab.radio.sample(auth, b, obs).unwrap();
            assert!(matches!(
                sample.visibility,
                radio::Visibility::Observed {
                    data_off: false,
                    ..
                }
            ));
            Adapters::passive(sample).unwrap();
            for method in [
                radio::Method::Enable(false),
                radio::Method::SetPowerState(1),
            ] {
                assert!(matches!(
                    lab.radio.prepare(auth, b, 42, obs, method),
                    Err(Error::WrongState)
                ));
            }
        }
        // Binding a successor alone does not publish an RF sample.
        for slot in Slot::ALL {
            let b = core.line(slot).owner;
            lab.interrupt(b).unwrap();
            assert!(lab.radio.sample(auth, b, obs).is_err());
            lab.bind(Binding { generation: 2, ..b }).unwrap();
            assert!(lab.radio.sample(auth, b, obs).is_err());
        }
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        fs::remove_dir(&path).unwrap();
    }
}
