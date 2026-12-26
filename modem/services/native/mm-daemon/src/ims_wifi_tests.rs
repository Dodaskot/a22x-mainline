// SPDX-License-Identifier: GPL-2.0-or-later
//! Two SIMs with their own operators, NetworkManager's replies and a clock.
//! Only the cellular side is a plain observation.
use super::*;
use a22x_ims_access::{
    lab::Numbers,
    swu::{
        lab::{Operator, Pinned, Quirk, Sim, NAME},
        Distrust,
    },
};
use a22x_wifi_line::lab::{Fake, GOOD};
use std::{cell::RefCell, collections::HashSet, fs};

const MS: u64 = 1_000_000;

struct Answered(Option<Result<Vec<IpAddr>, Failure>>);

impl Names for Answered {
    fn fd(&self) -> Option<RawFd> {
        None
    }
    fn deadline(&self) -> u64 {
        0
    }
    fn poll(&mut self, _: u64) -> Option<Result<Vec<IpAddr>, Failure>> {
        self.0.take()
    }
}

struct Lab {
    sims: [Sim; 2],
    operators: [Operator; 2],
    /// Whose path is opened next, and how often each was.
    opening: usize,
    opened: [u32; 2],
    index: u32,
    serial: u32,
    asked: Vec<u32>,
    lookups: RefCell<Vec<String>>,
    resolved: Result<Vec<IpAddr>, Failure>,
    anchors: bool,
    asking: HashSet<usize>,
    terms: Terms,
    /// Which operators have no certificate.
    eap: [bool; 2],
}

impl Host for Lab {
    fn send(&mut self, _: Message) -> Option<u32> {
        self.serial += 1;
        self.asked.push(self.serial);
        Some(self.serial)
    }
    fn index(&mut self, interface: &str) -> Option<NonZeroU32> {
        assert_eq!(interface, "wlan2");
        NonZeroU32::new(self.index)
    }
}

