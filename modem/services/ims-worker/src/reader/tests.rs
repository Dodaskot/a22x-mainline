//! Exercise the process queues without files, descriptors, signal delivery,
//! sockets or a real clock. Nothing in this module creates a Linux port.
use super::*;
#[path = "../../tests/common/mod.rs"]
mod common;
use a22x_ims_worker::{
    lifecycle::{supervise, Fault, Observer},
    marker::Bound,
    wake::{OneShot, Outcome, PowerPort, SubmitError, ACK_NS},
    Slot, SECOND,
};
use common::{at, Memory};
use std::cell::RefCell;
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Receipt {
    Ok,
    Late,
    Partial,
    Refused,
    Torn,
}

#[derive(Default, Clone)]
struct Trace(Rc<RefCell<Vec<String>>>);
impl Trace {
    fn push(&self, value: impl Into<String>) {
        self.0.borrow_mut().push(value.into());
    }
    fn take(&self) -> Vec<String> {
        self.0.take()
    }
}
impl Write for Trace {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.push(std::str::from_utf8(data).unwrap());
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Synthetic {
    trace: Trace,
    receipt: Receipt,
    at: u64,
    index: usize,
}

impl PowerPort for Synthetic {
    fn now_ns(&self) -> u64 {
        self.at
    }
    fn submit(&mut self, bytes: &[u8], timeout: u64) -> Result<(), SubmitError> {
        assert_eq!(timeout, ACK_NS);
        assert_eq!(self.index, 0);
        self.trace.push(std::str::from_utf8(bytes).unwrap());
        if self.receipt == Receipt::Torn {
            return Err(SubmitError::Unknown);
        }
        Ok(())
    }
    fn receive(&mut self, bytes: &mut [u8], timeout: u64) -> io::Result<usize> {
        assert_eq!(timeout, ACK_NS - self.index as u64);
        let response = match self.receipt {
            Receipt::Refused => b"err",
            Receipt::Torn => unreachable!(),
            Receipt::Partial if self.index == 2 => return Ok(0),
            _ => b"ok\n",
        };
        let index = self.index;
        assert_eq!(bytes.len(), 3 - index);
        bytes[0] = response[index];
        self.index += 1;
        if self.receipt == Receipt::Late && self.index == 3 {
            self.at += ACK_NS - 2;
        } else {
            self.at += 1;
        }
        Ok(1)
    }
}
impl Port for Synthetic {
    fn name() -> Option<u64> {
        Some(31)
    }
    fn finish(&mut self) {
        self.index = 0;
    }
}
fn source(trace: &Trace, receipt: Receipt) -> Synthetic {
    Synthetic {
        trace: trace.clone(),
        receipt,
        at: 0,
        index: 0,
    }
}

struct Timer(Trace, OneShot);
impl AlarmTimer for Timer {
    fn due(&self) -> Option<u64> {
        self.1.due()
    }
    fn set(&mut self, due: Option<u64>) -> io::Result<()> {
        self.1.plan(due, |_| {
            self.0.push(format!("due {due:?}"));
            Ok(())
        })
    }
    fn consume(&mut self) -> io::Result<()> {
        self.1.consume(|bytes| {
            self.0.push("elapsed");
            bytes.copy_from_slice(&1u64.to_ne_bytes());
            Ok(bytes.len())
        })
    }
}
struct Diagnostics(Binding, Vec<Notice>);
impl Observer for Diagnostics {
    fn observe(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault> {
        assert_eq!(owner, self.0);
        self.1.push(notice);
        Ok(())
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        self.0.push("closed");
    }
}
struct Race;
impl Read for Race {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::WouldBlock.into())
    }
}

