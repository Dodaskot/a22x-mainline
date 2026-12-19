//! The scheduler transfers an action, never a permission to write later.
//! Consume it in the same MM turn with a fresh card, network and owner check.
use super::{media, Error, Ports, Process, Result, Routes, ACTIVE_NS};
use crate::service::ims_live::{now, Check, Running, Turn};
use a22x_ims_runtime::service::dispatch::cp;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Line,
    Registration,
    Media,
}

fn need(intent: &cp::Intent) -> Need {
    use cp::Command::*;
    match (intent.command, intent.data.as_slice()) {
        (Registration, [0, 0, 0, 0, 6, 32 | 2])
        | (Network, [1, 0])
        | (Access, [1, 255, 4])
        | (Status, [1 | 2])
        | (Activity, [0])
        | (Timestamp, _) => Need::Line,
        (Registration, _) | (Access, _) => Need::Registration,
        _ => Need::Media,
    }
}

fn proof(need: Need, current: Process, granted: bool, installed: bool, usable: bool) -> bool {
    if !current.accepts(current.owner, current.worker) || current.worker == 0 {
        return false;
    }
    match need {
        Need::Line => true,
        Need::Registration => granted,
        Need::Media => granted && installed && usable && current.registered,
    }
}

impl Routes {
    pub(in crate::service::ims_live) fn sec(&mut self, event: &crate::transport::Event) {
        if !self.failed {
            self.control.sec(self.current, self.lane.as_ref(), event);
        }
    }

    pub(in crate::service::ims_live) fn submit_control(
        &mut self,
        turn: &mut Turn<'_>,
        ports: &mut Ports,
        running: Option<&Running>,
    ) -> Result<()> {
        if self.failed {
            return Err(Error::Aborted);
        }
        if !self.claims.idle() {
            self.claims.flush(turn.work.io()?)?;
        }
        let current = self.current;
        let lane = self.lane.as_ref();
        self.control.take(current, lane, |serial, intent| {
            let at = now()?;
            let p = current.ok_or(Error::Stale)?;
            let l = lane.ok_or(Error::Stale)?;
            let r = running.ok_or(Error::Stale)?;
            if p.owner != intent.binding
                || !p.accepts(l.owner, l.worker)
                || !r.current(p, turn.selection())
                || turn.work.ims_process()? != Some(p)
                || turn.scheduler.fault()
                || !turn.scheduler.journal().idle()
                || !turn.policy.permit_write(turn.bus, None)
            {
                return Err(Error::Stale);
            }
            let mut end = l
                .sampled_ns
                .and_then(|t| t.checked_add(ACTIVE_NS))
                .filter(|&t| at < t && at >= t - ACTIVE_NS)
                .ok_or(Error::Stale)?;
            let witness = l.witness.as_ref().ok_or(Error::Stale)?;
            let check = Check {
                policy: turn.policy,
                bus: turn.bus,
                source: turn.source,
                lines: turn.lines,
                prefs: r.selection.prefs,
            };
            let required = need(intent);
            let mut granted = false;
            let mut usable = false;
            if required != Need::Line {
                let grant = self.grant.ok_or(Error::Rejected)?;
                let owner = grant.scope.binding;
                let epoch = grant.scope.registration_epoch;
                let session = l.network(at).and_then(|n| n.session).ok_or(Error::Stale)?;
                if owner != p.owner
                    || grant.scope.worker_epoch != p.worker
                    || epoch == 0
                    || p.registration != Some(epoch)
                    || grant.until <= at
                {
                    return Err(Error::Stale);
                }
                granted = self
                    .wire
                    .with(|active| Ok(grant.current(active, session, at)))?
                    == Some(true);
                end = end.min(grant.until);
                ports.advance(at)?;
                usable = ports.usable(owner, epoch);
            }
            if !proof(
                required,
                p,
                granted,
                self.voice == media::Installation::Installed,
                usable,
            ) {
                return Err(Error::Rejected);
            }
            self.claims
                .submit(turn.work.io()?, p.worker, serial, intent, end, |io| {
                    witness.confirm(&check, io, p.owner)?;
                    if now()? >= end {
                        return Err(Error::Timeout);
                    }
                    Ok(())
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_ims_runtime::{Binding, Phase, Slot};

    #[test]
    fn registration_and_media_require_independent_proof() {
        for slot in Slot::ALL {
            for bits in 0..32 {
                let flag = |n: u8| (bits as u8) & (1 << n) != 0;
                let p = Process {
                    owner: Binding {
                        slot,
                        generation: 1,
                    },
                    worker: 7,
                    phase: Phase::Running,
                    ready: flag(0),
                    registered: flag(1),
                    registration: Some(3),
                };
                let accept = |n| proof(n, p, flag(2), flag(3), flag(4));
                assert_eq!(accept(Need::Line), flag(0));
                assert_eq!(accept(Need::Registration), flag(0) && flag(2));
                assert_eq!(accept(Need::Media), bits == 31);
            }
        }
    }

    #[test]
    fn no_profile_can_be_claimed_from_an_application_status() {
        use cp::Command::*;
        let mut i = cp::Intent {
            binding: Binding {
                slot: Slot::Two,
                generation: 2,
            },
            token: cp::Token {
                serial: 12,
                step: 0,
            },
            command: Registration,
            wait: cp::Wait::Verdict { quick: false },
            data: vec![0, 0, 0, 0, 6, 32],
        };
        assert!(need(&i) == Need::Line);
        i.data = vec![1, 3, 0, 0, 6, 0];
        assert!(need(&i) == Need::Registration);
        for op in [
            CallList, Codec, Rtcp, CallInfo, Dtmf, Media, Channel, Activity,
        ] {
            i.command = op;
            assert!(need(&i) == Need::Media);
        }
    }
}