impl World for Lab {
    fn modem(&mut self, owner: Binding, run: &mut dyn FnMut(&mut dyn Modem)) {
        let i = owner.slot as usize;
        self.asking.insert(i);
        self.opening = i;
        run(&mut self.sims[i]);
    }
    fn names(&mut self, name: &str, link: &Uplink, _: u64) -> Box<dyn Names> {
        assert_eq!(link.link.servers.len(), 3);
        self.lookups.borrow_mut().push(name.into());
        Box::new(Answered(Some(self.resolved.clone())))
    }
    fn outer(&mut self, index: NonZeroU32, gateway: IpAddr) -> io::Result<Box<dyn Outer>> {
        assert_eq!(index.get(), self.index);
        assert_eq!(gateway, self.resolved.as_ref().unwrap()[0]);
        // Only one line of a test may be without cellular IMS at a time.
        let i = self.opening;
        self.opened[i] += 1;
        Ok(self.operators[i].gateway.link())
    }
    fn entropy(&mut self) -> io::Result<Box<dyn Entropy>> {
        Ok(Box::new(Numbers(17 + u64::from(self.opened[0]))))
    }
    fn trust(&mut self) -> io::Result<Rc<dyn Trust>> {
        if self.anchors {
            Ok(Rc::new(Pinned))
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
    fn terms(&mut self, owner: Binding, home: Home) -> Option<Terms> {
        assert_eq!(home.as_str(), "00101");
        let mut terms = self.terms.clone();
        if self.eap[owner.slot as usize] {
            terms.basis = Basis::Eap;
        }
        Some(terms)
    }
}

pub(in crate::service) struct Phone {
    provider: Provider,
    lab: Lab,
    cuts: [Option<Cut>; 2],
    calls: Calls,
    wifi: Fake,
    now: u64,
    dir: PathBuf,
    /// Every new state of each line.
    told: [Vec<String>; 2],
    /// The clients of the bench, and how long each has been there.
    #[cfg_attr(not(feature = "swu"), allow(dead_code))]
    guests: [Option<(Guest, u32)>; 2],
    /// The operator of the line forgets the former path once it is gone.
    #[cfg_attr(not(feature = "swu"), allow(dead_code))]
    renew: [bool; 2],
    /// Milliseconds in a turn without a path.
    pace: u64,
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata("/proc/self").unwrap().uid()
}

fn owner(slot: Slot) -> Binding {
    Binding {
        slot,
        generation: 3,
    }
}

/// A line whose cellular client has a registration.
fn cellular(slot: Slot) -> Cut {
    Cut {
        view: View {
            owner: owner(slot),
            state: LineState::Home,
        },
        home: Some(Home::new("00101").unwrap()),
        process: Some(Process {
            owner: owner(slot),
            worker: 7,
            phase: a22x_ims_runtime::Phase::Running,
            ready: true,
            registered: true,
            registration: Some(11),
        }),
        running: Some((owner(slot), 7)),
        idle: false,
        flight: false,
        barred: false,
        packet: true,
        waits: None,
    }
}

/// The user has switched the radio off, and nothing is left of the client.
fn flight(slot: Slot) -> Cut {
    Cut {
        view: View {
            owner: owner(slot),
            state: LineState::Searching,
        },
        process: None,
        running: None,
        idle: true,
        flight: true,
        packet: false,
        ..cellular(slot)
    }
}

impl Phone {
    fn new(name: &str, quirk: Quirk) -> Self {
        Self::at(name, quirk, Slot::One)
    }

    /// The card which both operators of this laboratory know is in slot.
    fn at(name: &str, quirk: Quirk, slot: Slot) -> Self {
        let name = format!("a22x-wifi-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir(&dir).unwrap();
        let mut sims = [Sim::new(), Sim::new()];
        sims[other(slot) as usize].card.imsi = "001010123456780";
        Self {
            provider: Provider::new(dir.clone(), uid(), NonZeroU64::MIN, Attempts::Needed),
            lab: Lab {
                sims,
                operators: [quirk; 2].map(Operator::new),
                opening: 0,
                opened: [0; 2],
                index: 4,
                serial: 0,
                asked: Vec::new(),
                lookups: RefCell::default(),
                resolved: Ok(vec!["198.51.100.7".parse().unwrap()]),
                anchors: true,
                asking: HashSet::new(),
                terms: Terms {
                    name: NAME.into(),
                    apn: "ims".into(),
                    opaque: false,
                    versions: Versions::Six,
                    proxies: None,
                    groups: vec![14, 15, 16],
                    basis: Basis::Certificate,
                },
                eap: [false; 2],
            },
            cuts: Slot::ALL.map(|s| Some(cellular(s))),
            calls: Calls::Idle,
            wifi: GOOD,
            now: 1000 * MS,
            dir,
            told: Default::default(),
            guests: [None, None],
            renew: [false; 2],
            pace: 100,
        }
    }

    fn step(&mut self) {
        let busy = Slot::ALL.into_iter().any(|s| self.provider.holds(s));
        self.now += if busy { 10 } else { self.pace } * MS;
        for serial in std::mem::take(&mut self.lab.asked) {
            let reply = self.wifi.reply(serial);
            assert!(self.provider.reply(&reply, self.now, &mut self.lab));
        }
        let clock = Clock {
            boot_ns: self.now,
            mono_ns: self.now,
        };
        // The one line which could open a path in this turn.
        let opens = |c: &Cut| {
            let owner = c.view.owner;
            let choice = self.provider.choice(owner).map(|c| c.0);
            c.idle && !self.provider.holds(owner.slot) && choice != Some(Choice::Off)
        };
        let free = self.cuts.iter().position(|c| c.as_ref().is_some_and(opens));
        self.lab.opening = free.unwrap_or(9);
        self.provider
            .turn(clock, &self.cuts, self.calls, &mut self.lab)
            .unwrap();
        for operator in &mut self.lab.operators {
            operator.poll();
        }
        for slot in Slot::ALL {
            let label = self.provider.state(slot).label();
            let told = &mut self.told[slot as usize];
            if told.last() != Some(&label) {
                told.push(label);
            }
        }
    }

    fn run(&mut self, seconds: u64) {
        let end = self.now + seconds * SECOND;
        while self.now < end {
            self.step();
        }
    }

    fn allow(&mut self, slot: Slot, allow: bool) {
        self.choose(slot, if allow { Choice::Allowed } else { Choice::Off });
    }

    fn choose(&mut self, slot: Slot, choice: Choice) {
        self.step();
        assert!(self.provider.choose(owner(slot), choice));
        self.run(1);
        let (now, _) = self.provider.choice(owner(slot)).unwrap();
        assert_eq!(now, choice);
    }

    fn state(&self, slot: Slot) -> State {
        self.provider.state(slot)
    }
}

/// For the bench of the service, see line_status_lab.rs.
#[cfg(feature = "swu")]
impl Phone {
    /// As in the service: an attempt only for a choice of the user.
    pub(in crate::service) fn bench() -> Self {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut this = Self::new(&format!("bench{n}"), Quirk::None);
        let dir = this.dir.clone();
        this.provider = Provider::new(dir, uid(), NonZeroU64::MIN, Attempts::Asked);
        // Slow enough for a person who reads the screen.
        this.pace = 25;
        this
    }

    /// The cards of the bench, which can also leave.
    pub(in crate::service) fn turn(&mut self, owners: [Option<Binding>; 2], calling: bool) {
        self.calls = if calling { Calls::Busy } else { Calls::Idle };
        for slot in Slot::ALL {
            let i = slot as usize;
            let old = self.cuts[i];
            if old.map(|c| c.view.owner) != owners[i] {
                let away = old.is_some_and(|c| c.idle);
                self.cuts[i] = owners[i].map(|owner| Self::cut(owner, away));
            }
        }
        for slot in Slot::ALL {
            let i = slot as usize;
            if self.renew[i] && !self.provider.holds(slot) {
                self.renew[i] = false;
                self.lab.operators[i] = Operator::new(Quirk::None);
            }
        }
        self.step();
        for slot in Slot::ALL {
            self.serve(slot);
        }
    }

    /// A client which registers after a moment and withdraws when asked.
    fn serve(&mut self, slot: Slot) {
        let i = slot as usize;
        if let Some(offer) = self.provider.offer(slot) {
            let (air, net) = (offer.air, Some(offer.net));
            self.guests[i] = Some((Guest { air, net }, 0));
        }
        let Some((guest, turns)) = &mut self.guests[i] else {
            return;
        };
        *turns += 1;
        let mut air = guest.air.borrow_mut();
        if air.serves() {
            air.registered = *turns > 60;
        } else {
            guest.net = None;
            (air.registered, air.gone) = (false, true);
            drop(air);
            self.guests[i] = None;
            // Its ePDG knows one path only. The next one begins anew.
            self.renew[i] = true;
        }
    }

    /// The time of the provider and when this line tries again.
    pub(in crate::service) fn next_try(&self, slot: Slot) -> (u64, Option<u64>) {
        (self.now, self.provider.next_try(slot))
    }

    /// Another card, which neither operator knows.
    pub(in crate::service) fn replace_card(&mut self, slot: Slot) {
        self.lab.sims[slot as usize].card.imsi = "001010000000001";
    }

    fn cut(owner: Binding, away: bool) -> Cut {
        let mut cut = if away {
            flight(owner.slot)
        } else {
            cellular(owner.slot)
        };
        cut.view.owner = owner;
        if let Some(process) = &mut cut.process {
            process.owner = owner;
        }
        if let Some((of, _)) = &mut cut.running {
            *of = owner;
        }
        cut
    }

    pub(in crate::service) fn choice(
        &self,
        owner: Binding,
    ) -> Option<(Choice, String, &'static str)> {
        let (choice, state) = self.provider.choice(owner)?;
        Some((choice, state.label(), self.provider.proof(owner.slot)))
    }

    pub(in crate::service) fn roaming(&self, owner: Binding) -> bool {
        self.provider.roaming(owner)
    }

    pub(in crate::service) fn first(&self, owner: Binding) -> bool {
        self.provider.first(owner)
    }

    pub(in crate::service) fn ask_first(&mut self, owner: Binding, on: bool) -> bool {
        self.provider.choose_first(owner, on)
    }

    pub(in crate::service) fn ask_roaming(&mut self, owner: Binding, on: bool) -> bool {
        self.provider.choose_roaming(owner, on)
    }

    pub(in crate::service) fn over(&self, slot: Slot) -> (bool, bool) {
        (self.provider.registered(slot), self.provider.call(slot))
    }

    pub(in crate::service) fn ask(&mut self, owner: Binding, choice: Choice) -> bool {
        self.provider.choose(owner, choice)
    }

    pub(in crate::service) fn word(&mut self, slot: Slot, word: &str) -> bool {
        let i = slot as usize;
        let mut operator = Operator::new(match word {
            "not-allowed" => Quirk::NotAllowed,
            "subscriber" => Quirk::EapFailure,
            _ => Quirk::None,
        });
        match word {
            "abroad" | "abroad-away" => {
                let owner = self.cuts[i].map(|c| c.view.owner);
                self.cuts[i] = owner.map(|o| Self::cut(o, word == "abroad-away"));
                if let Some(cut) = &mut self.cuts[i] {
                    cut.view.state = LineState::Roaming;
                    // VoLTE is switched off, not the radio.
                    (cut.barred, cut.flight) = (cut.flight, false);
                }
                return true;
            }
            // Somebody in the session carries sound, so a line stays.
            "sound" => {
                self.provider.sound = true;
                return true;
            }
            "net-closes" => {
                self.lab.operators[i].gateway.delete();
                return true;
            }
            "wifi-off" | "portal" | "wifi-on" => {
                self.wifi = Fake {
                    state: if word == "wifi-off" { 30 } else { 100 },
                    connectivity: if word == "portal" { [2, 2] } else { [4, 0] },
                    ..GOOD
                };
                if let Some(observer) = &mut self.provider.observer {
                    observer.refresh_by(self.now);
                }
                return true;
            }
            "away" | "home" => {
                let owner = self.cuts[i].map(|c| c.view.owner);
                self.cuts[i] = owner.map(|o| Self::cut(o, word == "away"));
                return true;
            }
            "no-certificate" => operator.gateway.eap_only = true,
            "sip-403" => operator.registrar.refuse = Some(403),
            "silent-name" => self.lab.resolved = Err(Failure::Silent),
            "good" => self.lab.resolved = Ok(vec!["198.51.100.7".parse().unwrap()]),
            "not-allowed" | "subscriber" => {}
            _ => return false,
        }
        self.lab.eap[i] = word == "no-certificate";
        self.lab.operators[i] = operator;
        true
    }
}

fn other(slot: Slot) -> Slot {
    Slot::ALL[1 - slot as usize]
}

fn quiet(p: &Phone, slot: Slot) {
    let i = slot as usize;
    assert_eq!(
        (p.lab.opened[i], p.lab.operators[i].gateway.handled),
        (0, 0)
    );
    assert!(p.lab.operators[i].registrar.log.is_empty());
    assert_eq!(p.lab.sims[i].line.reports, 0);
    assert!(!p.provider.holds(slot) && p.state(slot) == State::Off);
}

/// The acceptance case: no mobile network, Wi-Fi on.
#[test]
fn in_flight_mode_an_allowed_line_reaches_its_registrar() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("flight{i}"), Quirk::None, slot);
        p.allow(slot, true);
        assert_eq!(p.state(slot), State::Cellular);
        assert_eq!(p.lab.opened, [0, 0]);
        p.cuts[i] = Some(flight(slot));
        p.run(20);
        let expected = [
            "off",
            "no-wifi",
            "cellular",
            "looking",
            "connecting",
            "connected",
            "proven",
        ];
        assert_eq!(p.told[i][..7], expected, "{:?}", p.told[i]);
        assert_eq!(p.lab.lookups.borrow()[..], [NAME]);
        let operator = &p.lab.operators[i];
        assert_eq!(
            operator.registrar.log,
            ["REGISTER 3600", "REGISTER 0"],
            "a registration without media must not stay"
        );
        assert_eq!(
            operator.registrar.access,
            "IEEE-802.11;i-wlan-node-id=020000000001"
        );
        // Closed, told to the ePDG, and never again by itself.
        assert!(!operator.gateway.named && !p.provider.holds(slot));
        assert_eq!(operator.gateway.informed.last().unwrap().1, [1, 0, 0, 0]);
        p.run(4000);
        assert_eq!(p.lab.opened[i], 1);
        quiet(&p, other(slot));
        // The user asks again.
        p.lab.operators[i] = Operator::new(Quirk::None);
        p.allow(slot, true);
        p.run(20);
        assert_eq!((p.lab.opened[i], p.state(slot)), (2, State::Proven));
    }
}