type Pipe = Actions<Trace, Synthetic>;
const HOLD: &str = "block a22x-ims-000000000000001f 45 IMS\n";
const RELEASE: &str = "unblock a22x-ims-000000000000001f\n";
const SESSION: &str = "2001:db8::1 2001:db8::2 -";
fn frame(owner: Binding, body: &str) -> String {
    format!("{} {} {body}\n", owner.slot.number(), owner.generation)
}
fn input(
    reader: &mut Reader<Memory>,
    pipe: &mut Pipe,
    now: Clock,
    commands: Option<&[u8]>,
    events: &str,
    stop: bool,
) {
    reader
        .receive(
            now,
            Ready {
                commands: commands.is_some(),
                events: !events.is_empty(),
                stop,
            },
            |buf| {
                assert!(!stop);
                let data = commands.unwrap();
                buf[..data.len()].copy_from_slice(data);
                Ok(data.len())
            },
            &mut events.as_bytes(),
            pipe,
        )
        .unwrap();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    Quit,
    Eof,
    Signal,
}

#[test]
fn cold_signal_and_owner_eof_finish_once_unless_input_or_work_is_outstanding() {
    use super::super::run_fault;
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for (stop, partial, held) in [
            (true, false, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
        ] {
            let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
            if partial {
                reader.frames.feed(b"1 ", |_| unreachable!()).unwrap();
            }
            let wire = Trace::default();
            let control = Trace::default();
            let mut pipe = Pipe::new(wire.clone(), owner, None).unwrap();
            pipe.held = held;
            let mut alarm = Alarm::<Timer>::open(false, || unreachable!());
            let result = supervise(
                owner,
                || Ok(control.clone()),
                None,
                |out| {
                    reader
                        .receive(
                            at(1),
                            Ready {
                                events: true,
                                stop,
                                ..Ready::default()
                            },
                            |_| unreachable!(),
                            &mut io::empty(),
                            &mut pipe,
                        )
                        .map_err(run_fault)?;
                    let next = reader
                        .advance(at(1), &mut pipe, &mut alarm, out)
                        .map_err(run_fault)?;
                    assert_eq!(next, Next::Done);
                    assert_eq!(reader.service.deadline_ns(), None);
                    Ok(())
                },
            );
            drop(pipe);
            if stop && !partial && !held {
                assert_eq!(result, Ok(()));
                assert!(control.take().is_empty());
            } else {
                assert_eq!(result, Err(Fault::Io));
                assert_eq!(control.take(), ["unregistered crashed\n"]);
            }
            if held {
                assert_eq!(wire.take(), [frame(owner, "release")]);
            } else {
                assert!(wire.take().is_empty());
            }
        }
    }
}

#[test]
fn worker_preserves_unsuppressed_idle_faults_and_the_original_alarm_deadline() {
    use super::super::run_fault;
    struct Sink {
        log: Diagnostics,
        fault: Fault,
    }
    impl Observer for Sink {
        fn observe(&mut self, owner: Binding, notice: Notice) -> Result<(), Fault> {
            self.log.observe(owner, notice)?;
            if notice == Notice::WakeArmed {
                Err(self.fault)
            } else {
                Ok(())
            }
        }
    }
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for fault in [
            Fault::Io,
            Fault::Invalid,
            Fault::Timeout,
            Fault::Runtime,
            Fault::SessionLost,
        ] {
            let trace = Trace::default();
            let mut alarm = Alarm::open(true, || Ok(Timer(trace.clone(), OneShot::default())));
            let mut pipe = Pipe::new(Trace::default(), owner, None).unwrap();
            let control = Trace::default();
            let mut sink = Sink {
                log: Diagnostics(owner, Vec::new()),
                fault,
            };
            let result = supervise(
                owner,
                || Ok(control.clone()),
                Some(&mut sink),
                |out| {
                    pipe.plan_alarm(&mut alarm, Some(99), out)
                        .map_err(run_fault)?;
                    pipe.plan_alarm(&mut alarm, Some(99), out)
                        .map_err(run_fault)
                },
            );
            assert_eq!(alarm.due(), Some(99));
            assert_eq!(trace.take(), ["due Some(99)"]);
            let mut expected = vec![Notice::Started, Notice::WakeArmed];
            if matches!(fault, Fault::Runtime | Fault::SessionLost) {
                assert_eq!(result, Err(fault));
                expected.push(Notice::ServiceError(fault));
                assert_eq!(control.take(), ["unregistered crashed\n"]);
            } else {
                assert_eq!(result, Ok(()));
                assert!(control.take().is_empty());
            }
            assert_eq!(sink.log.1, expected);
        }
    }
}

