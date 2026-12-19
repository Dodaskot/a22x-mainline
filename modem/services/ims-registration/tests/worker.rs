//! Exercise the real worker, both link codecs, dispatcher and registration in
//! memory. The marker store, clocks and all port dispositions are synthetic.
#[allow(dead_code)]
mod common;
#[path = "worker/register.rs"]
mod register;
use a22x_ims_registration::{
    dispatch::{
        adapters::sip,
        adapters::worker::{
            link,
            marker::{Bound, Store},
            service::{Intent, Service},
            Clock,
        },
        client::{self, Delivery, Kind, Network, Observation, ResultOf, Slot, SECOND},
        cp, reg_event, Binding, Dispatcher, Error, Feedback, Input, Key, Outcome, Output, Ports,
        Source, Ticket, Transmission,
    },
    Path, RefreshEnd, Registration, Route, Submission,
};
use common::{backup, endpoint, initial, leg, one, path, response, session};
use std::io;

fn binding(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 7,
    }
}
fn routes() -> [Path; 2] {
    [path(1), backup(2)]
}

fn projection(text: &str, n: u32, expires: u32) {
    let port = if n == 1 { 5060 } else { 5062 };
    assert!(text.starts_with("REGISTER sip:ims.mnc001.mcc001.3gppnetwork.org SIP/2.0\r\n"));
    assert_eq!(
        sip::header(text, "Via"),
        format!("SIP/2.0/UDP [2001:db8::1]:{port};branch=z9hG4bK{n:x};rport")
    );
    assert_eq!(sip::header(text, "Call-ID"), "reg@example.invalid");
    assert_eq!(sip::header(text, "CSeq"), format!("{n} REGISTER"));
    assert_eq!(
        sip::header(text, "Contact"),
        format!("<{}>", common::CONTACT)
    );
    assert_eq!(sip::header(text, "Expires"), expires.to_string());
    assert_eq!(sip::header(text, "Content-Length"), "0");
}

#[test]
fn first_proxy_follows_the_order_published_by_the_worker() {
    let mut reversed_admitted = 0;
    for slot in Slot::ALL {
        let owner = binding(slot);
        let mut reg = Registration::new(owner).unwrap();
        let prepare = Output::Prepare {
            key: Key {
                binding: owner,
                serial: 1,
            },
            ticket: Ticket {
                owner,
                serial: 1,
                kind: Kind::Initial,
            },
            session: session(),
            requested: 7200,
            deadline_ns: 100,
        };
        let [primary, backup] = routes();
        if !matches!(
            reg.prepare(
                &prepare,
                0,
                leg(1),
                Some(initial(owner, &[backup, primary]))
            ),
            Err(Error::Stale)
        ) {
            reversed_admitted += 1;
            continue;
        }
        assert!(reg.ticket().is_none());
        assert!(reg
            .prepare(
                &prepare,
                0,
                leg(1),
                Some(initial(owner, &[primary, backup]))
            )
            .is_ok());
        let Output::Prepare { ticket, .. } = prepare else {
            unreachable!()
        };
        let wrong = Output::Send {
            key: Key {
                binding: owner,
                serial: 2,
            },
            source: Source::Registration,
            deadline_ns: 100,
            transmission: Transmission::Registration {
                ticket,
                path: backup.id,
                attempt: 1,
            },
        };
        assert!(matches!(reg.submit(&wrong, 0), Err(Error::Stale)));
    }
    assert_eq!(reversed_admitted, 0, "slots admitting reversed proxy order");
}

struct Marker(Slot);
impl Store for Marker {
    fn load(&self, slot: Slot, _: u64) -> io::Result<Bound> {
        assert_eq!(self.0, slot);
        Ok(Bound::Clear)
    }
    fn write(&mut self, slot: Slot, _: u64, _: Bound) -> io::Result<()> {
        assert_eq!(self.0, slot);
        Ok(())
    }
}