#[test]
fn nothing_happens_for_a_card_which_is_not_allowed() {
    let mut p = Phone::new("denied", Quirk::None);
    for slot in Slot::ALL {
        p.cuts[slot as usize] = Some(flight(slot));
    }
    p.run(100);
    // Not even a question to a SIM, NetworkManager or the kernel.
    assert!(p.lab.asking.is_empty() && p.lab.serial == 0);
    assert!(p.provider.fds().is_empty() && p.provider.deadline().is_none());
    // An allowed one which is switched off again returns to this.
    p.wifi.state = 30;
    p.allow(Slot::One, true);
    assert_eq!(p.state(Slot::One), State::NoUplink);
    p.allow(Slot::One, false);
    p.run(1);
    assert!(p.provider.fds().is_empty() && p.provider.deadline().is_none());
    quiet(&p, Slot::Two);
}

#[test]
fn the_choice_follows_the_card_into_the_other_slot() {
    let mut p = Phone::new("card", Quirk::None);
    p.allow(Slot::One, true);
    let seen = |p: &Phone, slot| p.provider.choice(owner(slot)).map(|c| c.0 != Choice::Off);
    // The other line has another card. It is known only after a question.
    p.run(1);
    assert_eq!(
        (seen(&p, Slot::One), seen(&p, Slot::Two)),
        (Some(true), Some(false))
    );
    // A restart of the service, with both cards exchanged.
    p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Needed);
    p.lab.sims.swap(0, 1);
    p.step();
    assert_eq!(seen(&p, Slot::One), None);
    p.run(1);
    assert_eq!(
        (seen(&p, Slot::One), seen(&p, Slot::Two)),
        (Some(false), Some(true))
    );
    let file = fs::read_to_string(p.dir.join("wifi-calling")).unwrap();
    assert!(!file.contains("00101") && file.lines().count() == 3);
    // Nobody may choose for a card which has left.
    p.cuts[0] = None;
    p.step();
    assert!(!p.provider.choose(owner(Slot::One), Choice::Allowed));
    assert!(p.provider.choice(owner(Slot::One)).is_none());
}

#[test]
fn a_damaged_file_allows_nobody() {
    let mut p = Phone::new("damaged", Quirk::None);
    p.allow(Slot::One, true);
    fs::write(p.dir.join("wifi-calling"), "WIFI-CALLING-v1\n").unwrap();
    p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Needed);
    p.cuts[0] = Some(flight(Slot::One));
    p.run(60);
    quiet(&p, Slot::One);
}

/// Cellular IMS has the first right, and gets the line back at once.
#[test]
fn a_line_with_mobile_network_stays_there() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("mobile{i}"), Quirk::None, slot);
        p.allow(slot, true);
        // Between two cells, without any client for 9 seconds.
        let away = Cut {
            flight: false,
            ..flight(slot)
        };
        p.cuts[i] = Some(away);
        p.run(9);
        p.cuts[i] = Some(cellular(slot));
        p.run(60);
        assert_eq!((p.lab.opened, p.state(slot)), ([0, 0], State::Cellular));
        // Really gone, and back in the middle of the setup.
        p.cuts[i] = Some(away);
        while !p.provider.holds(slot) {
            p.step();
        }
        p.cuts[i] = Some(Cut {
            view: cellular(slot).view,
            packet: true,
            ..away
        });
        p.run(3);
        assert!(!p.provider.holds(slot));
        assert!(p.lab.operators[i].registrar.log.is_empty());
        assert_eq!(p.state(slot), State::Cellular);
        quiet(&p, other(slot));
    }
}

/// Without LTE the way is Wi-Fi, also where an older network is left.
#[test]
fn a_line_which_has_lost_lte_goes_over_wifi_although_there_is_2g() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("2g{i}"), Quirk::None, slot);
        p.allow(slot, true);
        p.cuts[i] = Some(cellular(slot));
        p.run(5);
        // The client ends some seconds after LTE.
        let gone = Cut {
            packet: false,
            ..cellular(slot)
        };
        p.cuts[i] = Some(gone);
        p.run(7);
        assert_eq!((p.state(slot), p.lab.opened[i]), (State::Cellular, 0));
        let old = Cut {
            flight: false,
            view: gone.view,
            ..flight(slot)
        };
        p.cuts[i] = Some(old);
        p.run(2);
        assert_eq!(p.lab.opened[i], 0);
        p.run(5);
        assert_eq!(p.lab.opened[i], 1);

        // A call over the circuit leaves LTE for as long as it takes, and a
        // little longer. That is no loss.
        let mut p = Phone::at(&format!("csfb{i}"), Quirk::None, slot);
        p.allow(slot, true);
        p.cuts[i] = Some(cellular(slot));
        p.run(5);
        p.cuts[i] = Some(old);
        p.calls = Calls::Busy;
        p.run(60);
        p.calls = Calls::Idle;
        p.run(8);
        assert_eq!(p.lab.opened[i], 0);
        p.cuts[i] = Some(cellular(slot));
        p.run(30);
        assert_eq!((p.state(slot), p.lab.opened[i]), (State::Cellular, 0));
    }
}

/// Nothing at all is left of the mobile network.
#[test]
fn a_line_which_had_lte_waits_ten_seconds_and_a_new_phone_thirty() {
    let slot = Slot::One;
    let nothing = Cut {
        flight: false,
        ..flight(slot)
    };
    for (had, early, late) in [(true, 8, 4), (false, 28, 4)] {
        let mut p = Phone::new(&format!("nothing{had}"), Quirk::None);
        p.cuts[0] = Some(if had { cellular(slot) } else { nothing });
        p.allow(slot, true);
        p.cuts[0] = Some(nothing);
        p.run(early);
        assert_eq!(p.lab.opened[0], 0);
        p.run(late);
        assert_eq!(p.lab.opened[0], 1);
    }
}

/// A time which is over wakes nobody again, however long LTE is away.
#[test]
fn a_line_on_lte_or_with_a_closed_wifi_does_not_wake_for_old_times() {
    let slot = Slot::One;
    let mut p = Phone::new("wake", Quirk::None);
    p.wifi.connectivity = [2, 2];
    p.allow(slot, true);
    p.cuts[0] = Some(cellular(slot));
    p.run(60);
    assert_eq!(p.provider.seats[0].due_ns, None);
    p.cuts[0] = Some(Cut {
        flight: false,
        ..flight(slot)
    });
    p.run(5);
    assert!(p.provider.seats[0].due_ns.is_some());
    p.run(60);
    assert_eq!(p.provider.seats[0].due_ns, None);
    assert_eq!(p.lab.opened[0], 0);
}

/// The phone starts anew with a card which was allowed before, as after a
/// change of the card. The sound comes with the session of the user.
#[test]
fn an_allowed_card_comes_back_by_itself_once_there_is_sound() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("anew{i}"), Quirk::None, slot);
        p.allow(slot, true);
        p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Asked);
        p.cuts[i] = Some(flight(slot));
        p.run(60);
        assert_eq!((p.state(slot), p.lab.opened), (State::Resting, [0, 0]));
        p.provider.sound = true;
        let g = guest(&mut p, slot);
        assert!(g.air.borrow().serves());
        assert_eq!(p.lab.opened[i], 1);
    }
}

/// A refusal stays a refusal, whether there is sound or not.
#[test]
fn a_refused_card_does_not_try_again_because_of_the_sound() {
    let slot = Slot::One;
    let mut p = Phone::new("refused-anew", Quirk::EapFailure);
    p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Asked);
    p.provider.sound = true;
    p.cuts[0] = Some(flight(slot));
    p.allow(slot, true);
    p.run(100);
    assert_eq!(p.lab.opened[0], 1);
    p.provider.sound = false;
    p.run(10);
    p.provider.sound = true;
    p.run(100);
    assert_eq!(p.lab.opened[0], 1);
}