#[test]
fn startup_stop_precedes_the_first_reply_and_preserves_a_buffered_command() {
    use super::super::fd;
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for (command, signal, expected) in [
            (libc::POLLHUP, 0, false),
            (0, libc::POLLIN, false),
            (libc::POLLIN, libc::POLLIN, false),
            (0, 0, true),
            (libc::POLLIN | libc::POLLHUP, 0, true),
        ] {
            let wire = Trace::default();
            let mut pipe = Pipe::new(wire.clone(), owner, None).unwrap();
            let mut startup = [fd(0), fd(10)];
            startup[0].revents = command;
            startup[1].revents = signal;
            assert_eq!(pipe.start(&startup).unwrap(), expected);
            if expected {
                assert_eq!(wire.take(), [frame(owner, "ready 1")]);
                let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
                let status = Trace::default();
                let mut alarm = Alarm::<Timer>::open(false, || unreachable!());
                supervise(
                    owner,
                    || Ok(status.clone()),
                    None,
                    |out| {
                        // The owner can close immediately after Ready. A passive
                        // sample in that very turn must not start registration.
                        let commands: &[u8] = if command == 0 { b"" } else { b"quit\n" };
                        input(
                            &mut reader,
                            &mut pipe,
                            at(1),
                            Some(commands),
                            &frame(owner, &format!("network 1 {SESSION}")),
                            false,
                        );
                        assert_eq!(
                            reader.advance(at(1), &mut pipe, &mut alarm, out).unwrap(),
                            Next::Done
                        );
                        Ok(())
                    },
                )
                .unwrap();
                assert!(status.take().is_empty());
            }
            assert!(wire.take().is_empty());
        }
        for index in 0..2 {
            let wire = Trace::default();
            let mut pipe = Pipe::new(wire.clone(), owner, None).unwrap();
            let mut startup = [fd(0), fd(10)];
            startup[index].revents = libc::POLLNVAL | libc::POLLIN;
            assert_eq!(
                pipe.start(&startup).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(wire.take().is_empty());
        }
        let mut writer = Broken(1);
        {
            let mut pipe = Actions::<_, Synthetic>::new(&mut writer, owner, None).unwrap();
            assert_eq!(
                pipe.start(&[fd(0), fd(10)]).unwrap_err().kind(),
                io::ErrorKind::WriteZero
            );
        }
        assert_eq!(writer.0, 2);
    }
}