struct Synthetic {
    owner: Binding,
    subscriptions: usize,
}
impl Ports for Synthetic {
    fn endpoint(&self, owner: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        assert_eq!((owner, epoch), (self.owner, 1));
        Some(reg_event::Endpoint {
            me: "2001:db8::1",
            ps: 5062,
            routes: &[],
            server: "synthetic",
        })
    }
    fn entropy(&mut self, owner: Binding, dest: &mut [u8]) -> Result<(), Error> {
        assert_eq!(owner, self.owner);
        dest.fill(9);
        Ok(())
    }
    fn inline(&mut self, key: Key, source: Source, answer: bool, packet: &str) -> Outcome {
        assert_eq!(key.binding, self.owner);
        assert_eq!(source, Source::Subscription);
        assert!(!answer && packet.starts_with("SUBSCRIBE "));
        self.subscriptions += 1;
        Outcome::Confirmed
    }
}

struct Lane {
    owner: Binding,
    service: Service<Marker>,
    client: client::State,
    dispatcher: Dispatcher,
    reg: Registration,
    ports: Synthetic,
    now: u64,
    serial: u64,
    cp_seq: u64,
}

impl Lane {
    fn new(slot: Slot) -> Self {
        let owner = binding(slot);
        let mut lane = Self {
            owner,
            service: Service::new(owner, Clock::default(), Marker(slot)).unwrap(),
            client: client::State::new(owner, 0).unwrap(),
            dispatcher: Dispatcher::new(owner).unwrap(),
            reg: Registration::new(owner).unwrap(),
            ports: Synthetic {
                owner,
                subscriptions: 0,
            },
            now: 0,
            serial: 0,
            cp_seq: 0,
        };
        let line = format!("{} {} ready 1", slot.number(), owner.generation);
        let event = lane.client.action(owner, 0, &line).unwrap().unwrap();
        assert!(matches!(
            one(lane.step(Input::Worker(event))),
            Output::Publish(_)
        ));
        assert!(lane
            .observe(Observation::Network(Network {
                lte: true,
                session: Some(session())
            }))
            .is_empty());
        lane
    }
    fn clock(&self) -> Clock {
        Clock {
            boot_ns: self.now,
            mono_ns: self.now,
        }
    }
    fn step(&mut self, input: Input<'_>) -> Vec<Output> {
        self.dispatcher
            .step(self.owner, self.now, 0, input, &mut self.ports)
            .unwrap()
    }
    fn intents(&mut self, intents: Vec<Intent>) -> Vec<Output> {
        let mut out = Vec::new();
        for intent in intents {
            link::dispatch(self.owner, intent, |legacy, line| {
                let event = if legacy {
                    self.client.legacy(self.owner, self.now, line)?
                } else {
                    self.client.action(self.owner, self.now, line)?
                };
                if let Some(event) = event {
                    out.extend(self.step(Input::Worker(event)));
                }
                Ok::<_, Error>(())
            })
            .unwrap();
        }
        out
    }
    fn observe(&mut self, event: Observation<'_>) -> Vec<Output> {
        let actions = self.observe_wire(event);
        self.intents(actions)
    }
    fn observe_wire(&mut self, event: Observation<'_>) -> Vec<Intent> {
        let clock = self.clock();
        let mut actions = Vec::new();
        self.serial += 1;
        let result = self
            .client
            .observe(self.owner, self.serial, self.now, event, |bytes| {
                let frame = std::str::from_utf8(bytes)
                    .unwrap()
                    .strip_suffix('\n')
                    .unwrap();
                assert!(matches!(
                    link::observe(&mut self.service, clock, frame, &mut actions),
                    Ok(link::Reply::None)
                ));
                Ok(bytes.len())
            });
        assert_eq!(result, Ok(Delivery::Written));
        actions
    }
    fn finish(&mut self, event: Output) -> Vec<Output> {
        let Output::Observe { binding, value } = event else {
            panic!("expected feedback")
        };
        let Feedback::Complete { ticket, .. } = value else {
            panic!("expected terminal registration result")
        };
        assert_eq!(binding, self.owner);
        assert_eq!(self.service.registration().pending(), Some(ticket));
        let out = self.observe(value.as_observation());
        assert_eq!(
            self.client.observe(
                self.owner,
                self.serial + 1,
                self.now,
                value.as_observation(),
                |_| panic!("duplicate write")
            ),
            Err(Error::Stale)
        );
        out
    }
    fn tick(&mut self) -> Vec<Output> {
        let mut actions = Vec::new();
        self.service
            .tick(self.owner, self.clock(), &mut actions)
            .unwrap();
        self.intents(actions)
    }

