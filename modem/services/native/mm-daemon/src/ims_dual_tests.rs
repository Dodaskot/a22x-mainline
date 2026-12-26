// SPDX-License-Identifier: GPL-2.0-or-later
//! Two independent in-memory registrars with real worker processes, one
//! MM controller, one marker sequence and one dispatch queue.
use super::*;

struct Cell {
    owner: Binding,
    worker: u64,
    registrar: Registrar,
    sim: SimCard,
    cp: Verdicts,
    path: Routes,
    /// How often MM still refuses to write this command, before any write.
    /// Of the registration states only "registered" is meant.
    refusals: usize,
    refused: cp::Command,
    written: Vec<cp::Command>,
    /// The modem takes this command and never answers it.
    silent: Option<cp::Command>,
    /// This write has no known result, once.
    lost: Option<cp::Command>,
    /// The pickup of an incoming call is answered by its first packet, so
    /// much later. None: at once.
    speech: Option<Duration>,
    packet: Option<Instant>,
    /// The start of a sound is only accepted, on the port of the other SIM.
    /// The voice helper of the call comes so much later, or never.
    voice: Option<Duration>,
    accepted: Option<Instant>,
    starts: usize,
}

impl Cell {
    /// The modem accepts a command, whoever still waits for that.
    fn answer(&mut self, command: cp::Command) {
        self.cp.sequence += 1;
        let (n, port) = (self.cp.sequence, self.owner.slot as u8);
        let text = format!("{n} 1 ipc{port} 8001/2 {:04x}030080\n", command as u16);
        let event = crate::wire::ims_cp_receipt::fixture(self.owner, text.as_bytes()).unwrap();
        self.path.sec(&event);
    }

    fn settle_start(&mut self) {
        let voice = self.accepted.zip(self.voice);
        let ready = voice.is_some_and(|(at, late)| at.elapsed() >= late);
        self.path.control.settle_start(ready, now());
    }

    /// The first packet, unless the sound has ended before.
    fn first_packet(&mut self) {
        if self.packet.take_if(|at| *at <= Instant::now()).is_none() {
            return;
        }
        self.cp.sequence += 1;
        let (n, port) = (self.cp.sequence, self.owner.slot as u8);
        let text = format!("{n} 1 ipc{port} 1605/3 06{:02x}\n", 8 * port);
        let event = crate::wire::ims_cp_receipt::fixture(self.owner, text.as_bytes()).unwrap();
        self.path.sec(&event);
    }

    /// Whether the modem has answered.
    fn write_control(&mut self) -> bool {
        let packet = &mut self.packet;
        let mut other = None;
        let accepted = &mut self.accepted;
        let voice = self.voice;
        let starts = &mut self.starts;
        let speech = self.speech;
        let v = &mut self.cp;
        let refusals = &mut self.refusals;
        let refused = self.refused;
        let written = &mut self.written;
        let lost = &mut self.lost;
        let mut event = None;
        self.path
            .control
            .take(self.path.current, self.path.lane.as_ref(), |_, intent| {
                assert!(intent.binding == self.owner);
                // As in the daemon: a malformed command is not written.
                crate::wire::check_control(intent)?;
                if intent.command == refused
                    && !intent.closes
                    && (refused != cp::Command::Registration || intent.data[0] == 1)
                    && *refusals > 0
                {
                    *refusals -= 1;
                    return Err(Error::Stale);
                }
                written.push(intent.command);
                if lost.take_if(|c| *c == intent.command).is_some() {
                    return Ok((a22x_n084_io::Delivery::Unknown, v.sequence as u32));
                }
                if intent.command == cp::Command::Registration {
                    v.registered.push(intent.data[0] == 1);
                }
                v.sequence += 1;
                if intent.command == cp::Command::Media && intent.data[0] == 2 {
                    *packet = None;
                }
                let start = intent.command == cp::Command::Media && intent.data[0] == 1;
                *starts += usize::from(start);
                if self.silent == Some(intent.command) {
                    // Written, and never a word about it.
                } else if voice.is_some() && start {
                    *accepted = Some(Instant::now());
                    let owner = Binding {
                        slot: rt::Slot::ALL[self.owner.slot as usize ^ 1],
                        ..self.owner
                    };
                    let text = format!(
                        "{} 1 ipc{} 8001/2 1603030080\n",
                        v.sequence + 1,
                        owner.slot as u8
                    );
                    let row = crate::wire::ims_cp_receipt::fixture(owner, text.as_bytes());
                    other = Some(row.unwrap());
                } else if let Some(late) = speech.filter(|_| intent.is_pickup()) {
                    *packet = Instant::now().checked_add(late);
                } else if matches!(intent.wait, cp::Wait::Verdict { .. }) {
                    let text = format!(
                        "{} 1 ipc{} 8001/2 {:04x}030080\n",
                        v.sequence + 1,
                        self.owner.slot as u8,
                        intent.command as u16
                    );
                    event = Some(
                        crate::wire::ims_cp_receipt::fixture(self.owner, text.as_bytes()).unwrap(),
                    );
                }
                Ok((a22x_n084_io::Delivery::Written, v.sequence as u32))
            })
            .unwrap();
        let heard = event.is_some() || other.is_some();
        for event in event.into_iter().chain(other) {
            self.path.sec(&event);
        }
        heard
    }
}

struct PairLab {
    work: Work,
    backend: Backend,
    scheduler: scheduler::Scheduler,
    ports: Ports,
    cells: [Cell; 2],
    seq: u64,
    limit: Instant,
    first: usize,
    /// The seconds of each grant. Its renewal is due after half of them.
    life: u32,
}