#[test]
fn suspend_at_first_response_or_unknown_receipt_never_restarts_the_same_session() {
    use super::super::sample_clock;
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for late in [false, true] {
            let wire = Trace::default();
            let status = Trace::default();
            let mut pipe = Pipe::new(wire.clone(), owner, None).unwrap();
            let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
            let mut alarm = Alarm::<Timer>::open(false, || unreachable!());
            supervise(
                owner,
                || Ok(status.clone()),
                None,
                |out| {
                    let sample = frame(owner, &format!("network 1 {SESSION}"));
                    input(&mut reader, &mut pipe, at(1), None, &sample, false);
                    reader.advance(at(1), &mut pipe, &mut alarm, out).unwrap();
                    assert_eq!(
                        wire.take(),
                        [
                            frame(owner, "start"),
                            frame(owner, "clear"),
                            frame(
                                owner,
                                &format!("exchange 1 initial 7200 65000000000 {SESSION}")
                            ),
                        ]
                    );
                    let mut ids = Vec::new();
                    let now = sample_clock(|id| {
                        ids.push(id);
                        Ok(if late && ids.len() == 2 {
                            65 * SECOND
                        } else {
                            2 * SECOND
                        })
                    })
                    .unwrap();
                    assert_eq!(ids, [libc::CLOCK_MONOTONIC, libc::CLOCK_BOOTTIME]);
                    assert_eq!(now.mono_ns, 2 * SECOND);
                    let grant = frame(owner, "complete 1 grant 120 2001:db8::2 1 1");
                    let result = if late {
                        grant.clone()
                    } else {
                        frame(owner, "complete 1 unknown")
                    };
                    input(&mut reader, &mut pipe, now, None, &result, false);
                    reader.advance(now, &mut pipe, &mut alarm, out).unwrap();
                    let mut expected = Vec::new();
                    if late {
                        expected.push(frame(owner, "cancel 1"));
                    }
                    expected.extend([
                        frame(owner, "ussi 1 reset 0"),
                        frame(owner, "unregistered 1 no-registration"),
                        frame(
                            owner,
                            &format!("exchange 2 withdraw 0 {} {SESSION}", now.after(32)),
                        ),
                    ]);
                    assert_eq!(wire.take(), expected);
                    assert_eq!(status.take(), ["unregistered no-registration\n"]);
                    input(
                        &mut reader,
                        &mut pipe,
                        now,
                        None,
                        &frame(owner, "complete 2 unknown"),
                        false,
                    );
                    reader.advance(now, &mut pipe, &mut alarm, out).unwrap();
                    assert_eq!(wire.take(), [frame(owner, "close 1 0")]);
                    let after = Clock {
                        boot_ns: 3600 * SECOND,
                        mono_ns: 900 * SECOND,
                    };
                    input(
                        &mut reader,
                        &mut pipe,
                        after,
                        None,
                        &(grant + &sample),
                        false,
                    );
                    reader.advance(after, &mut pipe, &mut alarm, out).unwrap();
                    assert!(wire.take().is_empty() && status.take().is_empty());
                    assert!(!reader.service.registration().usable());
                    Ok(())
                },
            )
            .unwrap();
        }
    }
}