/// The cellular client as the service runs it: it leaves when it is asked to,
/// and comes back when nobody asks any more.
fn follow(p: &mut Phone, slot: Slot, seconds: u64) {
    for _ in 0..seconds {
        let volte = cellular(slot);
        let left = Cut {
            flight: false,
            packet: true,
            view: volte.view,
            ..flight(slot)
        };
        let away = p.provider.yields(slot) || p.provider.holds(slot);
        p.cuts[slot as usize] = Some(if away { left } else { volte });
        p.run(1);
    }
}

#[test]
fn wifi_comes_before_volte_only_for_a_card_which_says_so() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("first{i}"), Quirk::None, slot);
        p.provider.sound = true;
        // Without the permission there is no order either.
        p.step();
        assert!(p.provider.choose_first(owner(slot), true));
        p.run(2);
        assert!(!p.provider.first(owner(slot)));
        p.allow(slot, true);
        follow(&mut p, slot, 60);
        assert_eq!((p.state(slot), p.lab.opened), (State::Cellular, [0, 0]));
        assert!(p.lab.lookups.borrow().is_empty());

        assert!(p.provider.choose_first(owner(slot), true));
        assert!(p.provider.first(owner(slot)));
        follow(&mut p, slot, 40);
        assert_eq!(p.lab.opened[i], 1);
        assert!(p.provider.first(owner(slot)) && p.provider.holds(slot));
        assert!(p.provider.yields(slot) && !p.provider.yields(other(slot)));
        let air = p.provider.offer(slot).unwrap().air;
        air.borrow_mut().registered = true;
        // LTE is there all the time, and Wi-Fi stays.
        follow(&mut p, slot, 300);
        assert!(p.provider.registered(slot) && !air.borrow().leave);

        // Taken back during a call, it works after the call.
        p.calls = Calls::Busy;
        assert!(p.provider.choose_first(owner(slot), false));
        follow(&mut p, slot, 60);
        assert!(!p.provider.first(owner(slot)));
        assert!(p.provider.registered(slot) && !air.borrow().leave);
        p.calls = Calls::Idle;
        follow(&mut p, slot, 1);
        assert!(air.borrow().leave);
    }
}

/// The operator refuses VoLTE, or its registrar does not answer.
#[test]
fn a_line_whose_lte_gives_no_registration_goes_over_wifi_and_stays_there() {
    let slot = Slot::One;
    let mut p = Phone::new("dumb", Quirk::None);
    p.provider.sound = true;
    p.allow(slot, true);
    let volte = cellular(slot);
    let left = Cut {
        flight: false,
        packet: true,
        view: volte.view,
        ..flight(slot)
    };
    // Between two tries the client is there without a registration.
    let trying = Cut {
        process: volte.process.map(|p| Process {
            registered: false,
            registration: None,
            ..p
        }),
        ..volte
    };
    let follow = |p: &mut Phone, client: Cut, lte: bool, seconds: u64| {
        for n in 0..seconds {
            let away = p.provider.yields(slot) || p.provider.holds(slot);
            let pause = n % 20 > 12;
            let mut cut = if away || pause { left } else { client };
            cut.packet = lte;
            p.cuts[0] = Some(cut);
            p.run(1);
        }
    };
    // A slow registration is none of these.
    follow(&mut p, trying, true, 60);
    p.cuts[0] = Some(volte);
    p.run(5);
    follow(&mut p, trying, true, 60);
    // And a call is no time to judge.
    p.calls = Calls::Busy;
    follow(&mut p, trying, true, 100);
    p.calls = Calls::Idle;
    follow(&mut p, trying, true, 80);
    assert_eq!((p.provider.yields(slot), p.lab.opened[0]), (false, 0));
    follow(&mut p, trying, true, 30);
    assert_eq!((p.provider.yields(slot), p.lab.opened[0]), (true, 1));
    let air = p.provider.offer(slot).unwrap().air;
    air.borrow_mut().registered = true;
    // LTE comes and goes, and nothing goes to and fro.
    for _ in 0..5 {
        follow(&mut p, trying, true, 100);
        follow(&mut p, trying, false, 20);
    }
    follow(&mut p, trying, true, 1300);
    assert!(p.provider.registered(slot) && !air.borrow().leave);
    // Another LTE long after that gets its chance.
    follow(&mut p, trying, false, 20);
    follow(&mut p, trying, true, 14);
    assert!(!air.borrow().leave);
    follow(&mut p, trying, true, 5);
    assert!(air.borrow().leave && !p.provider.yields(slot));
}

/// VoLTE is left only for a Wi-Fi which has a way to the operator, and comes
/// back when that way fails.
#[test]
fn volte_stays_when_the_preferred_wifi_does_not_work() {
    let slot = Slot::One;
    let mut p = Phone::new("first-lost", Quirk::None);
    p.provider.sound = true;
    p.wifi.connectivity = [2, 2];
    p.allow(slot, true);
    assert!(p.provider.choose_first(owner(slot), true));
    follow(&mut p, slot, 60);
    assert_eq!((p.provider.yields(slot), p.lab.opened[0]), (false, 0));

    // The operator refuses. That is one attempt and no going to and fro.
    let mut p = Phone::new("first-refused", Quirk::EapFailure);
    p.provider.sound = true;
    p.allow(slot, true);
    assert!(p.provider.choose_first(owner(slot), true));
    follow(&mut p, slot, 300);
    assert_eq!((p.provider.yields(slot), p.lab.opened[0]), (false, 1));

    // During a call nobody leaves.
    let mut p = Phone::new("first-call", Quirk::None);
    p.provider.sound = true;
    p.allow(slot, true);
    p.calls = Calls::Busy;
    assert!(p.provider.choose_first(owner(slot), true));
    follow(&mut p, slot, 60);
    assert_eq!((p.provider.yields(slot), p.lab.opened[0]), (false, 0));
    p.calls = Calls::Idle;
    follow(&mut p, slot, 20);
    assert!(p.provider.yields(slot));
    assert_eq!(p.lab.opened[0], 1);
}

/// At the edge of a cell LTE comes and goes.
#[test]
fn a_registration_over_wifi_goes_back_only_to_an_lte_which_stays() {
    let slot = Slot::One;
    let (mut p, g) = staying("edge", slot);
    g.air.borrow_mut().registered = true;
    p.run(1);
    let without = Cut {
        flight: false,
        ..flight(slot)
    };
    let with = Cut {
        view: cellular(slot).view,
        packet: true,
        ..without
    };
    for _ in 0..4 {
        p.cuts[0] = Some(with);
        p.run(12);
        p.cuts[0] = Some(without);
        p.run(2);
        assert!(g.air.borrow().serves() && p.provider.registered(slot));
        assert!(!g.air.borrow().leave);
    }
    p.cuts[0] = Some(with);
    p.run(14);
    assert!(!g.air.borrow().leave);
    p.run(3);
    assert!(g.air.borrow().leave);
}

#[test]
fn a_card_names_its_home_also_when_the_radio_was_never_on() {
    let home = |code: &str| Some(Home::new(code).unwrap());
    let first = owner(Slot::One);
    let next = Binding {
        generation: first.generation + 1,
        ..first
    };
    let mut kept = None;
    // The phone has started in flight mode, and the card is still being read.
    assert!(known_home(&mut kept, first, None, || None).is_none());
    assert!(known_home(&mut kept, first, None, || home("00101")) == home("00101"));
    // What a line has used stays, whatever another source says later.
    assert!(known_home(&mut kept, first, None, || home("001001")) == home("00101"));
    assert!(known_home(&mut kept, first, home("001001"), || None) == home("001001"));
    // Another card starts anew.
    assert!(known_home(&mut kept, next, None, || None).is_none());
    assert!(kept.is_none());
}

