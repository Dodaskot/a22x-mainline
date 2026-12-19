use a22x_ims_worker::{
    registration::Lease,
    wake::{Alarm, AlarmTimer, OneShot, Outcome, Power, PowerPort, SubmitError, ACK_NS},
    wire::{Command, Commands, MAX_LINE},
    Binding, Error, Slot,
};
use std::cell::Cell;
use std::io;

#[test]
fn readiness_is_bounded_and_terminal() {
    let mut buffer = [0; MAX_LINE];
    for failure in 0..4 {
        let mut commands = Commands::default();
        commands
            .poll(Ok(false), &mut buffer, |_| unreachable!())
            .unwrap();
        commands.feed(b"call @9 444\nbu").unwrap();
        let readiness = if failure == 3 {
            Err(io::ErrorKind::Other.into())
        } else {
            Ok(true)
        };
        let result = commands.poll(readiness, &mut buffer, |b| match failure {
            0 => Ok(0),
            1 => Err(io::ErrorKind::Other.into()),
            2 => {
                b[..5].copy_from_slice(b"sy\n\0\n");
                Ok(5)
            }
            _ => unreachable!(),
        });
        assert_eq!(
            result,
            if failure == 2 {
                Err(Error::Protocol)
            } else {
                Ok(())
            }
        );
        assert!(commands.closed());
        assert!(matches!(commands.take().as_slice(), [Command::Quit]));
        commands
            .poll(Ok(true), &mut buffer, |_| unreachable!())
            .unwrap();
        commands.close();
        assert!(commands.take().is_empty());
    }
}

#[test]
fn single_shot_never_combines_short_notifications() {
    let mut state = OneShot::default();
    let at = Some(1_000_000_007);
    state
        .plan(at, |a| {
            assert_eq!((a.seconds, a.nanos), (1, 7));
            Ok(())
        })
        .unwrap();
    state.plan(at, |_| unreachable!()).unwrap();
    for size in [0, 1, 7, 9] {
        let calls = Cell::new(0);
        let failure = state.consume(|b| {
            calls.set(calls.get() + 1);
            *b = 1u64.to_ne_bytes();
            Ok(size)
        });
        assert_eq!(failure.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(calls.get(), 1);
        assert_eq!(state.due(), at);
    }
    assert!(state.plan(Some(1 << 63), |_| unreachable!()).is_err());
    assert_eq!(state.due(), at);
    state
        .consume(|b| {
            *b = 1u64.to_ne_bytes();
            Ok(8)
        })
        .unwrap();
    assert_eq!(state.due(), None);
}

struct MockTimer<'a>(&'a Cell<u8>);
impl AlarmTimer for MockTimer<'_> {
    fn set(&mut self, _: Option<u64>) -> io::Result<()> {
        Err(io::ErrorKind::Other.into())
    }
    fn consume(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::WouldBlock.into())
    }
}
impl Drop for MockTimer<'_> {
    fn drop(&mut self) {
        assert_eq!(self.0.replace(2), 1);
    }
}
#[test]
fn owner_releases_before_optional_alarm_drop() {
    let phase = Cell::new(0);
    let mut alarm = Alarm::open(true, || Ok(MockTimer(&phase)));
    assert!(!alarm.consume(|| unreachable!()).unwrap());
    assert!(alarm.timer().is_some());
    assert!(alarm
        .plan(Some(9), || {
            assert_eq!(phase.replace(1), 0);
            Ok(())
        })
        .unwrap());
    assert_eq!(phase.get(), 2);
    assert!(!alarm.plan(Some(9), || unreachable!()).unwrap());
    assert!(alarm.timer().is_none());
}
#[derive(Default)]
struct Port {
    now: u64,
    calls: Vec<Vec<u8>>,
    late: bool,
    torn: bool,
}
impl PowerPort for Port {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn submit(&mut self, command: &[u8], ns: u64) -> Result<(), SubmitError> {
        assert_eq!(ns, ACK_NS);
        self.calls.push(command.to_vec());
        if self.torn {
            return Err(SubmitError::Unknown);
        }
        Ok(())
    }
    fn receive(&mut self, buf: &mut [u8], ns: u64) -> io::Result<usize> {
        assert_eq!(ns, ACK_NS);
        if self.late {
            self.now += ns;
        }
        buf.copy_from_slice(b"ok\n");
        Ok(buf.len())
    }
}
#[test]
fn generation_scopes_timed_lease_and_unknown_never_replays() {
    for slot in Slot::ALL {
        let b = Binding {
            slot,
            generation: 7,
        };
        let stale = Binding { generation: 8, ..b };
        for late in [true, false] {
            let mut p = Power::new(b).unwrap();
            let mut io = Port {
                late,
                torn: !late,
                ..Port::default()
            };
            assert_eq!(
                p.apply(stale, Lease::Exchange, || unreachable!(), &mut io),
                Err(Error::Stale)
            );
            assert_eq!(
                p.apply(b, Lease::Radio, || 6, &mut io),
                Ok(Some(Outcome::Unknown))
            );
            assert_eq!(
                p.apply(b, Lease::Exchange, || unreachable!(), &mut io),
                Ok(None)
            );
            assert_eq!(p.close(stale, &mut io), Err(Error::Stale));
            assert_eq!(p.close(b, &mut io), Ok(Some(Outcome::Unknown)));
            assert_eq!(p.close(b, &mut io), Ok(None));
            assert_eq!(
                p.apply(b, Lease::Exchange, || unreachable!(), &mut io),
                Err(Error::WrongState)
            );
            assert_eq!(
                io.calls,
                [
                    b"block a22x-ims-0000000000000006 45 IMS\n".to_vec(),
                    b"unblock a22x-ims-0000000000000006\n".to_vec()
                ]
            );
        }
    }
}
