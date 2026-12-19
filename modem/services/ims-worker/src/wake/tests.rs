//! The fake handles are numbers only. No kernel descriptors are accessed.
use super::*;
use crate::Slot;
use std::cell::RefCell;
use std::os::fd::{AsRawFd, RawFd};
use std::rc::Rc;

type Steps = Rc<RefCell<Vec<&'static str>>>;

#[cfg(target_pointer_width = "64")]
#[test]
fn older_python_lp64_layout_and_absolute_alarm_constants() {
    use std::mem::{align_of, offset_of, size_of};

    // D18 set_ns supplied four native signed longs to Linux on both slots.
    // Pin the offsets too: the named values alone cannot detect padding.
    assert_eq!(size_of::<libc::c_long>(), 8);
    assert_eq!(size_of::<libc::itimerspec>(), 32);
    assert_eq!(align_of::<libc::itimerspec>(), align_of::<libc::c_long>());
    assert_eq!(offset_of!(libc::itimerspec, it_interval), 0);
    assert_eq!(offset_of!(libc::itimerspec, it_value), 16);
    assert_eq!(offset_of!(libc::timespec, tv_sec), 0);
    assert_eq!(offset_of!(libc::timespec, tv_nsec), 8);
    assert_eq!(libc::CLOCK_BOOTTIME_ALARM, 9);
    assert_eq!(libc::TFD_TIMER_ABSTIME, 1);
    assert_eq!(TIMER_FLAGS, libc::O_CLOEXEC | libc::O_NONBLOCK);
}

#[cfg(target_pointer_width = "64")]
#[test]
fn native_absolute_timer_matches_the_four_legacy_lp64_fields() {
    // Both workers use the same libc timer ABI. The legacy fallback used
    // a pair of zero interval fields followed by divmod(initial, 10**9).
    let mut timer = OneShot::default();
    for (ns, seconds, nanos) in [
        (Some(1), 0_i64, 1_i64),
        (Some(999_999_999), 0, 999_999_999),
        (Some(1_000_000_000), 1, 0),
        (Some(1_000_000_001), 1, 1),
        (Some(i64::MAX as u64), 9_223_372_036, 854_775_807),
        (None, 0, 0),
    ] {
        let mut sets = 0;
        timer
            .plan(ns, |when| {
                sets += 1;
                let spec = when.timer_spec()?;
                assert_eq!(spec.it_interval.tv_sec, 0);
                assert_eq!(spec.it_interval.tv_nsec, 0);
                assert_eq!(i128::from(spec.it_value.tv_sec), i128::from(seconds));
                assert_eq!(i128::from(spec.it_value.tv_nsec), i128::from(nanos));
                Ok(())
            })
            .unwrap();
        assert_eq!(sets, 1);
        assert_eq!(timer.due(), ns);
        timer.plan(ns, |_| panic!("duplicate arming")).unwrap();
    }
    let error = timer
        .plan(Some(1), |_| Err(io::ErrorKind::InvalidInput.into()))
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(timer.due(), None);
}

struct Timer {
    raw: RawFd,
    arm: OneShot,
    steps: Steps,
}
impl AsRawFd for Timer {
    fn as_raw_fd(&self) -> RawFd {
        self.raw
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        self.steps.borrow_mut().push("drop")
    }
}
impl AlarmTimer for Timer {
    fn due(&self) -> Option<u64> {
        self.arm.due()
    }

    fn set(&mut self, when: Option<u64>) -> io::Result<()> {
        self.arm.plan(when, |v| {
            let spec = v.timer_spec()?;
            assert_eq!(spec.it_interval.tv_sec, 0);
            assert_eq!(spec.it_interval.tv_nsec, 0);
            assert_eq!(spec.it_value.tv_sec, 9);
            assert_eq!(spec.it_value.tv_nsec, 73);
            self.steps.borrow_mut().push("arm");
            Ok(())
        })
    }
    fn consume(&mut self) -> io::Result<()> {
        self.arm.consume(|out| {
            *out = 1u64.to_ne_bytes();
            self.steps.borrow_mut().push("consumed");
            Ok(8)
        })
    }
}
fn timer(raw: RawFd, steps: &Steps) -> Alarm<Timer> {
    Alarm::open_linux(true, |clock, flags| {
        assert_eq!(clock, libc::CLOCK_BOOTTIME_ALARM);
        assert_eq!(flags, libc::O_NONBLOCK | libc::O_CLOEXEC);
        steps.borrow_mut().push("create");
        Ok(Timer {
            raw,
            arm: OneShot::default(),
            steps: steps.clone(),
        })
    })
}