#[test]
fn a_lost_or_unvalidated_wifi_leaves_the_line_free() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("lost{i}"), Quirk::None, slot);
        p.wifi.connectivity = [2, 2];
        p.allow(slot, true);
        p.cuts[i] = Some(flight(slot));
        p.run(5);
        assert_eq!((p.state(slot), p.lab.opened), (State::NoInternet, [0, 0]));
        assert!(p.lab.lookups.borrow().is_empty());
        // The login is done. NetworkManager says so within a minute.
        p.wifi = GOOD;
        while !p.provider.holds(slot) {
            p.step();
        }
        // And the connection ends before the tunnel is up.
        p.provider.observer = None;
        p.wifi.state = 30;
        p.run(3);
        assert!(!p.provider.holds(slot));
        assert_eq!(p.state(slot), State::NoUplink);
        // The next network has its own lookup and its own attempt.
        p.lab.operators[i] = Operator::new(Quirk::None);
        p.wifi = Fake {
            active: "/org/freedesktop/NetworkManager/ActiveConnection/8",
            ..GOOD
        };
        p.run(90);
        assert_eq!((p.state(slot), p.lab.opened[i]), (State::Proven, 2));
        assert_eq!(p.lab.lookups.borrow().len(), 2);
        quiet(&p, other(slot));
    }
}

#[test]
fn a_refusal_is_final_and_a_silence_is_not() {
    let certificate = |d| State::Path(End::Certificate(d));
    for (n, (quirk, state, again)) in [
        (Quirk::NotAllowed, State::Path(End::Refused(9000)), false),
        (Quirk::EapFailure, State::Path(End::Subscriber), false),
        (Quirk::WrongGroup, State::Path(End::Group(1)), false),
        (Quirk::NoCertificate, certificate(Distrust::Missing), false),
        (
            Quirk::ForeignCertificate,
            certificate(Distrust::Issuer),
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = Phone::new(&format!("refused{n}"), quirk);
        p.allow(Slot::One, true);
        p.cuts[0] = Some(flight(Slot::One));
        p.run(3000);
        assert_eq!((p.state(Slot::One), p.lab.opened[0] > 1), (state, again));
        assert!(!p.provider.holds(Slot::One));
        // A certificate may be right in another network, a refusal not.
        p.wifi.active = "/org/freedesktop/NetworkManager/ActiveConnection/9";
        p.lab.operators[0] = Operator::new(Quirk::None);
        p.run(100);
        let elsewhere = matches!(state, State::Path(End::Certificate(_)));
        assert_eq!(p.state(Slot::One) == State::Proven, elsewhere);
        quiet(&p, Slot::Two);
    }
    // Nobody answers: 30 s, 2 min, 10 min, then every 30 minutes.
    let mut p = Phone::new("silent", Quirk::None);
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    let mut starts = Vec::new();
    while starts.len() < 5 {
        let before = p.lab.opened[0];
        p.lab.operators[0].gateway.wire.borrow_mut().out.clear();
        p.step();
        p.lab.operators[0] = Operator::new(Quirk::NoProposal);
        if p.lab.opened[0] != before {
            starts.push(p.now / SECOND);
        }
    }
    let gaps: Vec<u64> = starts.windows(2).map(|w| w[1] - w[0]).collect();
    for (gap, pause) in gaps.iter().zip([30, 120, 600, 1800]) {
        assert!((pause..pause + 20).contains(gap), "{gaps:?}");
    }
}

#[test]
fn lookup_and_anchors_come_before_any_packet() {
    for why in [Failure::NoServer, Failure::NoName, Failure::Silent] {
        let mut p = Phone::new(&format!("dns{why:?}"), Quirk::None);
        p.lab.resolved = Err(why);
        p.lab.sims.swap(0, 1);
        p.allow(Slot::Two, true);
        p.cuts[1] = Some(flight(Slot::Two));
        p.run(20);
        assert_eq!(p.state(Slot::Two), State::Unresolved(why));
        // The line has no candidate, so nothing is held back for it.
        assert!(!p.provider.holds(Slot::Two) && p.lab.opened == [0, 0]);
        p.lab.resolved = Ok(vec!["198.51.100.7".parse().unwrap()]);
        p.run(40);
        assert_eq!(p.state(Slot::Two), State::Proven);
    }
    let mut p = Phone::new("anchors", Quirk::None);
    p.lab.anchors = false;
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    p.run(60);
    assert_eq!((p.state(Slot::One), p.lab.opened), (State::NoTrust, [0, 0]));
}

#[test]
fn another_card_ends_the_path_of_the_old_one() {
    let mut p = Phone::new("swap", Quirk::None);
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    while p.state(Slot::One) != State::Connected {
        p.step();
    }
    let mut cut = flight(Slot::One);
    cut.view.owner.generation += 1;
    p.lab.sims[0] = Sim::new();
    p.lab.sims[0].card.imsi = "001010123456780";
    p.cuts[0] = Some(cut);
    p.run(5);
    assert!(!p.provider.holds(Slot::One));
    assert_eq!((p.lab.opened[0], p.state(Slot::One)), (1, State::Off));
    // The new card was only asked for its name.
    assert_eq!(p.lab.sims[0].card.queries, ["identity"]);
}

#[test]
fn the_end_of_the_service_leaves_nothing_open() {
    let mut p = Phone::new("stop", Quirk::None);
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    while p.state(Slot::One) != State::Connected {
        p.step();
    }
    p.provider.stop(p.now);
    p.lab.operators[0].poll();
    let told = &p.lab.operators[0].gateway.informed;
    assert_eq!(told.last().unwrap().1, [1, 0, 0, 0]);
    assert!(p.provider.fds().is_empty());
}

#[test]
fn a_call_on_the_other_sim_starts_and_moves_nothing() {
    let mut p = Phone::new("call", Quirk::None);
    p.allow(Slot::One, true);
    p.calls = Calls::Busy;
    p.cuts[0] = Some(flight(Slot::One));
    p.run(100);
    assert_eq!(p.lab.opened, [0, 0]);
    p.calls = Calls::Idle;
    p.run(20);
    assert_eq!(p.state(Slot::One), State::Proven);
}

#[test]
fn a_registrar_which_refuses_is_not_asked_again() {
    let mut p = Phone::new("sip", Quirk::None);
    p.lab.operators[0].registrar.refuse = Some(403);
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    p.run(3000);
    let state = p.state(Slot::One);
    assert_eq!(state, State::Registrar(Outcome::Refused(403)));
    assert_eq!(
        (state.label().as_str(), p.lab.opened[0]),
        ("sip-refused-403", 1)
    );
}

/// Until there is a media path: one attempt for one wish, whatever happens.
#[test]
fn an_attempt_on_request_is_never_repeated() {
    for (n, quirk) in [
        Quirk::None,
        Quirk::NotAllowed,
        Quirk::NoCertificate,
        Quirk::WrongGroup,
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = Phone::new(&format!("once{n}"), quirk);
        let restart = |p: &mut Phone| {
            p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Asked);
        };
        restart(&mut p);
        p.cuts[0] = Some(flight(Slot::One));
        p.allow(Slot::One, true);
        p.run(100);
        let state = p.state(Slot::One);
        assert_eq!(
            (state == State::Proven, p.lab.opened[0]),
            (quirk == Quirk::None, 1)
        );
        // Time, another Wi-Fi, the mobile network and flight mode again.
        p.wifi.active = "/org/freedesktop/NetworkManager/ActiveConnection/9";
        p.run(4000);
        p.cuts[0] = Some(cellular(Slot::One));
        p.run(10);
        p.cuts[0] = Some(flight(Slot::One));
        p.run(100);
        assert_eq!((p.state(Slot::One), p.lab.opened[0]), (state, 1));
        // The card stays allowed over a restart, but this is no wish.
        restart(&mut p);
        p.run(100);
        assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Resting, 1));
        assert!(p.lab.asking.contains(&0));
        p.lab.operators[0] = Operator::new(Quirk::None);
        p.allow(Slot::One, true);
        p.run(20);
        assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Proven, 2));
        quiet(&p, Slot::Two);
    }
    // The mobile network comes back during the attempt.
    let mut p = Phone::new("once-back", Quirk::None);
    p.provider = Provider::new(p.dir.clone(), uid(), NonZeroU64::MIN, Attempts::Asked);
    p.allow(Slot::One, true);
    p.cuts[0] = Some(flight(Slot::One));
    let mut steps = 0..1000;
    while !p.provider.holds(Slot::One) {
        assert!(steps.next().is_some(), "{}", p.state(Slot::One).label());
        p.step();
    }
    p.cuts[0] = Some(cellular(Slot::One));
    p.run(5);
    p.cuts[0] = Some(flight(Slot::One));
    p.run(4000);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Cellular, 1));
}