fn scenario(owner: Binding, receipt: Receipt, stop: Stop, local: bool) {
    let output = Trace::default();
    let wire = Trace::default();
    let calls = Trace::default();
    let alarm_log = Trace::default();
    let mut pipe =
        Actions::new(wire.clone(), owner, local.then(|| source(&calls, receipt))).unwrap();
    let mut alarm = Alarm::open(local, || Ok(Timer(alarm_log.clone(), OneShot::default())));
    let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
    let mut diagnostics = Diagnostics(owner, Vec::new());
    supervise(
        owner,
        || Ok(output.clone()),
        Some(&mut diagnostics),
        |out| {
            let first = frame(owner, &format!("network 1 {SESSION}"));
            let (prefix, end) = first.split_at(13);
            input(
                &mut reader,
                &mut pipe,
                at(1),
                Some(b"multi ena"),
                prefix,
                false,
            );
            assert!(reader.frames.is_partial());
            reader
                .receive(
                    at(1),
                    Ready {
                        events: true,
                        ..Ready::default()
                    },
                    |_| unreachable!(),
                    &mut Race,
                    &mut pipe,
                )
                .unwrap();
            assert!(reader.frames.is_partial() && wire.take().is_empty());
            input(&mut reader, &mut pipe, at(1), Some(b"ble\n"), end, false);
            assert!(!reader.frames.is_partial());
            let tick =
                |s: &mut Reader<Memory>,
                 t: Clock,
                 a: &mut Pipe,
                 w: &mut Alarm<Timer>,
                 o: &mut Output<'_, Trace>| s.advance(t, a, w, o).unwrap();
            tick(&mut reader, at(1), &mut pipe, &mut alarm, out);
            assert_eq!(output.take(), ["multi ready\n"]);
            assert_eq!(
                wire.take(),
                [
                    frame(owner, "start"),
                    frame(owner, "clear"),
                    frame(
                        owner,
                        &format!("exchange 1 initial 7200 65000000000 {SESSION}")
                    )
                ]
            );
            let grant = frame(owner, "complete 1 grant 120 2001:db8::2 1 1");
            input(&mut reader, &mut pipe, at(1), None, &grant, false);
            tick(&mut reader, at(1), &mut pipe, &mut alarm, out);
            assert_eq!(reader.service.registration().alarm_ns(), Some(61 * SECOND));
            assert_eq!(
                wire.take(),
                [
                    frame(owner, "subscribe 1"),
                    frame(owner, "confirm 2 33000000000")
                ]
            );
            input(
                &mut reader,
                &mut pipe,
                at(1),
                None,
                &frame(owner, "complete 2 confirmed"),
                false,
            );
            tick(&mut reader, at(1), &mut pipe, &mut alarm, out);
            assert_eq!(wire.take(), [frame(owner, "registered 1")]);
            assert_eq!(output.take(), ["registered\n"]);

            pipe.consume_alarm(&mut alarm, out).unwrap();
            assert_eq!(alarm.due(), None);
            input(
                &mut reader,
                &mut pipe,
                at(61),
                None,
                &frame(owner, &format!("network 0 {SESSION}")),
                false,
            );
            assert_eq!(
                tick(&mut reader, at(61), &mut pipe, &mut alarm, out),
                Next::Wait {
                    stopping: false,
                    deadline: Some(62 * SECOND)
                }
            );
            assert_eq!(wire.take(), [frame(owner, "hold radio 45")]);
            tick(&mut reader, at(61), &mut pipe, &mut alarm, out);
            assert!(wire.take().is_empty());
            input(
                &mut reader,
                &mut pipe,
                at(62),
                None,
                &frame(owner, &format!("network 1 {SESSION}")),
                false,
            );
            tick(&mut reader, at(62), &mut pipe, &mut alarm, out);
            assert_eq!(
                wire.take(),
                [
                    frame(
                        owner,
                        &format!("exchange 3 refresh 7200 94000000000 {SESSION}")
                    ),
                    frame(owner, "hold exchange 45")
                ]
            );
            let leftover = frame(owner, "complete 3 grant 120 2001:db8::2 1 1");
            let (a, b) = leftover.split_at(14);
            input(&mut reader, &mut pipe, at(63), Some(b"qui"), a, false);
            input(
                &mut reader,
                &mut pipe,
                at(63),
                Some(match stop {
                    Stop::Signal => b"answer\n",
                    Stop::Eof => b"",
                    Stop::Quit => b"t\ncall @3 123\n",
                }),
                b,
                stop == Stop::Signal,
            );
            let state = tick(&mut reader, at(63), &mut pipe, &mut alarm, out);
            assert!(matches!(state, Next::Wait { stopping: true, .. }));
            assert_eq!(output.take(), ["unregistered stopped\n"]);
            assert_eq!(
                wire.take(),
                [
                    frame(owner, "release"),
                    frame(owner, "ussi 1 reset 1"),
                    frame(owner, "unregistered 1 stopped"),
                    frame(owner, "cancel 3"),
                    frame(
                        owner,
                        &format!("exchange 4 withdraw 0 95000000000 {SESSION}")
                    )
                ]
            );
            if local {
                assert_eq!(
                    alarm_log.take(),
                    ["due Some(61000000000)", "elapsed", "closed"]
                );
            } else {
                assert!(alarm_log.take().is_empty());
            }
            assert!(alarm.timer().is_none());
            let expected = match (local, receipt) {
                (false, _) => vec![],
                (true, Receipt::Ok) => vec![HOLD, HOLD, RELEASE],
                (true, Receipt::Refused) => vec![HOLD, HOLD],
                _ => vec![HOLD, RELEASE],
            };
            assert_eq!(calls.take(), expected);
            let receipt = frame(owner, "complete 4 withdrawn");
            if stop == Stop::Quit {
                let mut last = at(95);
                last.boot_ns -= 1;
                last.mono_ns -= 1;
                input(&mut reader, &mut pipe, last, None, &receipt, false);
                assert_eq!(
                    tick(&mut reader, last, &mut pipe, &mut alarm, out),
                    Next::Done
                );
                assert_eq!(wire.take(), [frame(owner, "close 1 1")]);
            } else {
                let (left, right) = receipt.split_at(13);
                let mut last = at(95);
                last.boot_ns -= 1;
                last.mono_ns -= 1;
                input(&mut reader, &mut pipe, last, None, left, false);
                assert_eq!(
                    tick(&mut reader, last, &mut pipe, &mut alarm, out),
                    Next::Wait {
                        stopping: true,
                        deadline: Some(95 * SECOND)
                    }
                );
                if stop == Stop::Signal {
                    input(&mut reader, &mut pipe, at(95), None, right, false);
                }
                assert_eq!(
                    tick(&mut reader, at(95), &mut pipe, &mut alarm, out),
                    Next::Done
                );
                let trace = wire.take();
                assert_eq!(trace.last(), Some(&frame(owner, "close 1 1")));
                assert!(trace
                    .iter()
                    .all(|v| v == &frame(owner, "close 1 1") || v == &frame(owner, "cancel 4")));
            }
            assert_eq!(
                reader.service.registration().marker().prior(),
                Bound::Unknown
            );
            assert!(reader.service.registration().stopped());
            assert!(output.take().is_empty());
            Ok(())
        },
    )
    .unwrap();
    drop(pipe);
    assert!(wire.take().is_empty() && calls.take().is_empty());
    let mut expected = vec![Notice::Started];
    if local {
        expected.extend([Notice::WakeArmed, Notice::WakeElapsed]);
        match receipt {
            Receipt::Ok => {}
            Receipt::Refused => expected.extend([Notice::WakeLeaseUnavailable; 2]),
            Receipt::Late | Receipt::Partial | Receipt::Torn => {
                expected.extend([Notice::WakeLeaseUnavailable, Notice::WakeExpiryPending]);
            }
        }
    }
    assert_eq!(diagnostics.1, expected);
}

