// SPDX-License-Identifier: GPL-2.0-or-later
//! The real data controller with every state of the neighbour slot. The files,
//! the choice of the user and the lines are synthetic. No bus, modem, network
//! or IMS worker takes part: this proves the conditions of this service only.
use super::*;
use crate::source::{Radio, Witness};
use a22x_mm_sim_state::{CardKey, Generation, LineState, Status};
use std::{
    fs::{self, DirBuilder, Permissions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

const TICK: u64 = 100_000_000;
/// Turns after the card is ready until its EF_IMSI and EF_AD have been read.
const READ: u64 = 15;
const LAST: u64 = 600;
/// Turns from the registration of the chosen SIM until the modem has moved the
/// data to it, and the longest that a line may wait for that.
const MOVE: u64 = 30;
const PATIENCE: u64 = 200;

/// What the modem does with a move of the data.
#[derive(Clone, Copy, PartialEq)]
enum Lane {
    Moves,
    Refuses,
    /// No answer at all.
    Silent,
}

struct Phone {
    dir: PathBuf,
    data: Controller,
    work: Work,
    cards: [Status; 2],
    events: [u64; 2],
    generations: [u64; 2],
    ready_at: [Option<u64>; 2],
    /// Whether each card finds a packet network once it is ready.
    network: [bool; 2],
    /// Registered, and the packet report is not there yet, or says this.
    packet: [Option<(i32, u32)>; 2],
    modem: Lane,
    lane: Slot,
    wanted: u64,
    now: u64,
}

impl Drop for Phone {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Phone {
    fn new(choice: Slot) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "one-card-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let make = |path: PathBuf| DirBuilder::new().mode(0o700).create(path).unwrap();
        make(dir.clone());
        for name in [
            "sms",
            "settings",
            "markers",
            "run",
            "policy",
            "catalogues",
            "homes",
        ] {
            make(dir.join(name));
        }
        let write = |name: &str, text: &str| {
            let mode = match name.split('/').next() {
                Some("catalogues") => 0o644,
                Some("homes") => 0o400,
                _ => 0o600,
            };
            fs::write(dir.join(name), text).unwrap();
            fs::set_permissions(dir.join(name), Permissions::from_mode(mode)).unwrap();
        };
        write(
            "sms/state",
            "pdn=0 stop=0 finished=0 blocked=0 error=0 registered=12 state=2 t_first=20\n",
        );
        // The lane starts on SIM1, as the modem does.
        write(
            "sms/data_lane",
            "lane=0 phase=0 want=0 step=0 fail=0 switches=0\n",
        );
        // The records of the pair lookup exist but never name a network.
        for name in ["state", "home_head_v1", "dual_v1", "home_v1"] {
            write(&format!("homes/{name}"), "\n");
        }
        write("settings/data-sim", &format!("{}\n", choice.number()));
        write(
            "catalogues/serviceproviders.xml",
            "<serviceproviders format=\"2.0\"/>\n",
        );
        write(
            "catalogues/apns-conf.xml",
            "<apns version=\"8\"><apn carrier=\"Test\" mcc=\"001\" mnc=\"01\" apn=\"data.test\" \
             type=\"default,supl\"/></apns>\n",
        );
        write(
            "policy/index",
            r#"{"data_profiles_v1":{"00101":["ipv4v6","data.test"]}}"#,
        );
        let Parts {
            files,
            link,
            profiles,
        } = Self::parts(&dir, true);
        Self {
            data: Controller::new(files, link, profiles.unwrap()),
            work: Work::new(None),
            dir,
            cards: [Status::NoReport; 2],
            events: [2, 9],
            generations: [0; 2],
            ready_at: [None; 2],
            network: [true; 2],
            packet: [Some((2, 1)); 2],
            modem: Lane::Moves,
            lane: Slot::One,
            wanted: 0,
            now: 0,
        }
    }

    /// What the admission opens for the data side, first or again.
    fn parts(dir: &std::path::Path, profiles_too: bool) -> Parts {
        let folder = |path: PathBuf| {
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
        };
        let open = |name: &str| folder(dir.join(name)).unwrap();
        let files = files::Files::open(files::Config {
            sms: open("sms"),
            interface: None,
            settings: open("settings"),
            markers: open("markers"),
        })
        .unwrap();
        let inputs = a22x_profile_io::Files::open(a22x_profile_io::Config {
            run: open("run"),
            policy: open("policy"),
            catalogues: open("catalogues"),
            data: Some(fs::File::open(dir.join("policy/index")).unwrap()),
        })
        .unwrap();
        let store = a22x_profile_io::open_records(|| folder(dir.join("homes"))).unwrap();
        let profiles = crate::profiles::Profiles::new(inputs, store).unwrap();
        Parts {
            files,
            link: None,
            profiles: profiles_too.then_some(profiles),
        }
    }

    fn owner(&self, slot: Slot) -> Binding {
        Binding {
            slot,
            generation: self.generations[slot as usize],
        }
    }

    /// The tray or the card reports another state, as Manager::update hands
    /// it over: the old line first, then the new one.
    fn put(&mut self, slot: Slot, card: Status) {
        let i = slot as usize;
        if self.cards[i] == Status::Ready {
            let old = self.owner(slot);
            self.data.interrupt(&mut self.work, old).unwrap();
        }
        self.cards[i] = card;
        self.events[i] += 1;
        self.generations[i] += 1;
        self.ready_at[i] = None;
        if card == Status::Ready {
            self.ready_at[i] = Some(self.now);
            let owner = self.owner(slot);
            self.data.bind(&mut self.work, owner).unwrap();
        }
    }

    fn line(&self, slot: Slot) -> Option<Radio> {
        let i = slot as usize;
        let on = self.network[i];
        let owner = match slot {
            Slot::One => Witness::Primary(self.events[0] as u32),
            Slot::Two => Witness::Secondary(Generation {
                serial: self.events[1],
                card: CardKey {
                    run_ns: 8_000_000,
                    epoch: 5,
                    card_event: self.events[1],
                },
            }),
        };
        let (status, unlock) = match self.cards[i] {
            Status::Ready if on => (LineState::Home, 1),
            Status::Ready => (LineState::Searching, 1),
            Status::Pin => (LineState::Pin, 2),
            Status::Puk => (LineState::Puk, 4),
            Status::Blocked | Status::Locked => (LineState::Pin, 0),
            _ => return None,
        };
        let served = self.cards[i] == Status::Ready && on;
        Some(Radio {
            owner,
            status,
            card: self.cards[i],
            unlock,
            registration: self.packet[i]
                .filter(|_| served)
                .map_or(u32::from(served), |p| p.1),
            access: if served { 1 << 14 } else { 0 },
            packet: if served { 2 } else { 1 },
            packet_code: self.packet[i].filter(|_| served).map(|p| p.0),
            packet_act: served.then_some(33),
            circuit: served,
            quality: (0, false),
            modem_state: None,
        })
    }

    fn turn(&mut self, call: bool) {
        self.now += 1;
        for slot in Slot::ALL {
            if self.ready_at[slot as usize].is_some_and(|at| self.now >= at + READ) {
                let home = a22x_profile_service::Home::new("00101").unwrap();
                self.data.set_card_home(self.owner(slot), home);
            }
        }
        self.data.follow_cards(self.cards.map(Some), call, None);
        self.move_lane(call);
        let lines = Slot::ALL.map(|s| self.line(s));
        self.data.refresh(&mut self.work, lines).unwrap();
    }

    /// The part of the modem: the data follows the chosen SIM once that SIM
    /// has a network. The files and their modes are those of the module.
    fn move_lane(&mut self, call: bool) {
        let to = self.data.data_sim().filter(|&slot| {
            let i = slot as usize;
            !call && slot != self.lane && self.cards[i] == Status::Ready && self.network[i]
        });
        self.wanted = to.map_or(0, |_| self.wanted + 1);
        let Some(to) = to.filter(|_| self.wanted >= MOVE) else {
            return;
        };
        let fail = match self.modem {
            Lane::Silent => return,
            Lane::Refuses => 1,
            Lane::Moves => {
                self.lane = to;
                0
            }
        };
        let text = format!(
            "lane={} phase=0 want=0 step=0 fail={fail} switches={}\n",
            self.lane as u8, self.now
        );
        fs::write(self.dir.join("sms/data_lane"), text).unwrap();
    }

    /// What this service asks of the data side before a line may register.
    fn may_register(&self, slot: Slot) -> bool {
        self.data.line_home(self.owner(slot)).is_some()
            && !self.data.lane_moving(1 + self.now * TICK)
    }

    /// The turn in which each of the two becomes possible: the VoLTE client,
    /// and the data on this SIM.
    fn readiness(&mut self, slot: Slot) -> (Option<u64>, Option<u64>) {
        let (mut voice, mut data) = (None, None);
        for _ in 0..LAST {
            self.turn(false);
            if voice.is_none() && self.may_register(slot) {
                voice = Some(self.now);
            }
            let pending =
                self.data.lane_profile(self.owner(slot)) == service::net::ProfileWork::Pending;
            if data.is_none() && self.data.data_sim() == Some(slot) && !pending {
                data = Some(self.now);
            }
        }
        (voice, data)
    }

    fn stored(&self) -> String {
        fs::read_to_string(self.dir.join("settings/data-sim")).unwrap()
    }
}

fn peer(slot: Slot) -> Slot {
    Slot::ALL[1 - slot as usize]
}

/// (state of the neighbour, does it find a network)
const NEIGHBOURS: [(Status, bool); 10] = [
    (Status::Ready, true),
    (Status::Ready, false),
    (Status::Absent, false),
    (Status::NoReport, false),
    (Status::Unknown, false),
    (Status::Error, false),
    (Status::Pin, false),
    (Status::Puk, false),
    (Status::Blocked, false),
    (Status::Locked, false),
];

/// A line is ready when its own card has been read. The one thing that it may
/// wait for is a move of the data which the modem is really making.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn the_time_of_a_line_does_not_depend_on_its_neighbour() {
    println!("slot\tdata-sim\tneighbour\tnetwork\tmodem\tvoice\tdata");
    let mut wrong = Vec::new();
    for slot in Slot::ALL {
        for choice in Slot::ALL {
            for (state, network) in NEIGHBOURS {
                for (modem, name) in [
                    (Lane::Moves, "moves"),
                    (Lane::Refuses, "refuses"),
                    (Lane::Silent, "silent"),
                ] {
                    let mut phone = Phone::new(choice);
                    phone.modem = modem;
                    phone.network[peer(slot) as usize] = network;
                    phone.put(peer(slot), state);
                    phone.put(slot, Status::Ready);
                    let (voice, data) = phone.readiness(slot);
                    println!(
                        "{}\t{}\t{state:?}\t{network}\t{name}\t{voice:?}\t{data:?}",
                        slot.number(),
                        choice.number()
                    );
                    // Where the data has to go, and whether it can go there.
                    let alone = state == Status::Absent;
                    let target = if alone { slot } else { choice };
                    let moves = target == Slot::Two && (target == slot || network);
                    let limit = match modem {
                        _ if !moves => READ,
                        Lane::Moves | Lane::Refuses => MOVE + 1,
                        // Counted from the first moment the line is ready.
                        Lane::Silent => READ + PATIENCE,
                    };
                    if voice.is_none_or(|at| at > limit) || !moves && voice != Some(READ) {
                        wrong.push((slot, choice, state, network, name, "voice", voice));
                    }
                    // With two ready cards the profile of SIM2 comes from the
                    // lookup of the pair in the modem, which is not here.
                    let paired = slot == Slot::Two && state == Status::Ready;
                    if data.is_some() != (target == slot && !paired) {
                        wrong.push((slot, choice, state, network, name, "data", data));
                    }
                    assert_eq!(phone.stored(), format!("{}\n", choice.number()));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_pair_becomes_one_card_and_a_pair_again_without_a_restart() {
    for gone in Slot::ALL {
        for choice in Slot::ALL {
            let stays = peer(gone);
            let mut phone = Phone::new(choice);
            for slot in Slot::ALL {
                phone.put(slot, Status::Ready);
            }
            for _ in 0..50 {
                phone.turn(false);
            }
            assert_eq!(phone.data.data_sim(), Some(choice));
            let kept = phone.owner(stays);
            let home = phone.data.line_home(kept);
            assert!(home.is_some());

            // Pulled during a call of the other card: nothing moves before
            // the end of the call.
            phone.put(gone, Status::Absent);
            for _ in 0..20 {
                phone.turn(true);
                assert_eq!(phone.data.data_sim(), Some(choice));
                assert!(phone.data.line_home(kept) == home);
            }
            for _ in 0..20 {
                phone.turn(false);
                assert!(phone.data.line_home(kept) == home);
            }
            assert_eq!(phone.data.data_sim(), Some(stays));
            assert_eq!(phone.stored(), format!("{}\n", choice.number()));

            // Back during a call: again only afterwards.
            phone.put(gone, Status::Ready);
            for _ in 0..20 {
                phone.turn(true);
                assert_eq!(phone.data.data_sim(), Some(stays));
            }
            for _ in 0..20 {
                phone.turn(false);
            }
            assert_eq!(phone.data.data_sim(), Some(choice));
            assert_eq!(phone.owner(stays), kept);
            assert!(phone.data.line_home(kept) == home);
            for slot in Slot::ALL {
                assert!(phone.data.line_home(phone.owner(slot)).is_some());
            }
            assert_eq!(phone.stored(), format!("{}\n", choice.number()));
        }
    }
}

/// The person types the PIN or the PUK long after the start, or puts another
/// card into the slot of a blocked one. The line comes up then as after a
/// start, with every state of the other slot, and the other line neither waits
/// for it nor notices it.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_card_which_opens_late_comes_up_without_a_restart() {
    let mut wrong = Vec::new();
    for slot in Slot::ALL {
        let peer = peer(slot);
        for choice in Slot::ALL {
            for (state, network) in NEIGHBOURS {
                for lock in [Status::Pin, Status::Puk, Status::Blocked] {
                    let case = (slot, choice, state, network, lock);
                    let mut phone = Phone::new(choice);
                    phone.network[peer as usize] = network;
                    phone.put(peer, state);
                    phone.put(slot, lock);
                    let before = phone.readiness(peer).0;
                    // The other line has started meanwhile, if it can at all.
                    if before.is_some() != (state == Status::Ready) {
                        wrong.push((case, "the other line", before));
                    }
                    assert!(!phone.may_register(slot), "{case:?}");
                    let kept = phone.owner(peer);
                    let home = phone.data.line_home(kept);

                    phone.put(slot, Status::Ready);
                    let start = phone.now;
                    for _ in 0..20 {
                        phone.turn(false);
                        assert!(phone.data.line_home(kept) == home, "{case:?}");
                    }
                    assert!(phone.data.line_home(phone.owner(slot)).is_some());
                    phone.now = phone.now.max(start);
                    let late = phone.readiness(slot).0.map(|at| at - start);
                    if late.is_none_or(|at| at > MOVE + READ + 1) {
                        wrong.push((case, "this line", late));
                    }
                    let alone = state == Status::Absent;
                    let target = if alone { slot } else { choice };
                    assert_eq!(phone.data.data_sim(), Some(target), "{case:?}");
                    assert_eq!(phone.owner(peer), kept);
                    assert_eq!(phone.stored(), format!("{}\n", choice.number()));

                    // And locked again, as after a new start with its PIN on.
                    phone.put(slot, Status::Pin);
                    for _ in 0..20 {
                        phone.turn(false);
                        assert!(phone.data.line_home(kept) == home, "{case:?}");
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Both SIMs share one tray: both leave, and only one is put back.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn both_cards_leave_and_only_one_returns() {
    for back in Slot::ALL {
        for choice in Slot::ALL {
            let mut phone = Phone::new(choice);
            for slot in Slot::ALL {
                phone.put(slot, Status::Ready);
            }
            for _ in 0..50 {
                phone.turn(false);
            }
            for slot in Slot::ALL {
                phone.put(slot, Status::Absent);
            }
            for _ in 0..30 {
                phone.turn(false);
            }
            phone.put(back, Status::Ready);
            let start = phone.now;
            let (voice, data) = phone.readiness(back);
            assert!(voice.is_some() && data.is_some());
            assert!(voice.unwrap() >= start + READ);
            assert_eq!(phone.data.data_sim(), Some(back));
            assert_eq!(phone.stored(), format!("{}\n", choice.number()));
        }
    }
}

/// A phone which starts with a card in one slot only, chosen for data or not.
/// Every step up to the first registration is there without the other slot:
/// the LTE profile from the card's own number, its home network, the data on
/// this SIM and an access point of the same network.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn one_card_alone_gets_its_profile_home_and_access_point() {
    for slot in Slot::ALL {
        for choice in Slot::ALL {
            let mut phone = Phone::new(choice);
            phone.put(peer(slot), Status::Absent);
            phone.put(slot, Status::Ready);
            // Before the radio finds a network, from the first six digits.
            phone.network[slot as usize] = false;
            phone.turn(false);
            let access = phone.data.new_card_access(*b"001019").unwrap();
            assert!(access.body.is_some());
            assert_eq!(access.home, "00101");
            let (_, name, ..) = access.apn.unwrap();
            assert_eq!(name, "data.test");

            phone.network[slot as usize] = true;
            let (voice, data) = phone.readiness(slot);
            assert!(voice.is_some() && data.is_some());
            let home = phone.data.line_home(phone.owner(slot)).unwrap();
            // Its operator is known as well: Wi-Fi calling is offered by it.
            assert!(phone.data.label_home(phone.owner(slot)) == Some(home));
            assert!(phone.data.label_home(phone.owner(peer(slot))).is_none());
            assert_eq!(home.as_str(), access.home);
            assert_eq!(phone.data.data_sim(), Some(slot));
            assert_eq!(phone.data.profiles.lone_choice(home), Some("data.test"));
            assert_eq!(phone.stored(), format!("{}\n", choice.number()));
        }
    }
}

/// The writer of this phone, with the marker of a request of the other SIM
/// that waits for its answer.
fn writer(phone: &mut Phone, other: Slot) -> (PathBuf, crate::transport::Attempt) {
    let owner = phone.owner(other);
    let (mut io, root) = crate::transport::Transport::interface_fixture(owner);
    let voice = crate::transport::OpKind::ImsVoice;
    let call = io.reserve_op(owner, 5, 0, voice).unwrap();
    phone.work = Work::new(Some(io));
    (root, call)
}

fn markers(root: &std::path::Path) -> usize {
    fs::read_dir(root).unwrap().count()
}

impl Phone {
    /// As Manager::data_failed does it.
    fn renew(&mut self, lines: Option<[Option<Binding>; 2]>) -> Result<()> {
        let owners = lines.unwrap_or(self.data.owners());
        let (dir, now) = (self.dir.clone(), clock().unwrap().boot_ns);
        self.data.renew(
            &mut self.work,
            owners,
            lines.is_some(),
            now,
            |profiles| Some(Phone::parts(&dir, profiles)),
            |marker| fs::remove_file(marker).is_ok(),
        )
    }
}

/// The modem never answers a move of the data. Before, the service ended for
/// both SIMs. Now the data starts again, and everything else goes on: the
/// writer, the request of the other SIM, both cards and their home networks.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn an_unknown_effect_of_the_data_ends_only_the_data() {
    use crate::transport::OpKind;
    for choice in Slot::ALL {
        for kind in [OpKind::DataSwitch, OpKind::DataSetup, OpKind::DataNm] {
            let mut phone = Phone::new(choice);
            for slot in Slot::ALL {
                phone.put(slot, Status::Ready);
            }
            for _ in 0..50 {
                phone.turn(false);
            }
            let (root, call) = writer(&mut phone, peer(choice));
            let owners = Slot::ALL.map(|s| Some(phone.owner(s)));
            let homes = owners.map(|o| phone.data.line_home(o.unwrap()));
            assert!(homes.iter().all(Option::is_some));

            let io = phone.work.io().unwrap();
            io.reserve_op(owners[choice as usize].unwrap(), 6, 0, kind)
                .unwrap();
            io.data_unknown();
            assert!(io.ready().is_err() && markers(&root) == 2);
            let lines = Slot::ALL.map(|s| phone.line(s));
            assert_eq!(
                phone.data.resting_turn(&mut phone.work, lines),
                Err(Error::Aborted)
            );
            phone.renew(None).unwrap();
            // The first new start does not wait, and the other SIM may write.
            assert!(!phone.data.resting());
            let io = phone.work.io().unwrap();
            assert!(io.ready().is_ok() && markers(&root) == 1);
            io.settle(call).unwrap();
            assert_eq!(phone.data.owners(), owners);
            for (owner, home) in owners.into_iter().zip(homes) {
                assert!(phone.data.line_home(owner.unwrap()) == home);
            }
            for _ in 0..50 {
                phone.turn(false);
            }
            assert_eq!(phone.data.data_sim(), Some(choice));
            assert!(phone.work.io().unwrap().ready().is_ok());

            // A second error soon after it: the radio, the cards and the
            // homes stay visible while the data rests, and nothing is asked.
            phone.work.io().unwrap().data_unknown();
            phone.renew(None).unwrap();
            assert!(phone.data.resting() && phone.work.io().unwrap().ready().is_ok());
            phone.turn(false);
            assert_eq!(phone.data.radio_on(), Some(true));
            for (owner, home) in owners.into_iter().zip(homes) {
                let owner = owner.unwrap();
                assert!(phone.data.line_home(owner) == home);
                assert!(phone.data.connect_waits(owner));
            }
            let _ = fs::remove_dir_all(root);
        }
    }
}

/// A card is pulled in the very moment its connection is being set up. The
/// other SIM keeps its line, and gets the data as the only card.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_card_pulled_while_its_link_is_set_up_ends_only_its_data() {
    for gone in Slot::ALL {
        let mut phone = Phone::new(gone);
        for slot in Slot::ALL {
            phone.put(slot, Status::Ready);
        }
        for _ in 0..50 {
            phone.turn(false);
        }
        let stays = peer(gone);
        let (root, _) = writer(&mut phone, stays);
        let (old, kept) = (phone.owner(gone), phone.owner(stays));
        let home = phone.data.line_home(kept);
        let io = phone.work.io().unwrap();
        let attempt = io
            .reserve_op(old, 6, 0, crate::transport::OpKind::DataSetup)
            .unwrap();
        let op = Operation {
            binding: old,
            serial: 6,
        };
        phone.data.live = Some((op, attempt, phone.data.sample.unwrap()));
        assert!(phone.data.interrupt(&mut phone.work, old).is_err());
        let mut left = [None; 2];
        left[stays as usize] = Some(kept);
        phone.renew(Some(left)).unwrap();
        assert!(phone.work.io().unwrap().ready().is_ok() && markers(&root) == 1);
        phone.cards[gone as usize] = Status::Unknown;
        phone.put(gone, Status::Absent);
        for _ in 0..50 {
            phone.turn(false);
        }
        assert_eq!(phone.data.owners(), left);
        assert!(home.is_some() && phone.data.line_home(kept) == home);
        assert_eq!(phone.data.data_sim(), Some(stays));
        // The card comes back: a line like any other.
        phone.put(gone, Status::Ready);
        for _ in 0..50 {
            phone.turn(false);
        }
        assert!(phone.data.line_home(phone.owner(gone)).is_some());
        assert_eq!(phone.data.data_sim(), Some(gone));
        let _ = fs::remove_dir_all(root);
    }
}

/// A call or a message in doubt has stopped the writer. A new start of the
/// data must not open it again.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn the_data_never_frees_a_writer_stopped_by_something_else() {
    let mut phone = Phone::new(Slot::One);
    phone.put(Slot::One, Status::Ready);
    phone.put(Slot::Two, Status::Ready);
    phone.turn(false);
    let (root, _) = writer(&mut phone, Slot::Two);
    let io = phone.work.io().unwrap();
    io.unknown();
    io.data_unknown();
    assert!(!io.data_in_doubt());
    assert_eq!(phone.renew(None), Err(Error::InProgress));
    assert!(phone.work.io().unwrap().ready().is_err() && markers(&root) == 1);
    let _ = fs::remove_dir_all(root);
}

/// Live 25.12.2026, a start of the phone: the line was at home, its packet
/// report was not known, and each request for data was refused at once. Now it
/// waits, on either SIM and whatever is in the other slot, also after a loss of
/// the network, flight mode or another card. Abroad there is an answer.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_request_waits_while_the_packet_registration_is_unknown() {
    for slot in Slot::ALL {
        for (state, network) in NEIGHBOURS {
            let case = format!("{slot:?} next to {state:?} {network}");
            let mut phone = Phone::new(slot);
            phone.put(slot, Status::Ready);
            phone.put(peer(slot), state);
            phone.network[peer(slot) as usize] = network;
            phone.packet[slot as usize] = None;
            let turns = |phone: &mut Phone| (0..60).for_each(|_| phone.turn(false));
            turns(&mut phone);
            assert_eq!(phone.data.data_sim(), Some(slot), "{case}");
            let waits = |phone: &Phone| phone.data.connect_waits(phone.owner(slot));
            // The address is there already, as in that start.
            let address = |phone: &mut Phone| {
                let sample = phone.data.sample.as_mut().unwrap();
                sample.session =
                    Some(files::Session::parse("test 2001:db8::1 v4=192.0.2.1").unwrap());
                sample.owner = Some(slot);
            };
            address(&mut phone);
            assert!(phone.data.unregistered(slot) && waits(&phone), "{case}");
            for known in [(2, 1), (6, 5)] {
                phone.packet[slot as usize] = Some(known);
                phone.turn(false);
                address(&mut phone);
                assert!(!phone.data.unregistered(slot), "{case} {known:?}");
                // SIM2 still waits for its interface, which is not here.
                assert_eq!(waits(&phone), slot == Slot::Two, "{case} {known:?}");
            }
            // The network is lost and found, then the card changes.
            phone.network[slot as usize] = false;
            phone.turn(false);
            assert!(phone.data.unregistered(slot) && waits(&phone), "{case}");
            phone.network[slot as usize] = true;
            phone.turn(false);
            assert!(!phone.data.unregistered(slot), "{case}");
            phone.packet[slot as usize] = None;
            phone.put(slot, Status::Absent);
            phone.turn(false);
            phone.put(slot, Status::Ready);
            turns(&mut phone);
            assert!(phone.data.unregistered(slot) && waits(&phone), "{case}");
        }
    }
}
