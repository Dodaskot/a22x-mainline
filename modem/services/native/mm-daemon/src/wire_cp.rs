//! Typed handset control operations. The modem receives only the closed
//! set of plans produced by the IMS call controller for this subscription.
#[cfg(all(feature = "service", not(feature = "guest")))]
use super::{clock, Attempt, Delivery, Node, Wire};
use super::{Command, Error, Result};
use a22x_ims_runtime::service::dispatch::cp;

fn sized<const N: usize>(data: &[u8]) -> Result<&[u8; N]> {
    data.try_into().map_err(|_| Error::InvalidArgs)
}

fn command(intent: &cp::Intent) -> Result<Command<'_>> {
    use cp::Command as Op;
    let data = intent.data.as_slice();
    let wait = match (intent.command, data) {
        (Op::CallList, [1, 0, 1, 0, 2, 5, ..]) => intent.wait == cp::Wait::Immediate,
        (Op::CallList | Op::Status, _) => intent.wait == cp::Wait::Delay,
        (Op::Activity | Op::CallInfo, _) => matches!(intent.wait, cp::Wait::Verdict { .. }),
        _ => intent.wait == cp::Wait::Verdict { quick: false },
    };
    if !wait {
        return Err(Error::Protocol);
    }
    Ok(match intent.command {
        Op::CallList => Command::ImsCallList(data),
        Op::Channel => Command::ImsChannel(sized(data)?),
        Op::Codec => Command::ImsCodec(data),
        Op::Media => Command::ImsMedia(sized(data)?),
        Op::Dtmf => Command::ImsDtmf(data),
        Op::Rtcp => Command::ImsRtcp(data),
        Op::CallInfo => Command::ImsCallInfo(data),
        Op::Registration => Command::ImsRegistration(sized(data)?),
        Op::Network => Command::ImsNetwork(sized(data)?),
        Op::Timestamp => Command::ImsTimestamp(sized(data)?),
        Op::Status => Command::ImsStatus(sized(data)?),
        Op::Activity => Command::ImsActivity(sized(data)?),
        Op::Access => Command::ImsAccess(sized(data)?),
    })
}

/// The checks in front of a write, without a device.
#[cfg(test)]
pub(crate) fn check(intent: &cp::Intent) -> Result<()> {
    a22x_n084_io::well_formed(intent.binding.slot, command(intent)?)
        .then_some(())
        .ok_or(Error::InvalidArgs)
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl Wire {
    pub(crate) fn submit_cp(
        &mut self,
        a: Attempt,
        intent: &cp::Intent,
        before: u32,
        expires: u64,
    ) -> Result<Delivery> {
        if a.owner != intent.binding || intent.token.serial == 0 || before == u32::MAX {
            return Err(Error::Stale);
        }
        let cmd = command(intent)?;
        self.settle_access()?;
        let fd = self.nodes.open(Node::Command)?;
        let _slot = a.owner.slot.number();
        let _command = intent.command;
        let blocked = |_stage: &'static str| {
            #[cfg(all(feature = "service", not(feature = "guest"), not(test)))]
            eprintln!("a22x-modemd: IMS command SIM{_slot} {_command:?} denied {_stage}");
        };
        self.confirm_line(a.owner)
            .inspect_err(|_| blocked("line"))?;
        // The cut is taken once, after fsync. Reject a moving ring while
        // confirming the physical line. Never advance it or enter twice.
        if self
            .boundary(a.owner, true)
            .inspect_err(|_| blocked("ring"))?
            != before
        {
            blocked("movement");
            return Err(Error::Stale);
        }
        self.io
            .submit_on(a.owner, a.tag, clock()?.boot_ns, expires, fd, cmd)
            .inspect_err(|_| blocked("endpoint"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_ims_runtime::{Binding, Slot};

    #[test]
    fn typed_control_never_downgrades_a_verdict_to_a_queue_receipt() {
        for slot in Slot::ALL {
            let mut intent = cp::Intent {
                outgoing_start: None,
                closes: false,
                sound: None,
                binding: Binding {
                    slot,
                    generation: 1,
                },
                token: cp::Token { serial: 1, step: 0 },
                command: cp::Command::Registration,
                data: vec![0, 0, 0, 0, 6, 32],
                wait: cp::Wait::Verdict { quick: false },
            };
            assert!(matches!(command(&intent), Ok(Command::ImsRegistration(_))));
            intent.data.pop();
            assert!(matches!(command(&intent), Err(Error::InvalidArgs)));
            intent.data.push(32);
            intent.wait = cp::Wait::Delay;
            assert!(matches!(command(&intent), Err(Error::Protocol)));
            intent.command = cp::Command::Status;
            intent.data = vec![2];
            assert!(matches!(command(&intent), Ok(Command::ImsStatus(_))));
            intent.command = cp::Command::CallList;
            intent.data = vec![1, 0, 1, 0, 2, 5, 0, 0, 0x81];
            assert!(command(&intent).is_err());
            intent.wait = cp::Wait::Immediate;
            assert!(matches!(command(&intent), Ok(Command::ImsCallList(_))));
            intent.data[4] = 1;
            assert!(command(&intent).is_err());
        }
    }
}