pub(crate) fn sessions() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for stop in [Stop::Quit, Stop::Signal, Stop::Eof] {
            scenario(owner, Receipt::Ok, stop, false);
            for receipt in [
                Receipt::Ok,
                Receipt::Late,
                Receipt::Partial,
                Receipt::Refused,
                Receipt::Torn,
            ] {
                scenario(owner, receipt, stop, true);
            }
        }
    }
}

#[test]
fn process_queues_wake_once_then_withdraw_within_the_original_deadline() {
    sessions();
}

struct Edge {
    failure: io::ErrorKind,
    deadline: Option<u64>,
    reads: usize,
}
impl AlarmTimer for Edge {
    fn set(&mut self, when: Option<u64>) -> io::Result<()> {
        self.deadline = when;
        Ok(())
    }
    fn due(&self) -> Option<u64> {
        self.deadline
    }
    fn consume(&mut self) -> io::Result<()> {
        self.reads += 1;
        Err(self.failure.into())
    }
}

#[test]
fn failed_alarm_releases_once_but_a_broken_scheduling_clock_is_fatal() {
    use super::super::interests;
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        for flag in [libc::POLLNVAL, libc::POLLERR, libc::POLLHUP] {
            let wire = Trace::default();
            let calls = Trace::default();
            let counters = Trace::default();
            let mut pipe =
                Pipe::new(wire.clone(), owner, Some(source(&calls, Receipt::Ok))).unwrap();
            let mut timer = Timer(counters.clone(), OneShot::default());
            let mut alarm = Alarm::open(true, || Ok(Timer(counters.clone(), OneShot::default())));
            let mut log = Diagnostics(owner, Vec::new());
            supervise(
                owner,
                || Ok(Trace::default()),
                Some(&mut log),
                |out| {
                    pipe.plan_alarm(&mut alarm, Some(99), out).unwrap();
                    assert_eq!(pipe.hold(Lease::Radio).unwrap(), Some(Outcome::Accepted));
                    let mut fds = interests(false, 10, 11, 12, Some(13));
                    fds[1].revents = libc::POLLIN;
                    fds[2].revents = libc::POLLIN;
                    fds[4].revents = flag | libc::POLLIN;
                    for _ in 0..2 {
                        let ready = pipe.ready(&fds, &mut timer, &mut alarm, out).unwrap();
                        assert!(ready.stop && ready.events && !ready.commands);
                    }
                    assert!(alarm.timer().is_none());
                    assert_eq!(calls.take(), [HOLD, RELEASE]);
                    assert_eq!(
                        wire.take(),
                        [
                            frame(owner, "hold radio 45"),
                            frame(owner, "release"),
                            frame(owner, "alarm-unavailable"),
                        ]
                    );
                    for index in [2, 3] {
                        let mut broken = fds;
                        broken[index].revents = flag | libc::POLLIN;
                        assert!(matches!(
                            pipe.ready(&broken, &mut timer, &mut alarm, out),
                            Err(e) if e.kind() == io::ErrorKind::InvalidInput
                        ));
                    }
                    assert_eq!(counters.take(), ["due Some(99)", "closed"]);
                    Ok(())
                },
            )
            .unwrap();
            drop(pipe);
            assert!(wire.take().is_empty() && calls.take().is_empty());
            assert_eq!(
                log.1,
                [Notice::Started, Notice::WakeArmed, Notice::WakeUnavailable]
            );
        }
    }
}