#[test]
fn a_refusal_has_its_name_from_the_standard() {
    for (code, label) in [
        (9003, "epdg-refused-9003-authorization-rejected"),
        (10500, "epdg-refused-10500-network-failure"),
        (14, "epdg-refused-14-no-proposal-chosen"),
        (12345, "epdg-refused-12345"),
    ] {
        assert_eq!(State::Path(End::Refused(code)).label(), label);
    }
    assert_eq!(State::Path(End::Group(2)).label(), "epdg-needs-group-2");
}

/// Without flight mode: only this line gives up its cellular registration.
#[test]
fn a_roaming_line_needs_its_own_permission() {
    let mut p = Phone::new("abroad", Quirk::None);
    let abroad = || Cut {
        view: View {
            owner: owner(Slot::One),
            state: LineState::Roaming,
        },
        flight: false,
        barred: true,
        ..flight(Slot::One)
    };
    p.cuts[0] = Some(abroad());
    p.allow(Slot::One, true);
    p.run(100);
    // Not even the name of the ePDG is looked up.
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Roaming, 0));
    assert_eq!(p.state(Slot::One).label(), "roaming");
    assert!(p.lab.lookups.borrow().is_empty());
    // The permission of the other line is worth nothing here.
    p.allow(Slot::Two, true);
    assert!(p.provider.choose_roaming(owner(Slot::Two), true));
    p.run(100);
    assert!(p.provider.roaming(owner(Slot::Two)) && !p.provider.roaming(owner(Slot::One)));
    assert_eq!(p.lab.opened[0], 0);
    assert!(p.provider.choose_roaming(owner(Slot::One), true));
    p.run(20);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Proven, 1));
    // Taken back, it is no reason for anything.
    assert!(p.provider.choose_roaming(owner(Slot::One), false));
    p.run(100);
    assert_eq!(p.lab.opened[0], 1);
    assert!(!p.provider.roaming(owner(Slot::One)));
    let other = Binding {
        generation: 9,
        ..owner(Slot::One)
    };
    assert!(!p.provider.choose_roaming(other, true) && !p.provider.roaming(other));
}

#[test]
fn a_line_without_volte_can_use_wifi_beside_the_mobile_network() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("barred{i}"), Quirk::None, slot);
        p.cuts[1 - i] = Some(cellular(other(slot)));
        p.allow(slot, true);
        // The switch alone is not enough: the client still withdraws.
        p.cuts[i] = Some(Cut {
            barred: true,
            ..cellular(slot)
        });
        p.run(60);
        assert_eq!((p.state(slot), p.lab.opened), (State::Cellular, [0, 0]));
        // Gone, but its bearer is still there: the card can be read already.
        let gone = Cut {
            process: None,
            running: None,
            barred: true,
            waits: Some("interface"),
            ..cellular(slot)
        };
        p.cuts[i] = Some(gone);
        p.run(5);
        assert_eq!((p.state(slot), p.lab.opened), (State::Cellular, [0, 0]));
        assert_eq!(
            p.provider.told(slot),
            "cellular, waits for the cellular interface"
        );
        p.cuts[i] = Some(Cut {
            idle: true,
            waits: None,
            ..gone
        });
        p.run(20);
        assert_eq!(p.state(slot), State::Proven);
        let log = &p.lab.operators[i].registrar.log;
        assert_eq!(log[..], ["REGISTER 3600", "REGISTER 0"]);
        quiet(&p, other(slot));
    }
}

/// The number goes out before the certificate only for the very card whose
/// user has said so, and no longer than that.
#[test]
fn an_early_identity_is_the_choice_of_one_card() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let mut p = Phone::at(&format!("early{i}"), Quirk::None, slot);
        p.cuts[i] = Some(flight(slot));
        for (choice, named) in [
            (Choice::Allowed, false),
            (Choice::Early, true),
            (Choice::Allowed, false),
        ] {
            p.lab.operators[i] = Operator::new(Quirk::None);
            p.choose(slot, choice);
            p.run(20);
            assert_eq!(p.provider.seen(slot), (Some(choice), State::Proven));
            assert_eq!(p.lab.operators[i].gateway.named, named);
        }
        let other = p.provider.choice(owner(other(slot)));
        assert!(other.is_none_or(|(choice, _)| choice == Choice::Off));
        let file = fs::read_to_string(p.dir.join("wifi-calling")).unwrap();
        assert!(!file.contains("early") && !file.contains("00101"));
    }
}

/// The settings of an operator reach its ePDG, and a name which it cannot
/// have is no name.
#[test]
fn the_profile_decides_how_a_line_asks_its_gateway() {
    let home = Home::new("00101").unwrap();
    let with = |fields: &[(&str, &str)]| Terms::new(&Profile::with(fields).unwrap(), home);
    let standard = with(&[]).unwrap();
    assert_eq!(
        (standard.name.as_str(), standard.apn.as_str()),
        (NAME, "ims")
    );
    assert_eq!(
        (standard.versions, standard.opaque),
        (Versions::Both, false)
    );
    assert_eq!(with(&[("ip", "6")]).unwrap().versions, Versions::Both);
    let own = with(&[("ip", "6"), ("wifi_ip", "4")]).unwrap();
    assert_eq!(own.versions, Versions::Four);
    for bad in ["69.79.196.12", "epdg", "-a.example", "a..example", ""] {
        assert!(Profile::with(&[("wifi_gateway", bad)]).is_none(), "{bad}");
    }
    assert_eq!(
        (standard.proxies, &standard.groups[..]),
        (None, &[14, 15, 16][..])
    );
    let own = with(&[("wifi_pcscf", "16389/16390"), ("wifi_groups", "2,14")]).unwrap();
    assert_eq!(
        (own.proxies, own.groups),
        (Some((16389, 16390)), vec![2, 14])
    );
    let other = [("wifi_gateway", "epdg.example.org"), ("wifi_apn", "IMS")];
    let other = with(&other).unwrap();
    assert_eq!(
        (&other.name[..], &other.apn[..]),
        ("epdg.example.org", "IMS")
    );

    // The gateway of this laboratory accepts only the question it expects.
    let both = Terms {
        versions: Versions::Both,
        ..standard.clone()
    };
    let opaque = Terms {
        opaque: true,
        versions: Versions::Six,
        ..standard.clone()
    };
    let old = Terms {
        proxies: Some((16389, 16390)),
        groups: vec![14, 15, 16],
        versions: Versions::Six,
        ..standard.clone()
    };
    let short = Terms {
        groups: vec![2],
        versions: Versions::Six,
        ..standard
    };
    for (n, (quirk, terms)) in [
        (Quirk::Both, both),
        (Quirk::OpaqueName, opaque),
        (Quirk::OldProxy, old),
        (Quirk::Group(2), short),
    ]
    .into_iter()
    .enumerate()
    {
        let mut p = Phone::new(&format!("terms{n}"), quirk);
        p.lab.terms = terms;
        p.cuts[0] = Some(flight(Slot::One));
        p.allow(Slot::One, true);
        p.run(20);
        assert_eq!(p.state(Slot::One), State::Proven);
    }
}

/// An operator without certificates: only its profile and the user together
/// allow it, and everybody can see that this proof is another one.
#[test]
fn an_operator_without_certificates_needs_the_word_of_the_user() {
    let mut p = Phone::new("eap", Quirk::None);
    p.lab.terms.basis = Basis::Eap;
    p.lab.operators[0].gateway.eap_only = true;
    p.cuts[0] = Some(flight(Slot::One));
    p.allow(Slot::One, true);
    p.run(100);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Consent, 0));
    assert_eq!(p.state(Slot::One).label(), "needs-early-identity");
    assert!(p.lab.lookups.borrow().is_empty());
    p.choose(Slot::One, Choice::Early);
    p.run(20);
    assert_eq!(
        (p.state(Slot::One), p.provider.proof(Slot::One)),
        (State::Proven, "eap")
    );
    let line = "proven, proof eap, answer IDr(2) EAP(1/23/1)";
    assert_eq!(p.provider.told(Slot::One), line);
    // Taken back: the known address is no way around the question.
    p.choose(Slot::One, Choice::Allowed);
    p.run(100);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Consent, 1));

    // The same card with an operator who does have one, and with an ePDG
    // which leaves it out although the profile does not say so.
    let mut p = Phone::new("proof", Quirk::None);
    p.cuts[0] = Some(flight(Slot::One));
    p.choose(Slot::One, Choice::Early);
    p.run(20);
    assert_eq!(p.provider.proof(Slot::One), "certificate");
    p.lab.operators[0] = Operator::new(Quirk::NoCertificate);
    p.choose(Slot::One, Choice::Early);
    p.run(20);
    let line = "certificate-missing, answer IDr(2) AUTH(1) EAP(1/23/1)";
    assert_eq!(p.provider.told(Slot::One), line);
}