    // Only public receipts are injected. No command leaves this test.
    fn control(&mut self) -> Output {
        let mut queue = self.step(Input::Tick);
        for _ in 0..32 {
            let Some(event) = queue.pop() else {
                queue = self.step(Input::Tick);
                continue;
            };
            match event {
                Output::ControlReceipt { report, .. } => assert!(report.failure.is_none()),
                Output::Cp(intent) => {
                    let token = intent.token;
                    queue.extend(self.step(Input::Cp(cp::Event::Sent {
                        token,
                        before_seq: self.cp_seq,
                    })));
                    match intent.wait {
                        cp::Wait::Immediate => {}
                        cp::Wait::Delay => {
                            self.now += 50_000_000;
                            queue.extend(self.step(Input::Tick));
                        }
                        cp::Wait::Verdict { .. } => {
                            self.cp_seq += 1;
                            let line = format!(
                                "{} test ipc{} 8001/2 {:04x}030080",
                                self.cp_seq,
                                self.owner.slot.number() - 1,
                                intent.command as u16
                            );
                            queue.extend(
                                self.step(Input::Cp(cp::Event::Record { token, line: &line })),
                            );
                        }
                    }
                }
                Output::Prepare { .. } | Output::Observe { .. } => {
                    assert!(queue.iter().all(|v| matches!(
                        v, Output::ControlReceipt{report,..} if report.failure.is_none()
                    )));
                    return event;
                }
                Output::Declined(f) => panic!("unexpected control refusal {:?}", f.error),
                _ => panic!("unexpected control output"),
            }
        }
        panic!("no completion");
    }