#[test]
fn clock_race_retains_signal_and_receipt_without_claiming_wake() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        let control = Trace::default();
        let mut log = Diagnostics(owner, Vec::new());
        let mut actions = Pipe::new(Trace::default(), owner, None).unwrap();
        let mut clock = Edge {
            failure: io::ErrorKind::WouldBlock,
            deadline: Some(5),
            reads: 0,
        };
        let mut alarm = Alarm::open(true, || {
            Ok(Edge {
                failure: io::ErrorKind::WouldBlock,
                deadline: None,
                reads: 0,
            })
        });
        supervise(
            owner,
            || Ok(control.clone()),
            Some(&mut log),
            |out| {
                let mut fds = super::super::interests(false, 10, 11, 12, Some(13));
                assert_eq!(fds.each_ref().map(|p| p.fd), [0, 10, 11, 12, 13]);
                for f in &mut fds {
                    f.revents = libc::POLLIN;
                }
                actions.plan_alarm(&mut alarm, Some(5), out).unwrap();
                let edge = actions.ready(&fds, &mut clock, &mut alarm, out).unwrap();
                assert!(edge.commands && edge.stop && edge.events);
                assert_eq!(clock.reads, 1);
                assert_eq!(alarm.timer().unwrap().reads, 1);
                assert_eq!(alarm.due(), Some(5));
                let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
                reader
                    .receive(
                        at(1),
                        edge,
                        |_| panic!("stop takes priority"),
                        &mut Race,
                        &mut actions,
                    )
                    .unwrap();
                assert_eq!(
                    reader
                        .advance(at(1), &mut actions, &mut alarm, out)
                        .unwrap(),
                    Next::Done
                );
                assert!(alarm.timer().is_none());
                let fds = super::super::interests(true, 10, 11, 12, None);
                assert_eq!(fds.each_ref().map(|p| p.fd), [-1, 10, -1, 12, -1]);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(log.1, [Notice::Started, Notice::WakeArmed]);
        assert!(control.take().is_empty());
    }
}