/// The network clears a connection for some time after its client has gone.
#[test]
fn a_line_which_leaves_the_cell_waits_a_moment_before_its_tunnel() {
    let mut p = Phone::new("settle", Quirk::None);
    p.cuts[0] = Some(cellular(Slot::One));
    p.allow(Slot::One, true);
    p.run(10);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Cellular, 0));
    // The user has switched VoLTE off, or flight mode on.
    p.cuts[0] = Some(flight(Slot::One));
    p.run(3);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Cellular, 0));
    p.run(5);
    assert_eq!((p.state(Slot::One), p.lab.opened[0]), (State::Proven, 1));
    // Without a client before it there is nothing to wait for.
    let mut p = Phone::new("at-once", Quirk::None);
    p.cuts[0] = Some(flight(Slot::One));
    p.allow(Slot::One, true);
    p.run(3);
    assert_eq!(p.lab.opened[0], 1);
}

/// What the client of the line does with an offer, without its worker.
struct Guest {
    air: air::Shared,
    net: Option<Box<dyn Net>>,
}

fn guest(p: &mut Phone, slot: Slot) -> Guest {
    for _ in 0..3000 {
        p.step();
        if let Some(offer) = p.provider.offer(slot) {
            assert_eq!(offer.node, [2, 0, 0, 0, 0, 1]);
            assert_eq!(offer.home.as_str(), "00101");
            assert!(p.provider.offer(slot).is_none());
            return Guest {
                air: offer.air,
                net: Some(offer.net),
            };
        }
    }
    panic!("no offer: {:?}", p.told[slot as usize]);
}

fn staying(name: &str, slot: Slot) -> (Phone, Guest) {
    let mut p = Phone::at(name, Quirk::None, slot);
    p.provider.sound = true;
    p.allow(slot, true);
    p.cuts[slot as usize] = Some(flight(slot));
    let guest = guest(&mut p, slot);
    (p, guest)
}

#[test]
fn with_sound_the_line_stays_with_its_client_and_leaves_in_order() {
    for slot in Slot::ALL {
        let i = slot as usize;
        let (mut p, mut g) = staying(&format!("stay{i}"), slot);
        assert_eq!(p.state(slot), State::Connected);
        assert!(!p.provider.registered(slot));
        assert_eq!(g.air.borrow().owner(), owner(slot));
        // There is no probe, so nothing registers but the client.
        assert!(p.lab.operators[i].registrar.log.is_empty());
        g.air.borrow_mut().registered = true;
        p.run(1000);
        assert_eq!(p.state(slot), State::Registered);
        assert!(p.provider.registered(slot) && p.provider.holds(slot));
        assert_eq!(p.lab.opened[i], 1);
        // The user switches it off. The client withdraws first.
        p.allow(slot, false);
        p.run(5);
        assert!(g.air.borrow().leave && g.air.borrow().up);
        assert!(!g.air.borrow().serves() && p.provider.holds(slot));
        g.net = None;
        g.air.borrow_mut().gone = true;
        p.run(2);
        assert!(!p.provider.holds(slot) && !p.lab.operators[i].gateway.named);
        assert_eq!(p.state(slot), State::Off);
        quiet(&p, other(slot));
    }
}

#[test]
fn a_client_which_does_not_let_go_loses_its_tunnel() {
    let slot = Slot::One;
    let (mut p, g) = staying("stuck", slot);
    g.air.borrow_mut().registered = true;
    p.run(1);
    p.allow(slot, false);
    p.run(45);
    assert!(p.provider.holds(slot) && g.air.borrow().up);
    p.run(10);
    assert!(!p.provider.holds(slot));
}

#[test]
fn a_registration_which_never_comes_says_why() {
    for (code, state) in [
        (Some(403), State::Registrar(Outcome::Refused(403))),
        (None, State::Registrar(Outcome::Silent)),
    ] {
        let slot = Slot::Two;
        let (mut p, g) = staying(&format!("never{}", code.is_some()), slot);
        g.air.borrow_mut().refused = code;
        p.run(30);
        assert_eq!(p.state(slot), State::Connected);
        p.run(12);
        assert!(g.air.borrow().leave);
        g.air.borrow_mut().gone = true;
        p.run(2);
        assert_eq!(p.state(slot), state);
    }
}

#[test]
fn a_running_call_keeps_the_path_when_the_cell_is_back() {
    let slot = Slot::One;
    let (mut p, g) = staying("back", slot);
    g.air.borrow_mut().registered = true;
    p.run(1);
    p.calls = Calls::Busy;
    let mut home = flight(slot);
    (home.flight, home.view.state) = (false, LineState::Home);
    home.packet = true;
    p.cuts[0] = Some(home);
    p.run(60);
    assert!(g.air.borrow().serves() && p.provider.registered(slot));
    p.calls = Calls::Idle;
    p.run(1);
    assert!(g.air.borrow().leave);
}

#[test]
fn a_session_without_sound_ends_the_way_but_not_at_once() {
    let slot = Slot::One;
    let (mut p, g) = staying("mute", slot);
    g.air.borrow_mut().registered = true;
    p.run(1);
    p.provider.sound = false;
    p.run(20);
    p.provider.sound = true;
    p.run(1);
    p.provider.sound = false;
    p.run(20);
    assert!(g.air.borrow().serves());
    p.run(12);
    assert!(g.air.borrow().leave);
    g.air.borrow_mut().gone = true;
    p.run(2);
    assert_eq!(p.state(slot), State::NoSound);
}

/// The orders of the client reach the process, with ports in the tunnel.
#[test]
fn the_sound_of_a_call_gets_its_ports_and_answers_the_client() {
    use crate::wifi_sound::tests::{sound, Lab as Process};
    let slot = Slot::Two;
    let (mut p, g) = staying("sound", slot);
    let (process, voice) = Process::shared();
    let mut voice = voice.borrow_mut();
    g.air.borrow_mut().registered = true;
    let start = |g: &Guest| {
        let order = air::Order::Start(sound());
        g.air.borrow_mut().orders.push_back(order);
    };
    start(&g);
    p.provider.play(&mut voice);
    assert!(p.provider.call(slot) && !p.provider.call(other(slot)));
    assert_eq!(g.air.borrow().verdict, None);
    process.answer(&mut voice, "started");
    p.provider.play(&mut voice);
    assert_eq!(g.air.borrow_mut().verdict.take(), Some(true));
    // Another description: the ports of the old sound are free again.
    g.air.borrow_mut().orders.push_back(air::Order::Stop);
    start(&g);
    p.provider.play(&mut voice);
    assert!(p.provider.call(slot) && g.air.borrow().verdict.is_none());
    g.air.borrow_mut().orders.push_back(air::Order::Stop);
    p.provider.play(&mut voice);
    assert!(!p.provider.call(slot) && !voice.plays());
    let words = process.words_of(&voice);
    let kinds: Vec<_> = words.iter().map(|w| w.split(' ').next().unwrap()).collect();
    assert_eq!(kinds, ["route", "start", "stop", "start", "stop"]);
    // A media gateway outside of what the ePDG has granted.
    let mut far = sound();
    far.remote.0 = "::ffff:192.0.2.1".parse().unwrap();
    g.air.borrow_mut().orders.push_back(air::Order::Start(far));
    p.provider.play(&mut voice);
    assert_eq!(g.air.borrow().verdict, Some(false));
    // The end of the tunnel is the end of the sound.
    g.air.borrow_mut().verdict = None;
    start(&g);
    p.provider.play(&mut voice);
    assert!(voice.plays());
    p.cuts[slot as usize] = None;
    p.step();
    p.provider.play(&mut voice);
    assert!(!voice.plays() && !g.air.borrow().up);
}