#[test]
fn broker_loss_during_suspend_and_owner_stop_share_one_wake_and_release() {
    #[derive(Copy, Clone)]
    enum Reply {
        Held,
        Refused,
        Disconnected,
        Partial,
    }
    struct Suspended {
        steps: Steps,
        boot: u64,
        reply: Reply,
    }
    const RESUMED: u64 = (LEASE_SECONDS + 1) * SECOND;
    impl PowerPort for Suspended {
        fn now_ns(&self) -> u64 {
            self.boot
        }
        fn submit(&mut self, command: &[u8], timeout: u64) -> Result<(), SubmitError> {
            assert_eq!(timeout, ACK_NS);
            match command {
                b"block a22x-ims-0000000000000001 45 IMS\n" => {
                    assert_eq!(self.boot, 0);
                    self.steps.borrow_mut().push("hold");
                    Ok(())
                }
                b"unblock a22x-ims-0000000000000001\n" => {
                    assert_eq!(self.boot, RESUMED);
                    self.steps.borrow_mut().push("release");
                    Err(SubmitError::Unknown)
                }
                _ => panic!("unexpected broker request"),
            }
        }
        fn receive(&mut self, buf: &mut [u8], timeout: u64) -> io::Result<usize> {
            assert_eq!((self.boot, buf.len(), timeout), (0, 3, ACK_NS));
            self.boot = 1;
            match self.reply {
                Reply::Held | Reply::Refused => {
                    buf.copy_from_slice(if matches!(self.reply, Reply::Held) {
                        b"ok\n"
                    } else {
                        b"err"
                    });
                    Ok(3)
                }
                Reply::Disconnected => {
                    self.boot = RESUMED;
                    Ok(0)
                }
                Reply::Partial => {
                    self.boot = RESUMED;
                    buf[0] = b'o';
                    Ok(1)
                }
            }
        }
    }

    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        let successor = Binding {
            generation: 8,
            ..owner
        };
        for (reply, result) in [
            (Reply::Held, Outcome::Accepted),
            (Reply::Refused, Outcome::Refused),
            (Reply::Disconnected, Outcome::Unknown),
            (Reply::Partial, Outcome::Unknown),
        ] {
            for woke_first in [true, false] {
                let steps = Steps::default();
                let mut alarm = timer(17, &steps);
                let mut power = Power::new(owner).unwrap();
                let mut port = Suspended {
                    steps: steps.clone(),
                    boot: 0,
                    reply,
                };
                let due = Some(9 * SECOND + 73);
                assert!(!alarm.plan(due, || unreachable!()).unwrap());
                assert_eq!(
                    power.apply(owner, Lease::Radio, || 1, &mut port),
                    Ok(Some(result))
                );
                let held = result != Outcome::Refused;
                assert_eq!(power.held(), held);
                port.boot = RESUMED;
                assert_eq!(power.close(successor, &mut port), Err(Error::Stale));
                assert_eq!(alarm.due(), due);
                if result == Outcome::Unknown {
                    assert_eq!(
                        power.apply(owner, Lease::Exchange, || unreachable!(), &mut port),
                        Ok(None)
                    );
                }
                if woke_first {
                    assert!(!alarm.consume(|| unreachable!()).unwrap());
                    assert_eq!(alarm.due(), None);
                }
                alarm
                    .close(|| {
                        assert_eq!(
                            power.apply(owner, Lease::Release, || unreachable!(), &mut port),
                            Ok(held.then_some(Outcome::Unknown))
                        );
                        Ok(())
                    })
                    .unwrap();
                // A late readiness edge and broker teardown have no authority
                // to consume a new counter or repeat an uncertain release.
                assert!(!alarm.consume(|| unreachable!()).unwrap());
                assert_eq!(power.close(owner, &mut port), Ok(None));
                assert_eq!(
                    power.apply(owner, Lease::Radio, || unreachable!(), &mut port),
                    Err(Error::WrongState)
                );
                assert!(!power.held() && !power.waiting_for_radio() && alarm.timer().is_none());
                let mut expected = vec!["create", "arm", "hold"];
                if woke_first {
                    expected.push("consumed");
                }
                if held {
                    expected.push("release");
                }
                expected.push("drop");
                assert_eq!(*steps.borrow(), expected);
            }
        }
    }
}