fn config() -> rt::Config {
    let path = std::env::var_os("A22X_ACCESS_WORKER").unwrap();
    let digest = crate::sha::digest(&std::fs::read(&path).unwrap());
    let dir = PathBuf::from(std::env::var_os("TMPDIR").unwrap())
        .join(format!("both-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    DirBuilder::new().mode(0o700).create(&dir).unwrap();
    rt::Config {
        worker: File::open(path).unwrap(),
        digest: std::array::from_fn(|i| u8::from_str_radix(&digest[2 * i..2 * i + 2], 16).unwrap()),
        marker_dir: File::open(dir).unwrap(),
        wake: false,
    }
}

impl PairLab {
    fn first(first: usize) -> Self {
        Self::with(first, None)
    }

    fn with(first: usize, io: Option<crate::transport::Transport>) -> Self {
        Self::lasting(first, io, 4)
    }

    fn lasting(first: usize, io: Option<crate::transport::Transport>, life: u32) -> Self {
        let mut work = Work::new(io);
        let mut backend = Backend::new(NonZeroU32::new(1).unwrap());
        let scheduler = scheduler::Scheduler::default();
        let routes = [Routes::default(), Routes::default()];
        let mut ports = routes[first]
            .ports(&routes[first ^ 1], rt::Slot::ALL[first])
            .unwrap();
        ports.advance(now()).unwrap();
        let cells = routes
            .into_iter()
            .zip(rt::Slot::ALL)
            .map(|(path, slot)| {
                let owner = Binding {
                    slot,
                    generation: 1,
                };
                backend
                    .update_line(Telephony {
                        owner,
                        state: LineState::Home,
                    })
                    .unwrap();
                work.voice.seed(owner, 0).unwrap();
                work.voice.registration(owner, true, false, false).unwrap();
                work.ussd.bind(owner).unwrap();
                let (registrar, _) = Registrar::new(60);
                Cell {
                    owner,
                    worker: 0,
                    registrar,
                    sim: lab_sim(),
                    cp: Verdicts::default(),
                    path,
                    refusals: 0,
                    refused: cp::Command::Registration,
                    written: vec![],
                    silent: None,
                    speech: None,
                    packet: None,
                    voice: None,
                    accepted: None,
                    starts: 0,
                    lost: None,
                }
            })
            .collect::<Vec<_>>();
        let mut lab = Self {
            work,
            backend,
            scheduler,
            ports,
            cells: cells.try_into().ok().unwrap(),
            seq: 0x1_0000_0000,
            limit: Instant::now() + Duration::from_secs(22),
            first,
            life,
        };
        lab.attach(first);
        lab
    }

    fn open(first: usize) -> Self {
        let mut lab = Self::first(first);
        lab.attach(first ^ 1);
        lab
    }

    fn attach(&mut self, index: usize) {
        let Self {
            work,
            backend,
            scheduler,
            ports,
            cells,
            seq,
            ..
        } = self;
        assert_eq!(cells[index].worker, 0);
        let binding = cells[index].owner;
        let demand = rt::Demand {
            selected: true,
            switch_on: true,
            sim_ready: true,
            sim2_ready: true,
            ..Default::default()
        };
        assert_eq!(
            work.ims_update(backend, binding, demand).unwrap(),
            rt::Decision::Start
        );
        let line = fixture_line(binding);
        let (registrar, net) = Registrar::new(self.life);
        let agent = Agent::new(
            Config {
                home: "00101".into(),
                domain: line.domain().into(),
                policy: line.policy(),
            },
            net,
            Box::new(Numbers(index as u64)),
            now(),
        );
        // Leave a gap, as other MM actions can run between attachments.
        let serial = work.next_serial().unwrap() + 1;
        *seq += 1;
        scheduler
            .journal_mut()
            .expect(
                rt::Attempt {
                    binding,
                    serial,
                    kind: rt::Kind::Attach,
                },
                crate::transport::Attempt::fixture(*seq, binding, serial, 0),
            )
            .unwrap();
        let worker = work
            .ims_attach(
                backend,
                binding,
                config(),
                &mut scheduler.owner(ports, [None; 2]),
            )
            .unwrap();
        assert_eq!(worker, serial);
        let c = &mut cells[index];
        c.registrar = registrar;
        c.worker = worker;
        c.path
            .provide(provider::Access::new(binding, agent), worker)
            .unwrap();
        c.path.attach(line, worker).unwrap();
    }

    /// The common writer and the voice owner: what a call of either line
    /// asks for.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn writable(&self) -> bool {
        self.scheduler.quiet()
            && self.scheduler.journal().idle()
            && !self.work.ims_voice_pending(&self.backend)
    }
    /// Also what a data store and a mode change ask for. They wait while a
    /// line registers, however long that takes.
    #[cfg(all(feature = "service", not(feature = "guest")))]
    fn free(&self) -> bool {
        self.writable() && self.work.profile_resting(&self.backend)
    }

    fn active(&self, i: usize) -> bool {
        let c = &self.cells[i];
        self.work
            .ims_process_for(c.owner.slot)
            .unwrap()
            .is_some_and(|p| {
                p.accepts(c.owner, c.worker) && p.registered && p.registration.is_some()
            })
    }
    fn step(&mut self) {
        self.look(self.first);
        self.look(self.first ^ 1);
        self.turn(self.first, false, true);
        self.rest(1);
    }

    /// As `Driver::poll` does it: each line looks at its own radio only, and
    /// runs a turn of the scheduler before the other line has looked.
    /// `waits` as it is now, without it as it was on 24.12.
    fn pass(&mut self, rest_ms: u64, waits: bool) {
        for index in [self.first, self.first ^ 1] {
            self.look(index);
            self.turn(index, waits && index == self.first, false);
        }
        self.rest(rest_ms);
    }

    /// A rest which is longer than a look at the radio is good for, then the
    /// work without a pause: an open step gets its next turn at once. An odd
    /// number of passes, so that each line is the first one in its turn.
    fn doze(&mut self, waits: bool) {
        self.pass(170, waits);
        for _ in 0..40 {
            self.pass(1, waits);
        }
    }

    fn rest(&mut self, ms: u64) {
        self.first ^= 1;
        assert!(!self.scheduler.fault());
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn look(&mut self, index: usize) {
        assert!(
            Instant::now() < self.limit,
            "pair timeout, registered {:?} lease counts {:?}",
            [self.active(0), self.active(1)],
            self.cells.each_ref().map(|c| c.registrar.challenges())
        );
        let c = &mut self.cells[index];
        if c.worker == 0 {
            return;
        }
        c.registrar.poll();
        let owner = c.owner;
        let process = self.work.ims_process_for(owner.slot).unwrap();
        if process.is_some_and(|p| p.accepts(owner, c.worker))
            && c.path.prepared()
            && self.scheduler.journal().idle()
        {
            let at = now();
            let serial = self.work.next_serial().unwrap();
            c.path
                .observe(
                    Sample::fixture(owner, 2, 0),
                    c.worker,
                    "00101",
                    at,
                    |network| {
                        self.seq += 1;
                        self.scheduler.journal_mut().expect(
                            rt::Attempt {
                                binding: owner,
                                serial,
                                kind: rt::Kind::Network,
                            },
                            crate::transport::Attempt::fixture(self.seq, owner, serial, 0),
                        )?;
                        self.work
                            .ims_observe(
                                &self.backend,
                                owner,
                                serial,
                                rt::Observation::Network(network),
                                &mut self.scheduler.owner(&mut self.ports, [None; 2]),
                            )
                            .map(Some)
                    },
                )
                .unwrap();
        }
        c.path
            .drive(process, self.backend.line(owner.slot).owner, &mut c.sim)
            .unwrap();
        c.path.advance(now(), process).unwrap();
    }

    fn turn(&mut self, index: usize, later: bool, all: bool) {
        let at = now();
        self.ports.advance(at).unwrap();
        let [a, b] = &mut self.cells;
        let (here, other) = if index == 0 { (a, b) } else { (b, a) };
        if other.worker != 0 {
            let state = self.work.ims_process_for(other.owner.slot).unwrap();
            other.path.advance(at, state).unwrap();
        }
        let mut both = Both {
            here: &mut here.path,
            other: &mut other.path,
            slot: here.owner.slot,
        };
        let result = both.turn(
            later,
            &mut self.scheduler,
            &mut self.work,
            &mut self.backend,
            &mut self.ports,
            [None; 2],
            at,
        );
        if let Err(error) = crate::service::ims_live::settled(result) {
            panic!("a turn failed at {}: {error:?}", self.scheduler.stage());
        }
        let destination = both.control_owner().unwrap();
        for (i, c) in self.cells.iter_mut().enumerate() {
            if c.worker == 0 {
                continue;
            }
            let state = self.work.ims_process_for(c.owner.slot).unwrap();
            c.path.advance(now(), state).unwrap();
            c.first_packet();
            c.settle_start();
            if Some(c.owner.slot) == destination && c.write_control() {
                self.work.heard_ns = now();
            }
            assert!(
                !c.path.control.has_reservation(),
                "unconsumed command on peer before observation"
            );
            if !all && i != index {
                continue;
            }
            c.path
                .read_one(
                    &mut self.scheduler,
                    &mut self.work,
                    &mut self.backend,
                    &mut self.ports,
                    [None; 2],
                )
                .unwrap();
            c.path.finish(&mut self.ports).unwrap();
            install_audio(&mut c.path, &mut self.ports);
            c.path
                .drive(state, self.backend.line(c.owner.slot).owner, &mut c.sim)
                .unwrap();
        }
    }

    fn stop(&mut self) {
        self.work.ims_shutdown().unwrap();
        while !self.work.ims_drained() {
            self.step();
        }
        for c in &mut self.cells {
            if c.worker == 0 {
                continue;
            }
            c.path.release(c.owner, c.worker, &mut self.ports).unwrap();
            let access = c.path.take_access().unwrap();
            while access.leaving() {
                assert!(Instant::now() < self.limit);
                c.registrar.poll();
                access.poll(None, &mut c.sim).unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(access.fds().is_empty());
        }
    }
}

#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn simultaneous_registrations_refresh_and_one_lane_can_stop() {
    for first in 0..2 {
        let mut lab = PairLab::open(first);
        while !(lab.active(0)
            && lab.active(1)
            && lab
                .cells
                .iter()
                .all(|c| c.registrar.challenges() >= 2 && c.cp.registered.last() == Some(&true)))
        {
            lab.step();
        }
        let preserve = first ^ 1;
        let survivor = lab.cells[preserve].owner;
        let worker = lab.cells[preserve].worker;
        lab.work.ims_stop(lab.cells[first].owner).unwrap();
        while lab
            .work
            .ims_process_for(lab.cells[first].owner.slot)
            .unwrap()
            .is_some()
        {
            lab.step();
            assert!(lab.active(preserve));
        }
        assert!(lab
            .work
            .ims_process_for(survivor.slot)
            .unwrap()
            .unwrap()
            .accepts(survivor, worker));
        lab.stop();
        assert!(lab.cells.iter().all(|c| c
            .registrar
            .log
            .iter()
            .filter(|x| *x == "REGISTER 0")
            .count()
            == 1));
    }
}

fn both_registered(first: usize) -> PairLab {
    let mut lab = PairLab::open(first);
    while !(lab.active(0) && lab.active(1)) {
        lab.pass(1, true);
    }
    lab
}

fn kept(lab: &PairLab) {
    for c in &lab.cells {
        assert!(
            !c.registrar.log.iter().any(|x| x == "REGISTER 0"),
            "SIM{} gave its registration up by itself",
            c.owner.slot.number()
        );
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
impl crate::service::sim_lock_lab::Clients for PairLab {
    fn change_places(&mut self, work: &mut Work, core: &mut Backend) {
        std::mem::swap(&mut self.work, work);
        std::mem::swap(&mut self.backend, core);
    }

    fn step(&mut self) {
        self.pass(1, true);
        for i in 0..2 {
            assert_eq!(self.active(i), self.cells[i].worker != 0);
        }
    }
}

/// Live 25.12.2026, both lines registered: "SIM2 PIN on or off refused,
/// nothing sent: InProgress, the line is just starting". A registered client
/// is at rest, and it stays registered while the PIN of its card changes.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn the_pin_of_either_card_changes_beside_registered_clients() {
    use crate::{service::sim_lock_lab as pins, sim_lock::State};
    let settled = |first: usize, both: bool| {
        let mut lab = match both {
            true => both_registered(first),
            false => PairLab::first(first),
        };
        while !(lab.active(first) && lab.free()) {
            lab.pass(1, true);
        }
        lab
    };
    let mut lab = settled(0, true);
    pins::every_act_beside(&mut lab);
    kept(&lab);
    lab.stop();
    for slot in rt::Slot::ALL {
        for state in [State::AsksPin, State::AsksPuk] {
            let mut lab = settled(slot as usize ^ 1, false);
            pins::opens_beside(slot, state, &mut lab);
            kept(&lab);
            lab.stop();
        }
    }
}

/// What SIM2 needs to get its profile owner back, and SIM1 the profile of an
/// internet session which was opened again. Both waited until every client
/// had ended, which is never while VoLTE works. Then SIM2 leaves and comes
/// back as a new line, and SIM1 keeps its registration.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_registered_line_does_not_hold_up_the_profiles() {
    let two = rt::Slot::Two;
    for first in 0..2 {
        let mut lab = both_registered(first);
        while !lab.free() {
            lab.pass(1, true);
        }
        for _ in 0..50 {
            lab.pass(1, true);
            assert!(!lab.work.profile_idle(&lab.backend));
        }
        let mut ready = 0;
        for _ in 0..50 {
            lab.pass(1, true);
            let clear = lab.work.client_clear(&lab.backend, two);
            ready += u32::from(clear && lab.work.profile_resting(&lab.backend));
        }
        assert!(ready >= 25, "{ready} of 50 turns");
        kept(&lab);
        let (one, worker) = (lab.cells[0].owner, lab.cells[0].worker);
        lab.work.ims_stop(lab.cells[1].owner).unwrap();
        while lab.work.ims_process_for(two).unwrap().is_some() {
            lab.step();
            assert!(lab.active(0));
        }
        let process = lab.work.ims_process_for(one.slot).unwrap().unwrap();
        assert!(process.accepts(one, worker));
        // SIM1 alone holds up nothing of SIM2 either.
        while !lab.free() {
            lab.pass(1, true);
        }
        assert!(!lab.work.profile_idle(&lab.backend));
        assert!(lab.work.client_clear(&lab.backend, two));
        lab.stop();
    }
}

/// The night of 24.12.: nothing happens for a long time, then the renewal of
/// one line is due while the other one is the first to be polled.
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_renewal_is_not_refused_because_the_other_line_is_polled_first() {
    for first in 0..2 {
        let mut lab = both_registered(first);
        while !lab.cells.iter().all(|c| c.registrar.challenges() >= 4) {
            lab.doze(true);
            for c in &lab.cells {
                assert_eq!(c.path.declined, [""; 0], "SIM{}", c.owner.slot.number());
            }
        }
        kept(&lab);
        lab.stop();
    }
}

/// One long sleep, and both renewals are due in the same moment after it.
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn both_lines_renew_in_the_same_second_after_a_long_sleep() {
    for first in 0..2 {
        let mut lab = both_registered(first);
        let before = lab.cells.each_ref().map(|c| c.registrar.challenges());
        // The grants are for 4 s, their renewals are due after 2 s.
        std::thread::sleep(Duration::from_millis(2300));
        let woke = Instant::now();
        while (0..2).any(|i| lab.cells[i].registrar.challenges() == before[i]) {
            lab.pass(1, true);
        }
        assert!(woke.elapsed() < Duration::from_secs(1));
        while !(lab.active(0) && lab.active(1)) {
            lab.pass(1, true);
        }
        for c in &lab.cells {
            assert_eq!(c.path.declined, [""; 0], "SIM{}", c.owner.slot.number());
        }
        kept(&lab);
        lab.stop();
    }
}

/// Either step of a renewal can meet a "not now" of this phone: the first
/// request, or the protected one after the challenge. Neither is a reason to
/// give a sound registration up, and the renewal is made a moment later.
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_renewal_which_this_phone_refuses_is_made_a_moment_later() {
    for line in 0..2 {
        for second_step in [false, true] {
            let mut lab = PairLab::lasting(line, None, 8);
            lab.attach(line ^ 1);
            while !(lab.active(0) && lab.active(1)) {
                lab.pass(1, true);
            }
            let owner = lab.cells[line].owner;
            let before = lab.cells[line].registrar.challenges();
            // Until the step is on its way, both look all the time. Nothing
            // but the renewal is due so long after the registration.
            let since = Instant::now();
            loop {
                lab.look(line);
                lab.look(line ^ 1);
                let asked = lab.cells[line].registrar.challenges() > before;
                if asked == second_step
                    && since.elapsed() >= Duration::from_secs(3)
                    && lab.scheduler.queue().holds(owner)
                {
                    break;
                }
                lab.turn(line, false, false);
                std::thread::sleep(Duration::from_millis(1));
            }
            // As on 24.12.: the other line comes first after a rest.
            std::thread::sleep(Duration::from_millis(170));
            lab.look(line ^ 1);
            lab.turn(line ^ 1, false, false);
            let asked = lab.cells[line].registrar.challenges();
            while lab.cells[line].registrar.challenges() == asked {
                lab.pass(1, true);
                assert!(lab.active(line), "SIM{} {second_step}", line + 1);
            }
            assert_eq!(lab.cells[line].path.declined, ["Registration Rejected"]);
            // The grant of that renewal, and the next one after it.
            while lab.cells[line].registrar.challenges() < asked + 2 {
                lab.pass(1, true);
                assert!(lab.active(line), "SIM{} {second_step}", line + 1);
            }
            assert_eq!(lab.cells[line].path.declined.len(), 1);
            kept(&lab);
            lab.stop();
        }
    }
}

#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_refusal_only_affects_the_addressed_line() {
    for refused in 0..2 {
        let survivor = refused ^ 1;
        let mut lab = PairLab::open(refused);
        lab.cells[refused].registrar.refuse = Some(403);
        while lab.cells[refused].registrar.refuse.is_some()
            || !lab.active(survivor)
            || lab.cells[survivor].registrar.challenges() < 2
            || lab.cells[survivor].cp.registered.last() != Some(&true)
        {
            lab.step();
            assert!(!lab.active(refused));
        }
        assert!(lab.cells[refused].registrar.log.is_empty());
        assert!(!lab.cells[refused].cp.registered.contains(&true));
        lab.stop();
        assert_eq!(
            lab.cells[survivor].registrar.log.last().map(String::as_str),
            Some("REGISTER 0")
        );
        assert!(lab.cells[refused].registrar.log.is_empty());
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_second_line_can_join_a_settled_registration() {
    for first in 0..2 {
        let mut lab = PairLab::first(first);
        while !(lab.active(first)
            && lab.scheduler.quiet()
            && lab.work.profile_resting(&lab.backend)
            && !lab.work.ims_voice_pending(&lab.backend))
        {
            lab.step();
        }
        let epoch = lab.cells[first].worker;
        assert!(!lab.scheduler.idle(&lab.work));
        lab.attach(first ^ 1);
        while !lab.active(first ^ 1) {
            lab.step();
            assert!(lab.active(first));
        }
        assert_eq!(epoch, lab.cells[first].worker);
        assert!(lab
            .cells
            .iter()
            .all(|c| c.cp.registered.last() == Some(&true)));
        lab.stop();
    }
}

/// Live 22.12: the packet state of SIM2 moved right before the last command
/// of its registration. The command was not written, yet the whole service
/// ended and both lines registered again.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_command_that_was_not_written_leaves_both_lines_and_the_owner_alone() {
    for late in 0..2 {
        let peer = late ^ 1;
        let mut lab = PairLab::first(peer);
        while !(lab.active(peer) && lab.free()) {
            lab.step();
        }
        lab.attach(late);
        lab.cells[late].refusals = 3;
        let mut free = 0;
        let mut own = [0; 2];
        while !lab.active(late) {
            // Includes: no failed dispatcher, no scheduler fault.
            lab.step();
            free += usize::from(lab.writable() && lab.cells[late].refusals < 3);
            // What a change of the network mode of one SIM asks for.
            for slot in rt::Slot::ALL {
                own[slot as usize] += usize::from(lab.work.client_clear(&lab.backend, slot));
            }
            assert!(lab.active(peer));
            assert!(
                lab.cells[late].refusals == 0 || !lab.cells[late].cp.registered.contains(&true)
            );
        }
        // The pauses belong to everyone else, and in the end all is free.
        assert!(free > 100, "{free}");
        assert!(own[peer] > 100 && own[late] < own[peer], "{own:?}");
        while !lab.free() {
            lab.step();
            assert!(lab.active(0) && lab.active(1));
        }
        for c in &lab.cells {
            assert_eq!(c.cp.registered.iter().filter(|v| **v).count(), 1);
            // One registration at the network, none withdrawn.
            assert!(!c.registrar.log.iter().any(|x| x == "REGISTER 0"));
        }
        lab.stop();
    }
}

#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn a_radio_that_never_settles_withdraws_one_line_and_blocks_nobody() {
    for late in 0..2 {
        let peer = late ^ 1;
        let mut lab = PairLab::first(peer);
        while !(lab.active(peer) && lab.free()) {
            lab.step();
        }
        lab.attach(late);
        lab.cells[late].refusals = 100;
        while !(lab.cells[late]
            .registrar
            .log
            .iter()
            .any(|x| x == "REGISTER 0")
            && lab.free())
        {
            lab.step();
            assert!(lab.active(peer) && !lab.active(late));
        }
        // The first attempt and three later ones, none of them written. The
        // fourth would come after the end of this 4 s grant.
        assert_eq!(lab.cells[late].refusals, 96);
        assert!(!lab.cells[late].cp.registered.contains(&true));
        for _ in 0..200 {
            lab.step();
            assert!(lab.active(peer) && lab.free());
        }
        lab.stop();
    }
}

/// Live 22.12, r3: "Network step 0 not sent Stale" in the opening plan, and
/// SIM2 came up 31 s later.
#[cfg(all(feature = "service", not(feature = "guest")))]
#[test]
#[ignore = "uses the production worker and an isolated test directory"]
fn an_opening_command_that_was_not_written_costs_no_registration_cycle() {
    use cp::Command::*;
    for late in 0..2 {
        for refused in [Network, Timestamp, Activity, Status] {
            let peer = late ^ 1;
            let mut lab = PairLab::first(peer);
            while !(lab.active(peer) && lab.free()) {
                lab.step();
            }
            lab.attach(late);
            lab.cells[late].refused = refused;
            lab.cells[late].refusals = 2;
            let began = Instant::now();
            while !lab.active(late) {
                lab.step();
                assert!(lab.active(peer));
            }
            assert!(began.elapsed() < Duration::from_secs(4));
            assert_eq!(lab.cells[late].refusals, 0);
            // Each command of the opening and of the grant exactly once.
            assert_eq!(
                lab.cells[late].written,
                [
                    Registration,
                    Network,
                    Timestamp,
                    Activity,
                    Status,
                    Access,
                    Access,
                    Status,
                    Registration
                ]
            );
            assert!(!lab.cells[late]
                .registrar
                .log
                .iter()
                .any(|x| x == "REGISTER 0"));
            lab.stop();
        }
    }
}

fn install_audio(path: &mut Routes, ports: &mut Ports) {
    if path.voice != media::Installation::Waiting || path.grant.is_none() {
        return;
    }
    let at = now();
    let Some(session) = path
        .lane
        .as_ref()
        .and_then(|l| l.network(at))
        .and_then(|n| n.session)
    else {
        return;
    };
    let installed = path.wire.with(|active| {
        let (reg, _) = active.signal.parts();
        let scope = active.signal.scope();
        let (_, view) = Published::accepted(reg, scope, session, at)?;
        Ok(ports.accepts_voice(view) && media::install_synthetic(ports, view, at).is_ok())
    });
    if installed == Ok(Some(true)) {
        path.voice = media::Installation::Installed;
    }
}

/// Calls need the common modem writer. Here it only keeps its journal, and
/// whatever would go to the circuit side of the modem fails the test.
mod calls {
    use super::*;
    use crate::api::{Action as Op, Command, Response};
    use crate::engine::Admission;
    use a22x_telephony::backend::{CallState, Id, State};
    use rt::service::dispatch::adapters;

    /// A cooperative other side of any call.
    fn peer(request: &str) -> Option<String> {
        let h = |name| adapters::sip::header(request, name);
        let body = match request.split(' ').next()? {
            "ACK" => return None,
            "INVITE" => {
                let offer = request.split_once("\r\n\r\n")?.1;
                adapters::voice::answer_sdp("2001:db8::2".parse().ok()?, 10, offer).ok()?
            }
            _ => String::new(),
        };
        let kind = if body.is_empty() {
            ""
        } else {
            "Contact: <sip:remote@[2001:db8::2]:5081>\r\nContent-Type: application/sdp\r\n"
        };
        let tag = if h("To").contains("tag=") {
            ""
        } else {
            ";tag=remote"
        };
        Some(format!(
            "SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\n{kind}Content-Length: {}\r\n\r\n{body}",
            h("Via"), h("From"), h("To"), h("Call-ID"), h("CSeq"), body.len()
        ))
    }

    struct Calls {
        lab: PairLab,
        plan: std::sync::Arc<live::DialPlan>,
    }

    impl Calls {
        /// The line which will have the conversation comes first.
        fn new(first: usize) -> Self {
            Self::lasting(first, 4)
        }

        /// `life` as in `PairLab`.
        fn lasting(first: usize, life: u32) -> Self {
            let owner = Binding {
                slot: rt::Slot::ALL[first],
                generation: 1,
            };
            let (io, _) = crate::transport::Transport::interface_fixture(owner);
            Self {
                lab: PairLab::lasting(first, Some(io), life),
                plan: Default::default(),
            }
        }

        fn until(&mut self, what: &str, done: impl Fn(&PairLab) -> bool) {
            let end = Instant::now() + Duration::from_secs(12);
            while !done(&self.lab) {
                assert!(
                    Instant::now() < end,
                    "never: {what}, network {:?}, modem {:?}",
                    self.lab.cells.each_ref().map(|c| &c.registrar.log),
                    self.lab.cells.each_ref().map(|c| &c.written)
                );
                self.lab.step();
                assert!(!self.lab.scheduler.queue().uncertain(), "in doubt: {what}");
            }
        }

        fn perform(&mut self, i: usize, action: Op) -> Admission {
            let owner = self.lab.cells[i].owner;
            let command = Command { owner, action };
            let work = &mut self.lab.work;
            work.perform(&mut self.lab.backend, command, false, true)
                .unwrap()
        }

        fn state(&self, id: Id) -> CallState {
            match self.lab.backend.object(id).unwrap().state {
                State::Call(state, _) => state,
                _ => panic!("no call"),
            }
        }

        /// A call of this line over its own registration.
        fn start(&mut self, i: usize) -> Id {
            self.lab.cells[i].registrar.peer = Some(peer);
            self.until("audio", |lab| {
                let c = &lab.cells[i];
                lab.active(i)
                    && c.path.voice == media::Installation::Installed
                    && lab.work.ims_voice_usable(c.owner) == Some(true)
            });
            let number = "+12025550123".into();
            let Admission::Done(Response::Path(_)) = self.perform(i, Op::CreateCall(number)) else {
                panic!("no draft")
            };
            let owner = self.lab.cells[i].owner;
            let list = self.lab.work.voice.list(&self.lab.backend, owner).unwrap();
            let id = *list.last().unwrap();
            let process = self.lab.work.ims_process_for(owner.slot).unwrap().unwrap();
            let home = a22x_profile_service::Home::new("00101").unwrap();
            let at = now();
            self.lab.work.volte_sample(
                process,
                Some((owner, 33)),
                at..at + 1_000_000_000,
                true,
                (home, &self.plan),
                None,
            );
            assert!(matches!(
                self.perform(i, Op::Start(id)),
                Admission::Await(_)
            ));
            id
        }

        fn talk(&mut self, i: usize) -> Id {
            let id = self.start(i);
            self.until("answer", |lab| {
                matches!(
                    lab.backend.object(id).unwrap().state,
                    State::Call(CallState::Active, _)
                )
            });
            id
        }

        fn end(mut self, i: usize, id: Id) {
            assert!(matches!(
                self.perform(i, Op::Hangup(id)),
                Admission::Await(_)
            ));
            self.until("BYE", |lab| {
                lab.cells[i].registrar.log.iter().any(|m| m == "BYE") && lab.free_of_calls()
            });
            assert_eq!(self.state(id), CallState::Ended);
            self.lab.stop();
        }
    }

    impl PairLab {
        /// `Client::drained` of the daemon.
        fn farewell(&mut self) {
            for c in &mut self.cells {
                let words = self.work.ims_farewell(c.owner.slot);
                if !words.is_empty() {
                    c.path.farewell(&words, &mut c.sim).unwrap();
                }
                c.registrar.poll();
            }
        }

        fn said(&self, i: usize, method: &str) -> usize {
            let log = &self.cells[i].registrar.log;
            log.iter().filter(|m| *m == method).count()
        }

        fn free_of_calls(&self) -> bool {
            self.scheduler.quiet() && !self.work.ims_voice_pending(&self.backend)
        }
    }

    /// LTE has just gone, 2G is there, and the client of the line has not
    /// ended yet. A Start waited for that client. Now it goes to the circuit
    /// side of the modem, whose port takes nothing in this laboratory.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_call_just_after_lte_goes_to_the_circuit_also_one_for_help() {
        const LTE: u32 = 1 << 14;
        const EDGE: u32 = 1 << 4;
        for i in [0, 1] {
            let mut c = Calls::new(i);
            c.until("voice", |lab| {
                let line = &lab.cells[i];
                lab.active(i)
                    && line.path.voice == media::Installation::Installed
                    && lab.work.ims_voice_usable(line.owner) == Some(true)
            });
            let owner = c.lab.cells[i].owner;
            let plan = c.plan.clone();
            let peer = c.lab.cells[i ^ 1].owner;
            for number in ["112", "110", "+12025550123"] {
                let create = Op::CreateCall(number.into());
                assert!(matches!(c.perform(i, create), Admission::Done(_)));
                let list = c.lab.work.voice.list(&c.lab.backend, owner).unwrap();
                let id = *list.last().unwrap();
                let mut tried = |circuit, access, ready| {
                    let lab = &mut c.lab;
                    let process = lab.work.ims_process_for(owner.slot).unwrap().unwrap();
                    lab.work.volte_clear();
                    let line = crate::service::ims_live::Offered {
                        at: now(),
                        ready,
                        cell: true,
                        radio: Some((owner, 33)),
                        circuit,
                        access,
                        numbering: (a22x_profile_service::Home::new("00101").unwrap(), &plan),
                    };
                    line.call(
                        (process, &lab.ports),
                        &lab.cells[i].path,
                        (&mut lab.work, &lab.backend, &lab.scheduler),
                        (true, &|| true),
                    )
                    .unwrap();
                    let start = Command {
                        owner,
                        action: Op::Start(id),
                    };
                    let result = lab.work.perform(&mut lab.backend, start, true, true);
                    assert!(result.is_err());
                    assert_eq!(lab.work.untouched_draft(&lab.backend), Some((owner, id)));
                    lab.work.start_stage
                };
                for (circuit, access) in [
                    (None, EDGE),
                    (Some(peer), EDGE),
                    (Some(owner), LTE),
                    (Some(owner), 0),
                ] {
                    assert_eq!(tried(circuit, access, false), "no line sample", "{number}");
                }
                // The client of SIM1 may still look ready there.
                for ready in [false, true] {
                    let stage = tried(Some(owner), EDGE, ready);
                    assert_eq!(stage, "circuit handoff", "{number}");
                }
                c.lab
                    .work
                    .refuse_untouched(&mut c.lab.backend, owner, id)
                    .unwrap();
            }
            c.lab.stop();
        }
    }

    /// The INVITE meets silence, or only the sign that somebody has it.
    fn mute(request: &str) -> Option<String> {
        (!request.starts_with("INVITE ")).then(|| peer(request))?
    }
    fn trying(request: &str) -> Option<String> {
        if !request.starts_with("INVITE ") {
            return peer(request);
        }
        let h = |name| adapters::sip::header(request, name);
        Some(format!(
            "SIP/2.0 100 Trying\r\nVia: {}\r\nFrom: {}\r\nTo: {}\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Length: 0\r\n\r\n",
            h("Via"), h("From"), h("To"), h("Call-ID"), h("CSeq")
        ))
    }

    impl Calls {
        /// One look of the client at a line without LTE.
        fn leave(&mut self, i: usize, older: Option<u64>, circuit: Option<Binding>) {
            let lab = &mut self.lab;
            let c = &lab.cells[i];
            crate::service::ims_live::leave_unanswered(
                &c.path,
                &mut lab.work,
                &lab.backend,
                c.owner,
                (older, circuit),
                now(),
            );
        }
    }

    /// Live 24.12, r8.2: the user dialed in the moment in which LTE went. The
    /// INVITE had no answer for 10 s and the call failed, next to a 2G which
    /// was there after 3 s.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_call_nobody_has_answered_before_lte_went_is_a_draft_again() {
        const EDGE: u32 = 1 << 4;
        for i in [0, 1] {
            let mut c = Calls::new(i);
            let id = c.start(i);
            c.lab.cells[i].registrar.peer = Some(mute);
            let owner = c.lab.cells[i].owner;
            c.until("INVITE", |lab| lab.cells[i].path.unanswered().is_some());
            let gone = now();
            // Too early, still on LTE, and no circuit domain on this line.
            c.leave(i, Some(gone), Some(owner));
            let peer = c.lab.cells[i ^ 1].owner;
            for (older, circuit) in [(None, Some(owner)), (Some(1), None), (Some(1), Some(peer))] {
                c.leave(i, older, circuit);
                c.lab.step();
                assert_eq!(c.state(id), CallState::Dialing);
            }
            let end = Instant::now() + Duration::from_secs(5);
            while c.lab.work.redial.is_none() {
                assert!(Instant::now() < end, "the call stays with the lost LTE");
                c.leave(i, Some(gone), Some(owner));
                c.lab.step();
            }
            assert!(now() - gone >= 2_000_000_000);
            assert_eq!(c.lab.work.redial, Some((owner, id)));
            assert_eq!(c.state(id), CallState::Draft);
            c.until("cleanup", |lab| {
                lab.scheduler.quiet() && lab.cells[i].path.initial_cs_clear()
            });
            assert_eq!(
                c.lab.work.untouched_draft(&c.lab.backend),
                Some((owner, id))
            );
            // Its only way is the circuit now, also with LTE back.
            let plan = c.plan.clone();
            for (ready, access) in [(false, EDGE), (true, 1 << 14)] {
                let lab = &mut c.lab;
                let process = lab.work.ims_process_for(owner.slot).unwrap().unwrap();
                lab.work.volte_clear();
                let line = crate::service::ims_live::Offered {
                    at: now(),
                    ready,
                    cell: true,
                    radio: Some((owner, 33)),
                    circuit: Some(owner),
                    access,
                    numbering: (a22x_profile_service::Home::new("00101").unwrap(), &plan),
                };
                line.call(
                    (process, &lab.ports),
                    &lab.cells[i].path,
                    (&mut lab.work, &lab.backend, &lab.scheduler),
                    (true, &|| true),
                )
                .unwrap();
                let start = Command {
                    owner,
                    action: Op::Start(id),
                };
                let result = lab.work.perform(&mut lab.backend, start, false, true);
                assert!(result.is_err());
                let stage = lab.work.start_stage;
                assert!(ready || stage == "circuit handoff", "{stage}");
                assert_ne!(stage, "IMS handoff");
            }
            assert_eq!(c.lab.said(i, "INVITE"), 1);
            c.lab.work.redial = None;
            c.lab
                .work
                .refuse_untouched(&mut c.lab.backend, owner, id)
                .unwrap();
            c.lab.stop();
        }
    }

    /// Somebody has the call: it can ring there. Only its own end ends it.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_call_which_the_network_has_is_never_dialed_a_second_time() {
        for hangup in [false, true] {
            let mut c = Calls::new(0);
            let id = c.start(0);
            c.lab.cells[0].registrar.peer = Some(if hangup { mute } else { trying });
            let owner = c.lab.cells[0].owner;
            c.until("INVITE", |lab| lab.said(0, "INVITE") > 0);
            if hangup {
                c.leave(0, Some(1), Some(owner));
                assert!(matches!(c.perform(0, Op::Hangup(id)), Admission::Await(_)));
            }
            let end = Instant::now() + Duration::from_secs(4);
            while Instant::now() < end {
                c.leave(0, Some(1), Some(owner));
                c.lab.step();
            }
            assert_eq!(c.lab.work.redial, None);
            assert_ne!(c.state(id), CallState::Draft);
            if hangup {
                assert_eq!(c.state(id), CallState::Ended);
            } else {
                assert!(c.lab.cells[0].path.unanswered().is_none());
                assert_eq!(c.state(id), CallState::Dialing);
            }
            // The other call would wait for its final answer.
            if hangup {
                c.lab.stop();
            }
        }
    }

    /// Live 23.12, r7.3: the modem writer refused one state of a call five
    /// times. The call could have gone on. Instead both lines went down and
    /// the service left with status 73.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_state_which_is_never_written_costs_neither_line_anything() {
        for i in 0..2 {
            let mut c = Calls::new(i);
            c.lab.attach(i ^ 1);
            c.until("both lines", |lab| lab.active(0) && lab.active(1));
            let workers = [0, 1].map(|n| c.lab.cells[n].worker);
            c.lab.cells[i].refused = cp::Command::CallList;
            c.lab.cells[i].refusals = usize::MAX;
            let id = c.talk(i);
            // Long enough for every repetition of the last state.
            let more = Instant::now() + Duration::from_secs(3);
            c.until("a while", |lab| {
                assert!(lab.active(0) && lab.active(1));
                Instant::now() > more
            });
            assert_eq!(c.state(id), CallState::Active);
            assert!(!c.lab.cells[i].written.contains(&cp::Command::CallList));
            assert!(usize::MAX - c.lab.cells[i].refusals >= 5);
            assert_eq!(workers, [0, 1].map(|n| c.lab.cells[n].worker));
            c.end(i, id);
        }
    }

    /// The other SIM registers during the conversation, and one of its
    /// commands is refused until its attempt is over.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_refused_command_of_one_line_leaves_the_conversation_of_the_other() {
        use cp::Command::*;
        for talks in 0..2 {
            for refused in [Registration, Network, Timestamp, Activity, Status, Access] {
                let late = talks ^ 1;
                let mut c = Calls::new(talks);
                let id = c.talk(talks);
                c.lab.attach(late);
                c.lab.cells[late].refused = refused;
                c.lab.cells[late].refusals = 100;
                let more = Instant::now() + Duration::from_secs(4);
                c.until("a while", |lab| {
                    assert!(lab.active(talks));
                    Instant::now() > more
                });
                assert!(c.lab.cells[late].refusals <= 96, "{refused:?}");
                assert_eq!(c.state(id), CallState::Active);
                c.end(talks, id);
            }
        }
    }

    impl Calls {
        /// The end of every turn in the daemon: `Client::pump`.
        fn contain(&mut self) {
            let lab = &mut self.lab;
            let drains = lab
                .work
                .ims_drain_failed(&mut lab.backend, &mut lab.scheduler);
            assert_eq!(drains, Ok(false));
            lab.farewell();
            for c in &mut lab.cells {
                let slot = c.owner.slot;
                if c.worker == 0
                    || lab.work.ims_writer_doubt()
                    || lab.work.ims_process_for(slot).unwrap().is_some()
                    || !lab.scheduler.quiet()
                    || !lab.work.ims_left_in_doubt(slot)
                {
                    continue;
                }
                let io = lab.work.io().unwrap();
                c.path
                    .abandon(c.owner, c.worker, io, &mut lab.ports)
                    .unwrap();
                assert!(c.path.take_access().is_some() && c.path.idle());
                c.worker = 0;
            }
        }

        fn endure(&mut self, what: &str, mut done: impl FnMut(&PairLab) -> bool) {
            let end = Instant::now() + Duration::from_secs(12);
            while !done(&self.lab) {
                assert!(
                    Instant::now() < end,
                    "never: {what}, modem {:?}",
                    self.lab.cells.each_ref().map(|c| &c.written)
                );
                self.lab.step();
                self.contain();
            }
        }
    }

    /// The modem never answers a command of a call. The call is lost, and only
    /// that. The next client of the line, which knows of the sound channel,
    /// can call again. A silent modem gets no client per second.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_silent_modem_costs_its_own_line_one_client() {
        use cp::Command::*;
        for i in 0..2 {
            for silent in [CallInfo, Activity, Channel, Media] {
                let other = i ^ 1;
                let mut c = Calls::new(i);
                c.lab.attach(other);
                c.until("both lines", |lab| lab.active(0) && lab.active(1));
                let worker = c.lab.cells[other].worker;
                c.lab.cells[i].silent = Some(silent);
                let id = c.start(i);
                c.endure("the end of one client", |lab| {
                    assert!(lab.active(other) && lab.cells[other].worker == worker);
                    lab.cells[i].worker == 0
                });
                assert_eq!(c.state(id), CallState::Ended, "{silent:?}");
                // Whoever was called hears of the end, once.
                assert_eq!(c.lab.said(i, "BYE"), c.lab.said(i, "INVITE"), "{silent:?}");
                let answered = matches!(silent, Channel | Media);
                assert_eq!(c.lab.said(i, "BYE"), usize::from(answered));
                let slot = c.lab.cells[i].owner.slot;
                assert!(c.lab.work.ims_pause(slot).is_some_and(|t| t > now()));
                // Nothing of it holds the common writer or the voice.
                c.lab.work.io().unwrap().journal_idle().unwrap();
                assert!(c.lab.free_of_calls() && c.lab.active(other));
                c.lab.scheduler.queue().fault().then(|| panic!("queue"));
                c.lab.cells[other].registrar.peer = Some(peer);
                c.lab.stop();
            }
        }
    }

    /// Live 25.12, r8.12: the start of a sound had no answer. The next client
    /// of that card never came to its first command, and the end of the sound
    /// which nobody could close kept both cards from every further call.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn after_a_sound_without_an_answer_both_cards_call_again() {
        for (i, stop, late) in [
            (0, false, false),
            (1, false, false),
            (0, true, false),
            (1, true, false),
            (0, false, true),
            (1, true, true),
        ] {
            let other = i ^ 1;
            let mut c = Calls::new(i);
            c.lab.limit += Duration::from_secs(90);
            c.lab.attach(other);
            c.until("both lines", |lab| lab.active(0) && lab.active(1));
            let id = if stop {
                let id = c.talk(i);
                c.lab.cells[i].silent = Some(cp::Command::Media);
                assert!(matches!(c.perform(i, Op::Hangup(id)), Admission::Await(_)));
                id
            } else {
                c.lab.cells[i].silent = Some(cp::Command::Media);
                c.start(i)
            };
            c.endure("the end of one client", |lab| lab.cells[i].worker == 0);
            assert_eq!(c.state(id), CallState::Ended);
            let lost = Instant::now();
            // The modem speaks again, as it did.
            c.lab.cells[i].silent = None;
            c.lab.cells[i].written.clear();
            let slot = c.lab.cells[i].owner.slot;
            while c.lab.work.ims_pause(slot).is_some_and(|t| t > now()) {
                c.lab.step();
                c.contain();
                std::thread::sleep(Duration::from_millis(20));
            }
            eprintln!(
                "pause {:?} owed {}",
                lost.elapsed(),
                c.lab.work.sound_keeps(slot)
            );
            // The answer comes at last, to nobody and to the next client.
            if late {
                c.lab.cells[i].answer(cp::Command::Media);
            }
            c.lab.attach(i);
            if late {
                c.lab.cells[i].answer(cp::Command::Media);
            }
            let again = Instant::now();
            while !(c.lab.active(i) && !c.lab.work.sound_keeps(slot)) {
                assert!(
                    again.elapsed() < Duration::from_secs(9),
                    "the next client: stage {} owed {} written {:?} declined {:?}",
                    c.lab.scheduler.stage(),
                    c.lab.work.sound_keeps(slot),
                    c.lab.cells[i].written,
                    c.lab.cells[i].path.declined,
                );
                c.lab.step();
                c.contain();
            }
            eprintln!(
                "back after {:?} {:?}",
                again.elapsed(),
                c.lab.cells[i].written
            );
            for n in [other, i] {
                let line = c.lab.cells[n].owner;
                c.lab.work.io().unwrap().fixture_line(line);
                let id = c.talk(n);
                assert_eq!(c.state(id), CallState::Active);
                assert!(matches!(c.perform(n, Op::Hangup(id)), Admission::Await(_)));
                c.until("the end", PairLab::free_of_calls);
            }
            c.lab.stop();
        }
    }

    const OFFER: &str = "v=0\r\no=- 100 1 IN IP6 2001:db8:7::9\r\ns=-\r\n\
        c=IN IP6 2001:db8:7::9\r\nt=0 0\r\nm=audio 4800 RTP/AVP 116 111\r\n\
        a=rtpmap:116 AMR-WB/16000\r\na=rtpmap:111 telephone-event/16000\r\na=sendrecv\r\n";

    /// Somebody calls this line. The number makes the call a new one.
    fn from_peer(method: &str, call: usize, sequence: u8, tag: &str, body: &str) -> String {
        let kind = if body.is_empty() {
            ""
        } else {
            "Content-Type: application/sdp\r\n"
        };
        let size = body.len();
        format!(
            "{method} sip:line@example.invalid SIP/2.0\r\n\
             Via: SIP/2.0/UDP [2001:db8::2];branch=z9hG4bKin{call}{method}\r\n\
             From: <sip:+12025550124@example.invalid>;tag=peer{call}\r\n\
             To: <sip:line@example.invalid>{tag}\r\n\
             Contact: <sip:peer@example.invalid>\r\nCall-ID: in{call}@example.invalid\r\n\
             CSeq: {sequence} {method}\r\nMax-Forwards: 70\r\n{kind}\
             Content-Length: {size}\r\n\r\n{body}"
        )
    }

    impl Calls {
        fn incoming(&self, i: usize) -> Option<Id> {
            let owner = self.lab.cells[i].owner;
            let mut all = self.lab.backend.objects();
            all.find(|o| {
                let State::Call(state, _) = o.state else {
                    return false;
                };
                o.owner == owner && matches!(state, CallState::Incoming | CallState::Waiting)
            })
            .map(|o| o.id)
        }

        fn ring(&mut self, i: usize, call: usize) -> Id {
            self.lab.cells[i]
                .registrar
                .request(&from_peer("INVITE", call, 1, "", OFFER));
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                if let Some(id) = self.incoming(i) {
                    return id;
                }
                assert!(
                    Instant::now() < end,
                    "no ring {:?}",
                    self.lab.cells[i].written
                );
                self.lab.step();
            }
        }

        /// The peer says ACK to each final answer, as it must.
        fn acknowledge(&mut self, i: usize, call: usize) {
            let r = &mut self.lab.cells[i].registrar;
            let id = format!("\r\nCall-ID: in{call}@");
            let ok = |r: &String| {
                !r.starts_with("SIP/2.0 1") && r.contains(&id) && r.contains("\r\nCSeq: 1 INVITE")
            };
            let Some(at) = r.responses.iter().position(ok) else {
                return;
            };
            let answer = r.responses.remove(at);
            let to = answer.lines().find(|l| l.starts_with("To: ")).unwrap();
            let tag = to.rfind(";tag=").map_or("", |at| &to[at..]).to_owned();
            let ack = from_peer("ACK", call, 1, &tag, "");
            // A refusal is acknowledged inside of its own transaction.
            r.request(&if answer.starts_with("SIP/2.0 2") {
                ack
            } else {
                ack.replacen(&format!("{call}ACK\r\n"), &format!("{call}INVITE\r\n"), 1)
            });
        }
    }

    /// Answered right after another call: the voice helper is started by the
    /// pickup and stands behind the end of the last one. The first packet is
    /// late or never comes. Never a debt, and both cards call again.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn an_answer_right_after_a_call_waits_for_its_voice_and_ends_honestly() {
        let never = Duration::MAX;
        let after = |ms| Duration::from_millis(ms);
        let mut call = 0;
        for first in 0..2 {
            for same in [true, false] {
                let i = if same { first } else { first ^ 1 };
                // No renewal within this time. One which meets an INVITE between
                // its 401 and its 200 ends that call, which is another matter.
                let mut c = Calls::lasting(first, 3600);
                c.lab.limit += Duration::from_secs(200);
                c.lab.attach(first ^ 1);
                c.until("both lines", |lab| lab.active(0) && lab.active(1));
                for (gap, late) in [
                    (0, after(0)),
                    (500, after(500)),
                    (1000, after(1000)),
                    (2000, after(2000)),
                    (0, after(4000)),
                    (0, never),
                ] {
                    let case = format!("{first} then {i}, {gap} ms, {late:?}");
                    let line = c.lab.cells[first].owner;
                    c.lab.work.io().unwrap().fixture_line(line);
                    let id = c.talk(first);
                    assert!(matches!(
                        c.perform(first, Op::Hangup(id)),
                        Admission::Await(_)
                    ));
                    c.until("the end", PairLab::free_of_calls);
                    let pause = Instant::now() + Duration::from_millis(gap);
                    while Instant::now() < pause {
                        c.lab.step();
                    }
                    call += 1;
                    let line = c.lab.cells[i].owner;
                    c.lab.work.io().unwrap().fixture_line(line);
                    c.lab.cells[i].speech = Some(late);
                    c.lab.cells[i].written.clear();
                    let id = c.ring(i, call);
                    assert!(matches!(c.perform(i, Op::Answer(id)), Admission::Await(_)));
                    let begin = Instant::now();
                    let done = if late == never {
                        CallState::Ended
                    } else {
                        CallState::Active
                    };
                    while c.state(id) != done {
                        assert!(
                            begin.elapsed() < Duration::from_secs(9),
                            "{case}: {:?} {:?}",
                            c.state(id),
                            c.lab.cells[i].written
                        );
                        c.lab.step();
                        c.contain();
                        c.acknowledge(i, call);
                    }
                    eprintln!("{case}: {done:?} after {:?}", begin.elapsed());
                    if late != never {
                        assert!(matches!(c.perform(i, Op::Hangup(id)), Admission::Await(_)));
                    }
                    c.lab.cells[i].speech = None;
                    c.endure("no call and no debt", |lab| {
                        lab.free_of_calls() && !lab.work.sound_keeps(line.slot)
                            || lab.cells[i].worker == 0
                    });
                    let slot = line.slot;
                    while c.lab.cells[i].worker == 0 {
                        c.lab.step();
                        c.contain();
                        if c.lab.work.ims_pause(slot).is_none_or(|t| t <= now()) {
                            c.lab.attach(i);
                        }
                    }
                    c.endure("both lines again", |lab| {
                        lab.active(0) && lab.active(1) && !lab.work.sound_keeps(slot)
                    });
                    let closed = |c: &cp::Command| *c == cp::Command::Channel;
                    assert!(c.lab.cells[i].written.iter().any(closed), "{case}");
                    eprintln!("{case}: over after {:?}", begin.elapsed());
                }
                for n in [i, i ^ 1] {
                    let line = c.lab.cells[n].owner;
                    c.lab.work.io().unwrap().fixture_line(line);
                    let id = c.talk(n);
                    assert!(matches!(c.perform(n, Op::Hangup(id)), Admission::Await(_)));
                    c.until("the end", PairLab::free_of_calls);
                }
                c.lab.stop();
            }
        }
    }

    /// Somebody calls while an outgoing call still waits for its voice helper,
    /// which comes in time or never. On the same SIM the caller hears busy. A
    /// caller on the other SIM rings, and the unanswered call ends for that, as
    /// without the wait. Its sound never begins, and both cards call again.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_caller_during_the_wait_for_the_voice_disturbs_neither_call() {
        let mut call = 100;
        for i in 0..2 {
            for rings in [i, i ^ 1] {
                for (refusals, starts) in [(20, true), (90, false)] {
                    call += 1;
                    let case = format!("{i}, {rings} rings, {starts}");
                    let mut c = Calls::new(i);
                    c.lab.limit += Duration::from_secs(60);
                    c.lab.attach(i ^ 1);
                    c.until("both lines", |lab| lab.active(0) && lab.active(1));
                    c.lab.cells[i].refused = cp::Command::Media;
                    c.lab.cells[i].refusals = refusals;
                    let id = c.start(i);
                    c.until("the wait", |lab| lab.cells[i].refusals < refusals - 2);
                    let begin = Instant::now();
                    c.lab.cells[rings]
                        .registrar
                        .request(&from_peer("INVITE", call, 1, "", OFFER));
                    let mut said = None;
                    let starts = starts && rings == i;
                    let end = if starts {
                        CallState::Active
                    } else {
                        CallState::Ended
                    };
                    while c.state(id) != end || said.is_none() {
                        assert!(
                            begin.elapsed() < Duration::from_secs(9),
                            "{case}: {:?} {said:?}",
                            c.state(id)
                        );
                        c.lab.step();
                        c.lab.work.settle_lines(&mut c.lab.backend);
                        c.contain();
                        let own = format!("\r\nCall-ID: in{call}@");
                        let mut all = c.lab.cells[rings].registrar.responses.iter();
                        said = all
                            .rfind(|r| r.contains(&own) && !r.starts_with("SIP/2.0 100"))
                            .map(|r| r[8..11].to_owned());
                    }
                    eprintln!("{case}: {said:?}, {end:?} after {:?}", begin.elapsed());
                    assert_eq!(
                        said.as_deref(),
                        Some(if rings == i { "486" } else { "180" })
                    );
                    assert_eq!(c.incoming(rings).is_some(), rings != i, "{case}");
                    assert_eq!(c.lab.cells[i].starts, usize::from(starts), "{case}");
                    for n in [i, rings] {
                        assert!(c.lab.cells[n].worker != 0, "{case}");
                    }
                    if starts {
                        assert!(matches!(c.perform(i, Op::Hangup(id)), Admission::Await(_)));
                        c.endure("the end of the call", |lab| {
                            let state = &lab.backend.object(id).unwrap().state;
                            matches!(state, State::Call(CallState::Ended, _))
                        });
                    }
                    if let Some(caller) = c.incoming(rings) {
                        let line = c.lab.cells[rings].owner;
                        c.lab.work.io().unwrap().fixture_line(line);
                        let refuse = c.perform(rings, Op::Hangup(caller));
                        assert!(matches!(refuse, Admission::Await(_)), "{case}");
                    }
                    let over = Instant::now();
                    while !c.lab.free_of_calls() {
                        let states: Vec<_> = (c.lab.backend.objects())
                            .map(|o| (o.owner.slot, format!("{:?}", o.state)))
                            .collect();
                        let r = &c.lab.cells[rings].registrar;
                        assert!(
                            over.elapsed() < Duration::from_secs(5),
                            "{case}: {states:?} {:?} {:?} {:?} {}",
                            r.log,
                            r.responses.iter().map(|r| &r[8..11]).collect::<Vec<_>>(),
                            c.lab
                                .cells
                                .each_ref()
                                .map(|c| (&c.path.declined, &c.written)),
                            c.lab.scheduler.stage(),
                        );
                        c.lab.step();
                        c.lab.work.settle_lines(&mut c.lab.backend);
                        c.contain();
                        c.acknowledge(rings, call);
                    }
                    assert_eq!(c.lab.cells[i].starts, usize::from(starts), "{case}");
                    c.lab.cells[i].refusals = 0;
                    for n in [i, i ^ 1] {
                        let owner = c.lab.cells[n].owner;
                        assert!(!c.lab.work.sound_keeps(owner.slot), "{case}");
                        c.lab.work.io().unwrap().fixture_line(owner);
                        let id = c.talk(n);
                        assert!(matches!(c.perform(n, Op::Hangup(id)), Admission::Await(_)));
                        c.until("the end", PairLab::free_of_calls);
                    }
                    c.lab.stop();
                }
            }
        }
    }

    /// Live 25.12, r8.12: the modem had accepted the start, on the port of the
    /// other SIM as always, and no packet came. That is no doubt and no debt:
    /// with a voice the call goes on, without one it ends in the usual way,
    /// and the client of the line stays.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn an_accepted_start_without_a_packet_costs_no_client() {
        let after = Duration::from_millis;
        let mut call = 200;
        for i in 0..2 {
            for (rings, late, goes_on) in [
                (false, after(0), true),
                (false, Duration::MAX, true),
                (true, after(0), true),
                (true, after(3000), true),
                (true, Duration::MAX, false),
            ] {
                call += 1;
                let case = format!("{i}, rings {rings}, {late:?}");
                let mut c = Calls::new(i);
                c.lab.limit += Duration::from_secs(60);
                c.lab.attach(i ^ 1);
                c.until("both lines", |lab| lab.active(0) && lab.active(1));
                let workers = c.lab.cells.each_ref().map(|c| c.worker);
                c.lab.cells[i].voice = Some(late);
                let begin = Instant::now();
                let id = if rings {
                    let id = c.ring(i, call);
                    assert!(matches!(c.perform(i, Op::Answer(id)), Admission::Await(_)));
                    id
                } else {
                    c.start(i)
                };
                let end = if goes_on {
                    CallState::Active
                } else {
                    CallState::Ended
                };
                while c.state(id) != end {
                    assert!(
                        begin.elapsed() < Duration::from_secs(9),
                        "{case}: {:?}",
                        c.state(id)
                    );
                    c.lab.step();
                    c.acknowledge(i, call);
                }
                eprintln!("{case}: {end:?} after {:?}", begin.elapsed());
                if goes_on {
                    assert!(matches!(c.perform(i, Op::Hangup(id)), Admission::Await(_)));
                }
                c.until("nothing left", PairLab::free_of_calls);
                c.lab.cells[i].voice = None;
                for n in [i ^ 1, i] {
                    let owner = c.lab.cells[n].owner;
                    assert!(!c.lab.work.sound_keeps(owner.slot), "{case}");
                    c.lab.work.io().unwrap().fixture_line(owner);
                    let id = c.talk(n);
                    assert!(matches!(c.perform(n, Op::Hangup(id)), Admission::Await(_)));
                    c.until("the end", PairLab::free_of_calls);
                }
                assert_eq!(c.lab.cells.each_ref().map(|c| c.worker), workers, "{case}");
                c.lab.stop();
            }
        }
    }

    /// One line never gets an answer again, whoever asks. It keeps itself from
    /// calls for a while, and the other card for some seconds only.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_sound_which_is_never_closed_does_not_keep_the_other_card() {
        for i in 0..2 {
            let other = i ^ 1;
            let mut c = Calls::new(i);
            c.lab.limit += Duration::from_secs(90);
            c.lab.attach(other);
            c.until("both lines", |lab| lab.active(0) && lab.active(1));
            c.lab.cells[i].silent = Some(cp::Command::Media);
            c.start(i);
            c.endure("the end of one client", |lab| lab.cells[i].worker == 0);
            let (mine, peer) = (c.lab.cells[i].owner.slot, c.lab.cells[other].owner.slot);
            let lost = Instant::now();
            let mut clients = 0;
            let mut watch = |c: &mut Calls| {
                for slot in [mine, peer] {
                    c.lab.work.watch_sound(slot, false, now());
                }
                // It knows its cell, which the daemon asks it for.
                if c.lab.work.asks(now()) {
                    c.lab.work.asked(now());
                    c.lab.work.heard_ns = now();
                }
                let pause = c.lab.work.ims_pause(mine);
                if c.lab.cells[i].worker == 0 && pause.is_none_or(|t| t <= now()) {
                    c.lab.attach(i);
                    clients += 1;
                }
                c.lab.step();
                c.contain();
            };
            while c.lab.work.sound_keeps(peer) {
                assert!(lost.elapsed() < Duration::from_secs(8));
                watch(&mut c);
            }
            assert!(lost.elapsed() > Duration::from_secs(5));
            // Its own calls still wait, and no one asks the modem every second.
            assert!(c.lab.work.sound_keeps(mine));
            let more = Instant::now() + Duration::from_secs(4);
            while Instant::now() < more {
                watch(&mut c);
            }
            assert_eq!(clients, 1);
            let line = c.lab.cells[other].owner;
            c.lab.work.io().unwrap().fixture_line(line);
            let id = c.talk(other);
            assert_eq!(c.state(id), CallState::Active);
            c.lab.stop();
        }
    }

    /// Whether a write reached the one modem of both SIMs is not known. That
    /// ends in a new service, but not in the middle of a call of the other
    /// SIM, unless someone asks for something which cannot be sent any more.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_doubt_about_the_modem_itself_waits_for_the_end_of_a_call() {
        for talks in 0..2 {
            let late = talks ^ 1;
            let mut c = Calls::new(talks);
            let id = c.talk(talks);
            c.lab.attach(late);
            c.lab.cells[late].lost = Some(cp::Command::Network);
            c.endure("the lost write", |lab| lab.cells[late].lost.is_none());
            // What the claim of that command does in the daemon.
            c.lab.work.io().unwrap().unknown();
            let more = Instant::now() + Duration::from_secs(3);
            c.endure("a while", |lab| {
                assert!(lab.active(talks) && !lab.active(late));
                Instant::now() > more
            });
            assert_eq!(c.state(id), CallState::Active);
            if talks == 0 {
                // The user hangs up, which cannot be written any more.
                let owner = c.lab.cells[talks].owner;
                let action = Op::Hangup(id);
                let hangup = Command { owner, action };
                let lab = &mut c.lab;
                let asked = lab.work.perform(&mut lab.backend, hangup, false, true);
                assert_eq!(asked.err(), Some(Error::InProgress));
            } else {
                // Or the other side does.
                c.lab.cells[talks].registrar.hang_up();
                let end = Instant::now() + Duration::from_secs(12);
                while c.state(id) != CallState::Ended {
                    assert!(Instant::now() < end, "no end of the call");
                    c.lab.step();
                }
            }
            let lab = &mut c.lab;
            // Both workers end, and then the service.
            let end = Instant::now() + Duration::from_secs(12);
            loop {
                assert!(Instant::now() < end);
                let drains = lab
                    .work
                    .ims_drain_failed(&mut lab.backend, &mut lab.scheduler);
                lab.farewell();
                match drains {
                    Ok(drains) => assert!(drains),
                    Err(error) => break assert_eq!(error, Error::Aborted),
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(c.state(id), CallState::Ended);
            // Our word if we end it, none to a side which has hung up.
            assert_eq!(c.lab.said(talks, "BYE"), usize::from(talks == 0));
        }
    }

    /// An ordinary stop of the service, as for an update. Nobody stays in a
    /// silent conversation.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_service_which_is_stopped_ends_its_call_at_the_network() {
        for i in 0..2 {
            let mut c = Calls::new(i);
            let id = c.talk(i);
            assert_eq!(c.lab.said(i, "BYE"), 0);
            // `Manager::calls_end_first`.
            assert!(c.lab.work.end_ims_calls(&mut c.lab.backend));
            c.until("the end of the call", PairLab::free_of_calls);
            assert_eq!(c.lab.said(i, "BYE"), 1);
            assert!(!c.lab.work.end_ims_calls(&mut c.lab.backend));
            c.lab.stop();
            assert_eq!(c.lab.said(i, "BYE"), 1);
            assert_eq!(c.state(id), CallState::Ended);
        }
    }

    /// Nobody answers the BYE. The service leaves all the same, and within the
    /// time which `Manager::calls_end_first` gives to the call.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_silent_network_does_not_keep_the_service() {
        for i in 0..2 {
            let mut c = Calls::new(i);
            let id = c.talk(i);
            c.lab.cells[i].registrar.peer = Some(|_| None);
            let asked = Instant::now();
            assert!(c.lab.work.end_ims_calls(&mut c.lab.backend));
            c.until("the end of the call", PairLab::free_of_calls);
            assert!(asked.elapsed() < Duration::from_millis(2_500));
            assert_eq!(c.lab.said(i, "BYE"), 1);
            assert_eq!(c.state(id), CallState::Ended);
            c.lab.stop();
        }
    }

    /// The card of a line is pulled out of its own call, in any phase of it.
    /// The call ends with it. The other SIM keeps its registration, may write
    /// to the modem and has the sound to itself. Before, one such card stopped
    /// the writer of both until the service started anew.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_card_pulled_out_of_its_call_leaves_the_other_line_alone() {
        for i in 0..2 {
            for talks in [false, true] {
                let other = i ^ 1;
                let mut c = Calls::new(i);
                c.lab.attach(other);
                c.until("both lines", |lab| lab.active(0) && lab.active(1));
                let worker = c.lab.cells[other].worker;
                let id = if talks { c.talk(i) } else { c.start(i) };
                let owner = c.lab.cells[i].owner;

                // As Manager::update_lines does it.
                c.lab.work.ims_ussd_line(owner).unwrap();
                c.lab.cells[i].path.interrupt(owner).unwrap();
                c.lab.work.interrupt(&mut c.lab.backend, owner).unwrap();
                let gone = Telephony {
                    owner: Binding {
                        generation: owner.generation + 1,
                        ..owner
                    },
                    state: LineState::Absent,
                };
                c.lab.backend.update_line(gone).unwrap();
                assert_eq!(c.lab.work.io().unwrap().ready(), Ok(()), "talks={talks}");

                c.endure("the end of its client", |lab| {
                    assert!(lab.active(other) && lab.cells[other].worker == worker);
                    !lab.work.writer_stopped() && lab.cells[i].worker == 0
                });
                assert!(c.lab.backend.object(id).is_err());
                c.lab.work.io().unwrap().journal_idle().unwrap();
                assert!(c.lab.free_of_calls());
                assert!(c.lab.work.voice.uncertain().is_none());
                // The other SIM can call now.
                let line = c.lab.cells[other].owner;
                c.lab.work.io().unwrap().fixture_line(line);
                let next = c.talk(other);
                c.end(other, next);
            }
        }
    }

    /// The same while the other SIM registers next to a conversation.
    #[test]
    #[ignore = "uses the production worker and an isolated test directory"]
    fn a_doubt_of_one_line_leaves_the_conversation_of_the_other() {
        use cp::Command::*;
        for talks in 0..2 {
            for silent in [Registration, Network, Timestamp, Activity] {
                let late = talks ^ 1;
                let mut c = Calls::new(talks);
                let id = c.talk(talks);
                let worker = c.lab.cells[talks].worker;
                c.lab.attach(late);
                c.lab.cells[late].silent = Some(silent);
                c.endure("the end of one client", |lab| {
                    assert!(lab.active(talks) && lab.cells[talks].worker == worker);
                    lab.cells[late].worker == 0
                });
                let more = Instant::now() + Duration::from_secs(2);
                c.endure("a while", |lab| {
                    assert!(lab.active(talks));
                    Instant::now() > more
                });
                assert_eq!(c.state(id), CallState::Active, "{silent:?}");
                c.end(talks, id);
            }
        }
    }
}