    fn prepare(&mut self, offer: &Output, n: u32) -> Output {
        let paths = routes();
        let initial = (n == 1).then(|| initial(self.owner, &paths));
        if n > 1 {
            assert!(self
                .reg
                .prepare_for_worker(&self.service, offer, self.now, leg(n), None, || false)
                .unwrap()
                .is_none());
            assert_eq!(self.reg.ticket(), None);
        }
        let input = self
            .reg
            .prepare_for_worker(&self.service, offer, self.now, leg(n), initial, || {
                assert!(n > 1);
                true
            })
            .unwrap()
            .unwrap();
        let Input::Begin {
            metadata, paths, ..
        } = input
        else {
            panic!("expected initial leg")
        };
        assert_eq!(paths, if n == 1 { &[1, 2][..] } else { &[7][..] });
        projection(metadata, n, 7200);
        one(self
            .dispatcher
            .step(self.owner, self.now, 0, input, &mut self.ports)
            .unwrap())
    }
    fn submit(&mut self, send: &Output) -> Submission {
        let sub = self.reg.submit(send, self.now).unwrap();
        assert!(self.reg.submit(send, self.now).is_err());
        let delivery = self
            .reg
            .delivery(sub.key, self.now, Outcome::Confirmed)
            .unwrap();
        assert!(self.step(delivery).is_empty());
        sub
    }
    fn receive(&mut self, sub: &Submission, status: u16, n: u32, lifetime: u32) -> Output {
        let msg = response(status, n, lifetime);
        one(self
            .reg
            .respond(sub.ticket, self.now, sub.path, &msg, |input| {
                self.dispatcher
                    .step(self.owner, self.now, 0, input, &mut self.ports)
            })
            .unwrap())
    }
    fn replace(&mut self, from: &Submission, n: u32, id: u64, port: u16) -> Output {
        let offer = self.receive(from, 401, n, 0);
        let handoff = self.reg.handoff().unwrap();
        assert_eq!(handoff.ticket, from.ticket);
        assert!(handoff.selected == from.path);
        assert_eq!(handoff.client_port, port);
        let input = self
            .reg
            .protected(&offer, self.now, id, leg(n + 1), endpoint(port))
            .unwrap();
        let Input::Protected { metadata, path, .. } = input else {
            panic!("expected replacement")
        };
        assert_eq!(path, id);
        projection(metadata, n + 1, 7200);
        one(self
            .dispatcher
            .step(self.owner, self.now, 0, input, &mut self.ports)
            .unwrap())
    }
    fn online(&mut self) {
        self.register(false)
    }
    fn register(&mut self, failover: bool) {
        assert!(self.tick().is_empty());
        let offer = self.control();
        let mut send = self.prepare(&offer, 1);
        if failover {
            for attempt in 1..=3 {
                let first = self.submit(&send);
                assert!(first.path == path(1));
                assert_eq!(first.attempt, attempt);
                self.now += 4 * SECOND;
                send = one(self.step(Input::Tick));
            }
        }
        let first = self.submit(&send);
        assert!(first.path == if failover { backup(2) } else { path(1) });
        let next = self.replace(&first, 1, 7, 5061);
        let sub = self.submit(&next);
        assert!(sub.path == if failover { backup(7) } else { path(7) });
        let receipt = self.receive(&sub, 200, 2, 60);
        let pending = self.finish(receipt);
        assert!(matches!(
            one(pending),
            Output::InlineReceipt {
                outcome: Outcome::Confirmed,
                ..
            }
        ));
        assert_eq!(self.ports.subscriptions, 1);
        assert_eq!(
            self.service.registration().pending().unwrap().kind,
            Kind::Confirm
        );
        assert!(
            !self.service.registration().online()
                && !self.dispatcher.online()
                && !self.client.registered()
        );
        let confirm = self.control();
        assert!(matches!(
            confirm,
            Output::Observe {
                value: Feedback::Complete {
                    result: ResultOf::Confirmed,
                    ..
                },
                ..
            }
        ));
        assert!(matches!(one(self.finish(confirm)), Output::Publish(_)));
        assert!(
            self.service.registration().usable()
                && self.dispatcher.online()
                && self.client.registered()
        );
    }
    fn refresh_offer(&mut self) -> Output {
        self.now = self.service.registration().valid_until().unwrap() - 30 * SECOND;
        let mut events = self.tick();
        let lease = events.pop().unwrap();
        assert!(matches!(
            lease,
            Output::Lease {
                lease: client::Lease::Exchange,
                ..
            }
        ));
        let offer = one(events);
        assert!(matches!(
            offer,
            Output::Prepare {
                ticket: Ticket {
                    kind: Kind::Refresh,
                    ..
                },
                ..
            }
        ));
        offer
    }
    fn refresh(&mut self) -> Submission {
        let offer = self.refresh_offer();
        let send = self.prepare(&offer, 3);
        assert!(self.reg.poll_refresh(self.owner).unwrap().is_none());
        let sub = self.submit(&send);
        assert!(sub.path == path(7));
        sub
    }
}

#[test]
fn worker_confirms_initial_then_renews_and_releases_the_old_path_once() {
    for slot in Slot::ALL {
        let mut lane = Lane::new(slot);
        lane.online();
        let refresh = lane.refresh();
        let send = lane.replace(&refresh, 3, 8, 5071);
        let sub = lane.submit(&send);
        let receipt = lane.receive(&sub, 200, 4, 120);
        let release = one(lane.finish(receipt));
        assert!(matches!(
            release,
            Output::Lease {
                lease: client::Lease::Release,
                ..
            }
        ));
        let result = lane.reg.poll_refresh(lane.owner).unwrap().unwrap();
        assert_eq!(
            (result.ticket, result.result, result.release_path),
            (refresh.ticket, RefreshEnd::Renewed, Some(7))
        );
        assert!(lane.reg.poll_refresh(lane.owner).unwrap().is_none());
        assert_eq!(
            lane.service.registration().valid_until(),
            Some(lane.now + 120 * SECOND)
        );
        assert_eq!(
            lane.reg
                .profile(lane.owner, 1, session(), lane.now)
                .unwrap()
                .registration
                .port,
            5071
        );
        assert!(lane.reg.stop_refresh(lane.owner, 1).unwrap().is_empty());
    }
}