/// The process of the sound is killed in the middle of a call. The next one
/// gets the same call, with what the person and the peer have chosen, and the
/// client hears nothing of it. After the end nobody starts anything.
#[test]
fn a_killed_process_costs_no_call_its_sound() {
    use crate::wifi_sound::{
        tests::{sound, Lab as Process},
        Route,
    };
    for slot in Slot::ALL {
        let (mut p, g) = staying("killed", slot);
        let (mut process, voice) = Process::shared();
        let mut voice = voice.borrow_mut();
        let path = process.place();
        g.air.borrow_mut().registered = true;
        let order = |order| g.air.borrow_mut().orders.push_back(order);
        order(air::Order::Start(sound()));
        p.provider.play(&mut voice);
        process.answer(&mut voice, "started");
        p.provider.play(&mut voice);
        assert_eq!(g.air.borrow_mut().verdict.take(), Some(true));
        voice.mute(true);
        voice.hold(true);
        voice.route(Route::Loud);
        process.words_of(&voice);
        for _ in 0..3 {
            process.dies(&mut voice);
            // It takes a while. The line still has its call.
            for _ in 0..3 {
                p.provider.play(&mut voice);
                assert!(p.provider.call(slot) && !voice.plays());
            }
            process.returns(&mut voice, &path);
            p.provider.play(&mut voice);
            assert!(p.provider.call(slot) && voice.plays());
            let words = process.words_of(&voice);
            assert_eq!(words[0], "route loud");
            assert!(words[1].starts_with("start codec=amrwb "), "{words:?}");
            assert_eq!(words[2..], ["mute 1", "way recvonly"]);
            process.answer(&mut voice, "started");
            p.provider.play(&mut voice);
            assert_eq!(g.air.borrow().verdict, None);
        }
        // Its sound server is not there yet: once more, but not at once.
        process.dies(&mut voice);
        process.returns(&mut voice, &path);
        p.provider.play(&mut voice);
        process.answer(&mut voice, "failed start");
        process.words_of(&voice);
        for _ in 0..20 {
            p.provider.play(&mut voice);
        }
        assert!(p.provider.call(slot) && process.words_of(&voice).is_empty());
        let earlier = p.provider.refused.unwrap() - std::time::Duration::from_secs(1);
        p.provider.refused = Some(earlier);
        p.provider.play(&mut voice);
        assert!(voice.plays() && g.air.borrow().verdict.is_none());
        // The end of the call, while there is no process.
        process.dies(&mut voice);
        p.provider.play(&mut voice);
        order(air::Order::Stop);
        p.provider.play(&mut voice);
        assert!(!p.provider.call(slot));
        process.returns(&mut voice, &path);
        p.provider.play(&mut voice);
        assert!(process.words_of(&voice).is_empty() && !voice.plays());
        // The next call answers its client as ever, also with a refusal.
        for (word, verdict) in [("started", true), ("failed microphone", false)] {
            order(air::Order::Start(sound()));
            p.provider.play(&mut voice);
            process.answer(&mut voice, word);
            p.provider.play(&mut voice);
            assert_eq!(g.air.borrow_mut().verdict.take(), Some(verdict));
            assert_eq!(p.provider.call(slot), verdict);
        }
        // One which never works does not go on for ever.
        order(air::Order::Start(sound()));
        p.provider.play(&mut voice);
        process.answer(&mut voice, "started");
        for _ in 0..12 {
            process.dies(&mut voice);
            p.provider.play(&mut voice);
            process.returns(&mut voice, &path);
            p.provider.play(&mut voice);
            process.answer(&mut voice, "started");
            p.provider.play(&mut voice);
        }
        assert!(!p.provider.call(slot) && !voice.plays());
    }
}

/// A path which stands is not given up for a check of NetworkManager, and a
/// new one is not opened before the check is right again.
#[test]
fn a_failed_check_of_the_internet_is_only_a_reason_to_wait() {
    let slot = Slot::One;
    let (mut p, g) = staying("check", slot);
    p.provider.attempts = Attempts::Asked;
    g.air.borrow_mut().registered = true;
    p.run(1);
    let look = |p: &mut Phone| {
        let now = p.now;
        p.provider.observer.as_mut().unwrap().refresh_by(now);
        p.run(1);
    };
    p.wifi.connectivity = [2, 2];
    look(&mut p);
    p.run(100);
    assert!(p.provider.registered(slot) && p.provider.next_try(slot).is_none());
    assert_eq!(p.state(slot), State::Registered);
    // The path ends. From the first moment nobody says that it works.
    p.lab.operators[0].gateway.delete();
    while p.state(slot) == State::Registered && p.provider.registered(slot) {
        p.step();
    }
    assert!(!p.provider.registered(slot));
    g.air.borrow_mut().gone = true;
    p.run(1);
    assert_eq!(p.state(slot), State::Path(End::Released));
    let at = p.provider.next_try(slot).unwrap();
    assert!((p.now..p.now + 3 * SECOND).contains(&at));
    p.lab.operators[0] = Operator::new(Quirk::None);
    p.run(5);
    assert_eq!((p.state(slot), p.lab.opened[0]), (State::NoInternet, 1));
    assert!(p.provider.next_try(slot).is_none());
    p.wifi = GOOD;
    look(&mut p);
    guest(&mut p, slot);
    assert_eq!(p.lab.opened[0], 2);
}

/// 23 December 2026: 0.1 s after the path was up, while the client was
/// starting, the ePDG deleted it. Nobody has refused anything.
#[test]
fn a_path_which_the_epdg_closes_at_once_is_opened_again() {
    let slot = Slot::Two;
    let i = slot as usize;
    let (mut p, g) = staying("race", slot);
    p.provider.attempts = Attempts::Asked;
    p.lab.operators[i].gateway.delete();
    p.run(1);
    // The end of the tunnel is what stops the client, and it leaves first.
    assert!(!g.air.borrow().up && !g.air.borrow().serves());
    assert!(p.provider.holds(slot) && p.provider.offer(slot).is_none());
    g.air.borrow_mut().gone = true;
    p.run(1);
    assert!(!p.provider.holds(slot));
    assert_eq!(p.state(slot), State::Path(End::Released));
    assert!(p.provider.told(slot).contains("tries again"));
    assert_eq!(p.lab.opened[i], 1);
    p.lab.operators[i] = Operator::new(Quirk::None);
    let g = guest(&mut p, slot);
    assert_eq!(p.lab.opened[i], 2);
    g.air.borrow_mut().registered = true;
    p.run(1);
    assert_eq!(p.state(slot), State::Registered);
    quiet(&p, other(slot));
}

/// Each time a longer pause, and from the beginning after a good hour.
#[test]
fn a_path_which_is_always_closed_is_opened_less_and_less() {
    let slot = Slot::One;
    let (mut p, mut g) = staying("rare", slot);
    p.provider.attempts = Attempts::Asked;
    let mut waits = Vec::new();
    for round in 0..5 {
        if round == 4 {
            g.air.borrow_mut().registered = true;
            p.run(400);
        }
        p.lab.operators[0].gateway.delete();
        p.run(1);
        g.air.borrow_mut().gone = true;
        p.run(1);
        let since = p.now;
        p.lab.operators[0] = Operator::new(Quirk::None);
        let opened = p.lab.opened[0];
        while p.lab.opened[0] == opened {
            p.step();
        }
        waits.push((p.now - since).div_ceil(SECOND));
        g = guest(&mut p, slot);
    }
    for (wait, limit) in waits.iter().zip([3, 15, 60, 600, 3]) {
        assert!((limit - 2..=limit + 1).contains(wait), "{waits:?}");
    }
}

#[test]
fn a_refusal_is_not_repeated_even_for_a_line_which_was_in_use() {
    let slot = Slot::One;
    let (mut p, g) = staying("refused", slot);
    p.provider.attempts = Attempts::Asked;
    g.air.borrow_mut().refused = Some(403);
    p.run(42);
    g.air.borrow_mut().gone = true;
    p.run(4000);
    assert_eq!(p.state(slot), State::Registrar(Outcome::Refused(403)));
    assert_eq!(p.lab.opened[0], 1);
}