struct Port {
    steps: Steps,
    now: u64,
    uncertain: bool,
}
impl PowerPort for Port {
    fn now_ns(&self) -> u64 {
        self.now
    }
    fn submit(&mut self, request: &[u8], timeout: u64) -> Result<(), SubmitError> {
        assert_eq!(timeout, ACK_NS);
        let action = match request {
            b"block a22x-ims-0000000000000001 45 IMS\n" => "hold",
            b"unblock a22x-ims-0000000000000001\n" => "release",
            _ => panic!("unrecognized test lease"),
        };
        self.steps.borrow_mut().push(action);
        Ok(())
    }
    fn receive(&mut self, buf: &mut [u8], timeout: u64) -> io::Result<usize> {
        assert_eq!(timeout, ACK_NS);
        self.now += if self.uncertain { ACK_NS } else { 1 };
        buf.copy_from_slice(b"ok\n");
        Ok(3)
    }
}

#[test]
fn managed_alarm_rejects_bad_handles_and_never_arms_after_close() {
    let disabled = Alarm::<Timer>::open_linux(false, |_, _| panic!("disabled"));
    assert!(disabled.timer().is_none());
    let refused =
        Alarm::<Timer>::open_linux(true, |_, _| Err(io::ErrorKind::PermissionDenied.into()));
    assert!(refused.timer().is_none());
    for fd in [-1, 1024, i32::MAX] {
        let steps = Steps::default();
        let mut alarm = timer(fd, &steps);
        assert!(alarm.timer().is_none());
        assert!(!alarm.plan(Some(1), || unreachable!()).unwrap());
        assert_eq!(*steps.borrow(), ["create", "drop"]);
    }
    for value in [
        Absolute {
            seconds: 0,
            nanos: 1_000_000_000,
        },
        Absolute {
            seconds: u64::MAX,
            nanos: 0,
        },
    ] {
        assert!(value.timer_spec().is_err());
    }
}

#[test]
fn lease_is_returned_once_before_close_even_when_the_hold_or_release_is_ambiguous() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 11,
        };
        for fd in [0, 1023] {
            for uncertain in [false, true] {
                let steps = Steps::default();
                let mut timer = timer(fd, &steps);
                let mut power = Power::new(owner).unwrap();
                let mut port = Port {
                    steps: steps.clone(),
                    now: 10,
                    uncertain,
                };
                let result = Some(if uncertain {
                    Outcome::Unknown
                } else {
                    Outcome::Accepted
                });
                let due = Some(9 * SECOND + 73);
                assert!(!timer.plan(due, || unreachable!()).unwrap());
                assert!(!timer.plan(due, || unreachable!()).unwrap());
                assert_eq!(timer.timer().unwrap().arm.due(), due);
                assert!(!timer.consume(|| unreachable!()).unwrap());
                assert_eq!(timer.timer().unwrap().arm.due(), None);
                assert_eq!(
                    power.apply(owner, Lease::Radio, || 1, &mut port),
                    Ok(result)
                );
                assert_eq!(
                    power.apply(owner, Lease::Radio, || unreachable!(), &mut port),
                    Ok(None)
                );
                assert!(power.held() && power.waiting_for_radio());
                timer
                    .close(|| {
                        assert_eq!(power.close(owner, &mut port), Ok(result));
                        Ok(())
                    })
                    .unwrap();
                assert!(!power.held() && !power.waiting_for_radio());
                timer
                    .close(|| {
                        assert_eq!(power.close(owner, &mut port), Ok(None));
                        Ok(())
                    })
                    .unwrap();
                assert!(timer.timer().is_none());
                assert!(!timer.plan(due, || unreachable!()).unwrap());
                assert_eq!(
                    *steps.borrow(),
                    ["create", "arm", "consumed", "hold", "release", "drop"]
                );
            }
        }
    }
}