#[test]
fn refresh_reuses_selected_backup_and_preserves_a_pending_result() {
    for slot in Slot::ALL {
        let mut lane = Lane::new(slot);
        lane.register(true);
        let offer = lane.refresh_offer();
        let send = lane.prepare(&offer, 3);
        let sub = lane.submit(&send);
        assert!(sub.path == backup(7));
        let receipt = lane.receive(&sub, 200, 3, 60);
        let _ = lane.finish(receipt);
        let next = lane.refresh_offer();
        assert!(matches!(
            lane.reg.prepare(&next, lane.now, leg(4), None),
            Err(Error::InProgress)
        ));
        assert!(lane
            .reg
            .prepare_for_worker(&lane.service, &next, lane.now, leg(4), None, || panic!(
                "completion lost"
            ))
            .unwrap()
            .is_none());
        let done = lane.reg.poll_refresh(lane.owner).unwrap().unwrap();
        assert_eq!(
            (done.ticket, done.result, done.release_path),
            (sub.ticket, RefreshEnd::Renewed, None)
        );
        let send = lane.prepare(&next, 4);
        assert!(lane.submit(&send).path == backup(7));
    }
}

const MESSAGE: &str = concat!(
    "OPTIONS sip:b@example.invalid SIP/2.0\r\n",
    "Via: SIP/2.0/UDP host;branch=key\r\n",
    "Call-ID: call\r\nCSeq: 1 OPTIONS\r\nContent-Length: 0\r\n\r\n"
);
#[test]
fn pending_transaction_keeps_only_the_old_route_until_its_lease_ends() {
    for slot in Slot::ALL {
        let mut lane = Lane::new(slot);
        lane.online();
        let end = lane.service.registration().valid_until().unwrap();
        let refresh = lane.refresh();
        let send = lane.replace(&refresh, 3, 8, 5071);
        let sub = lane.submit(&send);
        {
            let mut channel = lane
                .reg
                .channel(lane.owner, 1, session(), lane.now)
                .unwrap();
            assert!(channel
                .packet(Route::datagram(8), MESSAGE)
                .unwrap()
                .is_none());
            assert!(channel
                .packet(Route::datagram(7), MESSAGE)
                .unwrap()
                .is_some());
        }
        let receipt = lane.receive(&sub, 200, 4, 120);
        let _ = lane.finish(receipt);
        assert_eq!(
            lane.reg
                .poll_refresh(lane.owner)
                .unwrap()
                .unwrap()
                .release_path,
            None
        );
        let mut released = vec![];
        for time in [end - 1, end, end + 1] {
            lane.reg
                .advance_with_release(lane.owner, time, |id| released.push(id))
                .unwrap();
            assert_eq!(released.len(), usize::from(time >= end));
        }
        assert_eq!(released, [7]);
        assert!(lane.reg.stop_refresh(lane.owner, 1).unwrap().is_empty());
    }
}

fn removed(lane: &mut Lane) -> Output {
    let mut messages = lane.observe(Observation::Removed {
        epoch: 1,
        event: client::Loss::Rejected,
        matches: true,
    });
    assert!(!lane.service.registration().online() && !lane.dispatcher.online());
    assert!(matches!(
        messages.as_slice(),
        [
            Output::Lease {
                lease: client::Lease::Release,
                ..
            },
            Output::Publish(_),
            Output::Cancel { .. }
        ]
    ));
    messages.pop().unwrap()
}