#[test]
fn an_invalid_counter_is_fatal_only_for_the_mandatory_clock() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 8,
        };
        let wire = Trace::default();
        let control = Trace::default();
        let mut log = Diagnostics(owner, Vec::new());
        let mut actions = Pipe::new(wire.clone(), owner, None).unwrap();
        let invalid = || Edge {
            failure: io::ErrorKind::InvalidData,
            deadline: Some(7),
            reads: 0,
        };
        let mut clock = invalid();
        let mut alarm = Alarm::open(true, || Ok(invalid()));
        let result = supervise(
            owner,
            || Ok(control.clone()),
            Some(&mut log),
            |out| {
                let mut fds = super::super::interests(false, 10, 11, 12, Some(13));
                fds[4].revents = libc::POLLIN;
                actions.ready(&fds, &mut clock, &mut alarm, out).unwrap();
                assert!(alarm.timer().is_none());
                assert_eq!(clock.reads, 0);
                fds[4].revents = 0;
                fds[3].revents = libc::POLLIN;
                actions
                    .ready(&fds, &mut clock, &mut alarm, out)
                    .map(drop)
                    .map_err(a22x_ims_worker::lifecycle::fault)
            },
        );
        assert_eq!(clock.reads, 1);
        assert_eq!(result, Err(Fault::Invalid));
        assert_eq!(
            log.1,
            [
                Notice::Started,
                Notice::WakeUnavailable,
                Notice::ServiceError(Fault::Invalid)
            ]
        );
        assert_eq!(wire.take(), [frame(owner, "alarm-unavailable")]);
        assert_eq!(control.take(), ["unregistered crashed\n"]);
    }
}

struct Broken(usize);
impl Write for Broken {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0 += 1;
        match self.0 {
            1 => Ok(data.len()),
            2 => Ok(data.len() - 1),
            _ => panic!("ambiguous control write repeated"),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn faults() {
    for slot in Slot::ALL {
        let owner = Binding {
            slot,
            generation: 7,
        };
        let trace = Trace::default();
        let mut power = a22x_ims_worker::wake::Power::new(owner).unwrap();
        let mut port = source(&trace, Receipt::Ok);
        assert_eq!(
            power.try_apply(owner, Lease::Exchange, || None, &mut port),
            Ok(Some(Outcome::Refused))
        );
        assert!(!power.held() && trace.take().is_empty());
        port.at = u64::MAX;
        assert_eq!(
            power.try_apply(owner, Lease::Exchange, || Some(31), &mut port),
            Ok(Some(Outcome::Unknown))
        );
        assert_eq!(power.close(owner, &mut port), Ok(Some(Outcome::Unknown)));
        assert_eq!(trace.take(), [HOLD, RELEASE]);
        let mut wire = Broken(0);
        {
            let mut pipe =
                Actions::new(&mut wire, owner, Some(source(&trace, Receipt::Partial))).unwrap();
            assert_eq!(pipe.hold(Lease::Radio).unwrap(), Some(Outcome::Unknown));
            assert_eq!(
                pipe.status("alarm-unavailable").unwrap_err().kind(),
                io::ErrorKind::WriteZero
            );
        }
        assert_eq!(wire.0, 2);
        assert_eq!(trace.take(), [HOLD, RELEASE]);
        let mut reader = Reader::new(owner, at(1), Memory::default(), 0).unwrap();
        let messages = Trace::default();
        {
            let mut pipe =
                Actions::new(messages.clone(), owner, Some(source(&trace, Receipt::Late))).unwrap();
            assert_eq!(pipe.hold(Lease::Exchange).unwrap(), Some(Outcome::Unknown));
            let error = reader
                .receive(
                    at(1),
                    Ready {
                        events: true,
                        ..Ready::default()
                    },
                    |_| unreachable!(),
                    &mut io::empty(),
                    &mut pipe,
                )
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        }
        assert_eq!(
            messages.take(),
            [frame(owner, "hold exchange 45"), frame(owner, "release")]
        );
        assert_eq!(trace.take(), [HOLD, RELEASE]);
    }
}
#[test]
fn an_ambiguous_pipe_or_lost_owner_never_replays_a_local_request() {
    faults();
}