#[test]
fn worker_cancellation_never_closes_the_active_path_or_restarts_a_stale_prepare() {
    for slot in Slot::ALL {
        for phase in 0..=4 {
            let mut lane = Lane::new(slot);
            lane.online();
            let offer = lane.refresh_offer();
            if phase > 0 {
                let send = lane.prepare(&offer, 3);
                let sub = lane.submit(&send);
                if phase == 4 {
                    let _pending = lane.receive(&sub, 401, 3, 0);
                    assert!(lane.reg.handoff().is_some());
                } else if phase >= 2 {
                    let send = lane.replace(&sub, 3, 8, 5071);
                    let _confirmed = lane.submit(&send);
                }
                assert_eq!(lane.reg.stop_refresh(lane.owner, 1), Err(Error::InProgress));
            }
            let cancel = removed(&mut lane);
            assert!(matches!(
                lane.reg.prepare_for_worker(
                    &lane.service,
                    &offer,
                    lane.now,
                    leg(3),
                    None,
                    || panic!("obsolete offer")
                ),
                Err(Error::Stale)
            ));
            if phase > 0 {
                lane.reg.cancel(&cancel, lane.now).unwrap();
                assert!(lane.reg.handoff().is_none());
                assert_eq!(lane.reg.cancel(&cancel, lane.now), Err(Error::Stale));
                if phase == 3 {
                    assert_eq!(lane.reg.stop_refresh(lane.owner, 1).unwrap(), [8]);
                } else {
                    let done = lane.reg.poll_refresh(lane.owner).unwrap().unwrap();
                    assert_eq!(
                        (done.result, done.release_path),
                        (RefreshEnd::Cancelled, (phase == 2).then_some(8))
                    );
                }
            }
            assert!(lane.reg.poll_refresh(lane.owner).unwrap().is_none());
            assert!(lane.reg.stop_refresh(lane.owner, 1).unwrap().is_empty());
            assert_eq!(
                lane.reg
                    .channel(lane.owner, 1, session(), lane.now)
                    .unwrap()
                    .readers()
                    .collect::<Vec<_>>(),
                [7]
            );
        }
    }
}

#[test]
fn refusal_releases_only_the_candidate_and_withdraws_on_the_active_path() {
    for slot in Slot::ALL {
        let mut lane = Lane::new(slot);
        lane.online();
        let refresh = lane.refresh();
        let send = lane.replace(&refresh, 3, 8, 5071);
        let _candidate = lane.submit(&send);
        let refusal = lane.receive(&refresh, 403, 4, 0);
        let done = lane.reg.poll_refresh(lane.owner).unwrap().unwrap();
        assert_eq!(
            (done.result, done.release_path),
            (RefreshEnd::Refused, Some(8))
        );
        let actions = lane.finish(refusal);
        let withdraw = actions
            .into_iter()
            .find(|o| {
                matches!(
                    o,
                    Output::Prepare {
                        ticket: Ticket {
                            kind: Kind::Withdraw,
                            ..
                        },
                        ..
                    }
                )
            })
            .unwrap();
        let input = lane
            .reg
            .prepare_for_worker(&lane.service, &withdraw, lane.now, leg(5), None, || {
                panic!("not a refresh")
            })
            .unwrap()
            .unwrap();
        let Input::Begin {
            metadata, paths, ..
        } = input
        else {
            panic!("expected withdrawal")
        };
        assert_eq!(paths, [7]);
        projection(metadata, 5, 0);
        let send = one(lane
            .dispatcher
            .step(lane.owner, lane.now, 0, input, &mut lane.ports)
            .unwrap());
        let sub = lane.submit(&send);
        assert!(sub.path == path(7));
        let ok = lane.receive(&sub, 200, 5, 0);
        let _ = lane.finish(ok);
        assert_eq!(lane.reg.epoch(), None);
        assert!(!lane.service.registration().online());
    }
}

#[test]
fn unknown_or_late_delivery_fences_both_sides_without_releasing_or_replaying() {
    for slot in Slot::ALL {
        for late in [false, true] {
            let mut lane = Lane::new(slot);
            lane.online();
            let refresh = lane.refresh();
            let send = lane.replace(&refresh, 3, 8, 5071);
            let sub = lane.reg.submit(&send, lane.now).unwrap();
            let disposition = if late {
                lane.now = sub.deadline_ns;
                Outcome::Confirmed
            } else {
                Outcome::Unknown
            };
            let input = lane.reg.delivery(sub.key, lane.now, disposition).unwrap();
            let mut actions = lane.step(input);
            assert!(lane.reg.stopped() && lane.dispatcher.stopped());
            assert_eq!(lane.reg.uncertain(), Some(sub.key));
            assert!(lane.reg.submit(&send, lane.now).is_err());
            assert!(matches!(
                actions.as_slice(),
                [Output::Declined(f), Output::Observe {
                    value: Feedback::Complete { result: ResultOf::Unknown, .. }, ..
                }] if f.uncertain && f.key == sub.key
            ));
            let Output::Observe { value, .. } = actions.pop().unwrap() else {
                unreachable!()
            };
            let intents = lane.observe_wire(value.as_observation());
            assert!(!lane.service.registration().online());
            assert!(intents.iter().all(|i| !matches!(
                i,
                Intent::Registration(client::Action::Exchange { requested: 1.., .. })
            )));
            let done = lane.reg.poll_refresh(lane.owner).unwrap().unwrap();
            assert_eq!(
                (done.ticket, done.result, done.release_path),
                (refresh.ticket, RefreshEnd::Unknown, None)
            );
            assert!(lane.reg.poll_refresh(lane.owner).unwrap().is_none());
        }
    }
}

#[test]
fn foreign_workers_and_expired_preparations_cannot_start_an_exchange() {
    let mut a = Lane::new(Slot::One);
    let mut b = Lane::new(Slot::Two);
    assert!(a.tick().is_empty() && b.tick().is_empty());
    let left = a.control();
    let right = b.control();
    let paths = routes();
    let reject_foreign = |lane: &mut Lane, foreign: &Service<Marker>, offer: &Output| {
        assert!(matches!(
            lane.reg.prepare_for_worker(
                foreign,
                offer,
                lane.now,
                leg(1),
                Some(initial(lane.owner, &paths)),
                || panic!()
            ),
            Err(Error::Stale)
        ));
    };
    reject_foreign(&mut a, &b.service, &left);
    reject_foreign(&mut b, &a.service, &right);
    for (lane, offer) in [(&mut a, left), (&mut b, right)] {
        let Output::Prepare { deadline_ns, .. } = offer else {
            unreachable!()
        };
        assert!(matches!(
            lane.reg.prepare_for_worker(
                &lane.service,
                &offer,
                deadline_ns,
                leg(1),
                Some(initial(lane.owner, &paths)),
                || panic!()
            ),
            Err(Error::Timeout)
        ));
        assert_eq!(lane.reg.ticket(), None);
        assert!(matches!(
            lane.reg.prepare_for_worker(
                &lane.service,
                &offer,
                lane.now,
                leg(1),
                Some(initial(lane.owner, &paths)),
                || panic!()
            ),
            Err(Error::Stale)
        ));
    }
}

#[test]
fn unexpected_first_success_or_refusal_never_grants_a_profile() {
    for slot in Slot::ALL {
        for code in [200, 403] {
            let mut lane = Lane::new(slot);
            assert!(lane.tick().is_empty());
            let offer = lane.control();
            let send = lane.prepare(&offer, 1);
            let sub = lane.submit(&send);
            let result = lane.receive(&sub, code, 1, 60);
            assert!(matches!(
                result,
                Output::Observe {
                    value: Feedback::Complete {
                        result: ResultOf::Refused,
                        ..
                    },
                    ..
                }
            ));
            let out = lane.finish(result);
            assert!(out.iter().all(|o| !matches!(
                o,
                Output::Send { .. } | Output::Prepare { requested: 1.., .. }
            )));
            assert_eq!(lane.reg.epoch(), None);
            assert_eq!(lane.ports.subscriptions, 0);
            assert!(
                !lane.service.registration().online()
                    && !lane.client.registered()
                    && !lane.dispatcher.online()
            );
        }
    }
}
