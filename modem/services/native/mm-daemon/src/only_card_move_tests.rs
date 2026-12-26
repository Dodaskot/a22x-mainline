// SPDX-License-Identifier: GPL-2.0-or-later
//! A move of the data for one usable card, through the real checks: the
//! records of the module at their real paths, `Source`, the writer with its
//! journal, `Context::switch_ready` and the file that gets the command. Only
//! the module and the modem behind that file are synthetic, and there is no
//! NetworkManager on the private bus.
use super::*;
use crate::{
    admission::Admission as Policy,
    nodes::Nodes,
    source::Source,
    startup_tests::Fixture,
    transport::{Configuration, Transport},
};
use a22x_mm_sim_state::Status;
use a22x_telephony::{backend::Backend, subscription::Line};
use std::{
    fs::{self, DirBuilder, Permissions},
    num::NonZeroU32,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

const RUN: u64 = 41_333_789_012;
const DEBUG: &str = "/sys/kernel/debug";
const FIRST: &str = "\nd17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012\n";

fn word(card: Status) -> &'static str {
    match card {
        Status::Ready => "READY",
        Status::Absent => "CARD_NOT_PRESENT",
        Status::Pin => "PIN_REQUIRED",
        Status::NoReport => "NO_REPORT",
        _ => unreachable!(),
    }
}

struct Phone<'a> {
    bus: &'a Fixture,
    policy: Policy,
    root: PathBuf,
    cards: [Status; 2],
    events: [u32; 2],
    generations: [u64; 2],
    lane: Slot,
    switches: u32,
    /// What `Manager` says about the calls and about a loan.
    call: bool,
    loan: Option<(Slot, bool)>,
    source: Source,
    core: Backend,
    work: Work,
    data: Controller,
}

impl<'a> Phone<'a> {
    fn new(bus: &'a Fixture, choice: Slot, lane: Slot, cards: [Status; 2]) -> Self {
        assert_eq!(
            fs::metadata("/synthetic").unwrap().permissions().mode() & 0o777,
            0o700
        );
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("only-{n}"));
        let make = |path: &Path| {
            let _ = fs::remove_dir_all(path);
            DirBuilder::new().mode(0o700).create(path).unwrap();
        };
        make(&root);
        for name in [
            "settings",
            "markers",
            "run",
            "policy",
            "catalogues",
            "homes",
            "journal",
        ] {
            make(&root.join(name));
        }
        for name in ["a22x_sms", "a22x_ccci_runtime_probe"] {
            make(&Path::new(DEBUG).join(name));
        }
        let write = |name: &str, text: &str, mode| {
            fs::write(root.join(name), text).unwrap();
            fs::set_permissions(root.join(name), Permissions::from_mode(mode)).unwrap();
        };
        write(
            "settings/data-sim",
            &format!("{}\n", choice.number()),
            0o600,
        );
        write(
            "catalogues/serviceproviders.xml",
            "<serviceproviders format=\"2.0\"/>\n",
            0o644,
        );
        write(
            "catalogues/apns-conf.xml",
            "<apns version=\"8\"><apn carrier=\"Test\" mcc=\"001\" mnc=\"01\" apn=\"data.test\" \
             type=\"default,supl\"/></apns>\n",
            0o644,
        );
        write(
            "policy/index",
            r#"{"data_profiles_v1":{"00101":["ipv4v6","data.test"]}}"#,
            0o600,
        );
        for name in ["state", "home_head_v1", "dual_v1", "home_v1"] {
            write(&format!("homes/{name}"), "\n", 0o400);
        }
        let folder = |path: PathBuf| {
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(path)
        };
        for (name, mode) in [
            ("calls", 0o600),
            ("calls1", 0o400),
            ("sec", 0o400),
            ("inbox2", 0o400),
            ("inbox", 0o600),
            ("home_request_v1", 0o200),
            ("sim2_signal_v1", 0o400),
        ] {
            Self::node(name, "", mode);
        }
        let mut phone = {
            // The records have to be there before their readers.
            let (events, generations) = ([2, 9], [0; 2]);
            Self::records(cards, events);
            Self::lane_record(lane, 0, "0", 0);
            Self::apn_record("");
            let nodes = Nodes::system().unwrap();
            let uid = 0;
            let journal = root.join("journal");
            let config = Configuration::N084(&journal, &nodes, RUN);
            let io = Transport::attach(config, uid, 9).unwrap();
            let open = |name: &str| folder(root.join(name)).unwrap();
            let files = files::Files::open(files::Config {
                sms: folder(Path::new(DEBUG).join("a22x_sms")).unwrap(),
                interface: None,
                settings: open("settings"),
                markers: open("markers"),
            })
            .unwrap();
            let inputs = a22x_profile_io::Files::open(a22x_profile_io::Config {
                run: open("run"),
                policy: open("policy"),
                catalogues: open("catalogues"),
                data: Some(fs::File::open(root.join("policy/index")).unwrap()),
            })
            .unwrap();
            let store = a22x_profile_io::open_records(|| folder(root.join("homes"))).unwrap();
            let profiles = crate::profiles::Profiles::new(inputs, store).unwrap();
            let mut data = Controller::new(files, None, profiles);
            // Nobody answers for NetworkManager here.
            data.service = service::Service::default().with_staged_links();
            Self {
                bus,
                policy: Policy::bench_without_link(),
                source: Source::new(nodes, 41_333, Some(RUN)).unwrap(),
                core: Backend::new(NonZeroU32::new(9).unwrap()),
                work: Work::new(Some(io)),
                data,
                root: root.clone(),
                cards: [Status::NoReport; 2],
                events,
                generations,
                lane,
                switches: 0,
                call: false,
                loan: None,
            }
        };
        phone.put(cards);
        phone
    }

    fn node(name: &str, text: &str, mode: u32) {
        let path = if name == "sim-card-status" {
            Path::new(DEBUG).join("a22x_ccci_runtime_probe").join(name)
        } else {
            Path::new(DEBUG).join("a22x_sms").join(name)
        };
        // The same inode: the service keeps to the files it has found.
        let _ = fs::set_permissions(&path, Permissions::from_mode(0o600));
        fs::write(&path, text).unwrap();
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn records(cards: [Status; 2], events: [u32; 2]) {
        let [one, two] = cards.map(word);
        let first = if cards[0] == Status::Ready {
            "registered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n"
        } else {
            "registered=0 domain=0 state=0 act=0 scg=0 rsrp=0 nr_rsrp=0\n"
        };
        Self::node(
            "state",
            &format!("stop=0 finished=0 error=0 blocked=0 t_first=41333 pdn=0{FIRST}{first}"),
            0o400,
        );
        Self::node(
            "sim-card-status",
            &format!(
                "SIM1 {one} events={} latest={one}\nSIM2 {two} events=1 latest={two}\n",
                events[0]
            ),
            0o400,
        );
        // Each change of the card is one epoch, and one event of its own.
        let (e, epoch) = (events[1], events[1] / 3);
        let witness = if cards[1] == Status::NoReport { 0 } else { e };
        let radio = if cards[1] == Status::Ready {
            format!(
                "cs_event={} ps_event={} epoch={epoch} events={} status={two} \
                 cs=2 ps=2 cs_act=33 ps_act=33",
                e + 1,
                e + 2,
                e + 2
            )
        } else {
            format!(
                "cs_event=0 ps_event=0 epoch={epoch} events={e} status={two} \
                 cs=-1 ps=-1 cs_act=-1 ps_act=-1"
            )
        };
        Self::node(
            "sim2_v2",
            &format!(
                "version=2 run_ns={RUN} channel=195 boundary={e} card_event={witness} {radio}\n"
            ),
            0o400,
        );
    }

    fn lane_record(lane: Slot, switches: u32, want: &str, fail: u32) {
        let cid = if lane == Slot::One { 1 } else { 5 };
        Self::node(
            "data_lane",
            &format!(
                "lane={} cid={cid} netif=0 phase=0 want={want} step=0 fail={fail} switches={switches} get=0/0 \
                 verdict=0/0 map=0/0 st=0 ims2=0/0/0 map3=0/0 sms2=0 sig2=0/0/0/0/18446744073709551615 \
                 apn0=1 named=0/0/0\n",
                lane as u8
            ),
            0o600,
        );
    }

    fn apn_record(name: &str) {
        let kind = if name.is_empty() { 0 } else { 6 };
        Self::node(
            "apn",
            &format!(
                "type=0x{kind:02x} apn={name} auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n"
            ),
            0o600,
        );
    }

    fn owner(&self, slot: Slot) -> Binding {
        Binding {
            slot,
            generation: self.generations[slot as usize],
        }
    }

    /// Another state of the tray, in the order of `Manager::update_lines`.
    fn put(&mut self, cards: [Status; 2]) {
        for i in 0..2 {
            if cards[i] != self.cards[i] {
                // The second counter also counts the registrations.
                self.events[i] += [1, 3][i];
            }
        }
        Self::records(cards, self.events);
        let lines = self.source.sample().unwrap();
        for slot in Slot::ALL {
            let i = slot as usize;
            if cards[i] == self.cards[i] {
                continue;
            }
            let old = self.owner(slot);
            if self.cards[i] == Status::Ready {
                self.data.interrupt(&mut self.work, old).unwrap();
                self.work.interrupt(&mut self.core, old).unwrap();
            }
            self.cards[i] = cards[i];
            self.generations[i] += 1;
            let owner = self.owner(slot);
            let state = lines[i].map_or(a22x_telephony::subscription::LineState::Absent, |l| {
                l.status
            });
            assert_eq!(
                state.unlocked(),
                cards[i] == Status::Ready,
                "{slot:?} {:?} {:?}",
                lines[i].map(|l| (l.card, l.status, l.unlock)),
                self.source.cards()
            );
            self.core.update_line(Line { owner, state }).unwrap();
            if cards[i] == Status::Ready {
                self.data.bind(&mut self.work, owner).unwrap();
                self.work.bind(owner, lines[i].unwrap().owner).unwrap();
                let home = a22x_profile_service::Home::new("00101").unwrap();
                self.data.set_card_home(owner, home);
            }
        }
    }

    /// One turn of the service, and the command that reached the module.
    fn turn(&mut self) -> Option<String> {
        let lines = self.source.sample().unwrap();
        for slot in Slot::ALL {
            if let Some(line) = lines[slot as usize] {
                let owner = self.owner(slot);
                let state = line.status;
                self.core.update_line(Line { owner, state }).unwrap();
            }
        }
        let bus = self.bus.owner.channel();
        bus.read_write(Some(Duration::ZERO)).unwrap();
        while let Some(message) = bus.pop_message() {
            self.data
                .dispatch(&mut self.work, &self.bus.owner, &message)
                .unwrap();
        }
        self.data
            .follow_cards(self.source.cards(), self.call, self.loan);
        let path = Path::new(DEBUG).join("a22x_sms/data_lane");
        let before = fs::read_to_string(&path).unwrap();
        self.data
            .poll(
                &mut self.work,
                lines,
                &self.bus.owner,
                &self.policy,
                (
                    &self.source,
                    &self.core,
                    None,
                    self.cards[0] == Status::Ready,
                ),
            )
            .or_else(|e| match e {
                Error::InProgress | Error::Stale | Error::WrongState => Ok(()),
                e => Err(format!(
                    "{e:?}: policy {:?} writer {:?} service {:?} files {:?} profiles {}/{} link {} pending {:?} live {} in {}",
                    self.policy.current(&self.bus.owner).is_ok(),
                    self.work.io().map(|io| io.ready()),
                    self.data.service.uncertain(),
                    self.data.files.uncertain(),
                    self.data.profiles.idle(),
                    self.data.profiles.awaiting_primary(),
                    self.data.link.0.is_ok(),
                    self.data.service.pending(),
                    self.data.live.is_some(),
                    fs::read_to_string(&path).unwrap(),
                )),
            })
            .unwrap();
        let after = fs::read_to_string(&path).unwrap();
        if before == after {
            return None;
        }
        // The command lies over the first bytes of the old record.
        let n = (1..before.len())
            .find(|&n| after[n..] == before[n..])
            .unwrap();
        Some(after[..n].to_owned())
    }

    /// The rules of d18_write in the module n131, for the two commands which
    /// it knows for a move. `lane-model.sh` holds the module's own code
    /// against the same commands.
    fn module(&mut self, command: &str) {
        let words: Vec<_> = command.split_ascii_whitespace().collect();
        let to = match words[..] {
            ["0"] => Slot::One,
            ["1", "ip" | "ipv6" | "ipv4v6", name] if !name.is_empty() => Slot::Two,
            _ => panic!("the module refuses {command:?}"),
        };
        assert_ne!(to, self.lane);
        self.lane = to;
        self.switches += 1;
        Self::lane_record(to, self.switches, "0", 0);
    }

    fn run(&mut self, seconds: u64) -> Vec<String> {
        let mut sent = Vec::new();
        for _ in 0..seconds * 6 {
            if let Some(command) = self.turn() {
                self.module(&command);
                sent.push(command);
            }
            std::thread::sleep(Duration::from_millis(160));
        }
        sent
    }
}

impl Phone<'_> {
    /// Why nothing moves, for a failed run.
    fn state(&self) -> String {
        let d = &self.data;
        let bus = &self.bus.owner;
        let only = Slot::ALL.map(|s| d.only_home(self.owner(s)).map(|h| h.is_some()));
        format!(
            "lane {:?} profiles idle={} awaiting={} pending={:?} reply={} flight={} resample={} \
             staged={} confirm={} refusal={:?} only={only:?} cards={:?} policy={} sample={:?}",
            d.lane_notes.last,
            d.profiles.idle(),
            d.profiles.awaiting_primary(),
            d.service.pending(),
            d.service.reply_serial().is_some(),
            d.service.in_flight(),
            d.resample,
            d.staged.is_some(),
            d.request_confirm.is_some(),
            d.refusal_note,
            self.source.cards(),
            self.policy.current(bus).is_ok(),
            d.sample
                .map(|s| (s.selected, s.stand_in, s.lane, s.radio_on)),
        )
    }
}

impl Drop for Phone<'_> {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// This service has its name on the bus. NetworkManager is not running.
fn served() -> Fixture {
    let bus = Fixture::new().unwrap();
    crate::ownership::claim(&bus.owner, &["org.freedesktop.ModemManager1"], None).unwrap();
    bus
}

#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn the_one_usable_card_gets_the_data_through_the_real_checks() {
    use Status::{Absent, Pin, Ready};
    let bus = served();
    for (cards, choice, lane, expected) in [
        // Only SIM2, chosen or not, after a start: the lane is on SIM1.
        ([Absent, Ready], Slot::Two, Slot::One, "1 ipv4v6 data.test"),
        ([Absent, Ready], Slot::One, Slot::One, "1 ipv4v6 data.test"),
        // Only SIM1 while the lane is on SIM2.
        ([Ready, Absent], Slot::One, Slot::Two, "0"),
        ([Ready, Absent], Slot::Two, Slot::Two, "0"),
        // A locked neighbour keeps the choice, and does not hold it up.
        ([Pin, Ready], Slot::Two, Slot::One, "1 ipv4v6 data.test"),
        ([Ready, Pin], Slot::One, Slot::Two, "0"),
    ] {
        let mut phone = Phone::new(&bus, choice, lane, cards);
        let sent = phone.run(4);
        assert_eq!(sent, [expected], "{cards:?} {choice:?}");
        assert!(phone.work.io().unwrap().ready().is_ok());
        let slot = if cards[0] == Ready {
            Slot::One
        } else {
            Slot::Two
        };
        assert_eq!(phone.data.carrier(), Some(slot));
    }
}

/// The tray while the phone runs. SIM2 carried the data and is pulled: SIM1
/// gets it back. The same for a SIM1 which is pulled with the data on it.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn a_pulled_card_leaves_the_data_to_the_other_one() {
    use Status::{Absent, NoReport, Ready};
    let bus = served();
    for (gone, expected) in [(Slot::Two, "0"), (Slot::One, "1 ipv4v6 data.test")] {
        let mut phone = Phone::new(&bus, gone, gone, [Ready; 2]);
        assert_eq!(phone.run(1), [""; 0]);
        // The tray is moving: nobody knows yet what the slot will hold.
        let mut cards = [Ready; 2];
        cards[gone as usize] = NoReport;
        phone.put(cards);
        assert_eq!(phone.run(2), [""; 0], "{gone:?}");
        cards[gone as usize] = Absent;
        phone.put(cards);
        let sent = phone.run(4);
        assert_eq!(sent, [expected], "{gone:?} {}", phone.state());
        let stays = Slot::ALL[1 - gone as usize];
        assert_eq!(phone.data.carrier(), Some(stays));
        assert!(phone.work.io().unwrap().ready().is_ok());
        // The choice of the user is still in its file.
        assert_eq!(
            fs::read_to_string(phone.root.join("settings/data-sim")).unwrap(),
            format!("{}\n", gone.number())
        );
    }
}

/// SIM1 stands in for the chosen SIM2, and gives the data back. The choice of
/// the user stays in its file all the time.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn a_loan_moves_the_data_and_not_the_choice() {
    let bus = served();
    let mut phone = Phone::new(&bus, Slot::Two, Slot::Two, [Status::Ready; 2]);
    Phone::apn_record("data.test");
    assert_eq!(phone.run(1), [""; 0]);
    // A call is not disturbed, except the one which the loan is for.
    (phone.loan, phone.call) = (Some((Slot::One, false)), true);
    assert_eq!(phone.run(2), [""; 0]);
    assert!(!phone.data.borrowed() && phone.data.data_sim() == Some(Slot::Two));
    phone.call = false;
    assert_eq!(phone.run(4), ["0"], "{}", phone.state());
    assert!(phone.data.borrowed());
    assert_eq!(phone.data.carrier(), Some(Slot::One));
    assert_eq!(phone.data.data_sim(), Some(Slot::One));
    assert_eq!(phone.data.internet_role(Slot::One), Some("stand-in"));
    // The networks of the pair keep following the choice.
    assert_eq!(phone.data.mode_sim(), Some(Slot::Two));
    assert_eq!(phone.data.stored_sim(), Some(Slot::Two));
    // The way back waits for the end of a call, too.
    (phone.loan, phone.call) = (None, true);
    phone.run(1);
    assert!(phone.data.borrowed() && phone.data.data_sim() == Some(Slot::One));
    phone.call = false;
    phone.run(1);
    assert!(!phone.data.borrowed());
    assert_eq!(phone.data.data_sim(), Some(Slot::Two));
    assert_eq!(phone.data.internet_role(Slot::Two), Some("chosen"));
    assert_eq!(
        fs::read_to_string(phone.root.join("settings/data-sim")).unwrap(),
        "2\n"
    );
    assert!(phone.work.io().unwrap().ready().is_ok());
}

/// The call which the loan is for goes on while the data comes to its SIM.
/// Without the consent, the same call keeps the lane where it is.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn the_data_comes_to_the_sim_of_a_running_call_only_with_consent() {
    use a22x_telephony::backend::{CallState, Reason, State};
    let bus = served();
    for consent in [false, true] {
        let mut phone = Phone::new(&bus, Slot::Two, Slot::Two, [Status::Ready; 2]);
        Phone::apn_record("data.test");
        phone.run(1);
        let owner = phone.owner(Slot::One);
        let id = phone.core.incoming(owner, 1, "0000".into(), None).unwrap();
        phone
            .core
            .call_observed(owner, id, CallState::Active, Reason::Accepted)
            .unwrap();
        phone.call = true;
        phone.loan = Some((Slot::One, true));
        phone.work.call_data = consent.then_some(owner);
        let sent = phone.run(4);
        let expected: &[&str] = if consent { &["0"] } else { &[] };
        assert_eq!(sent, expected, "{consent} {}", phone.state());
        assert!(matches!(
            phone.core.object(id).unwrap().state,
            State::Call(CallState::Active, _)
        ));
    }
}

/// A SIM which is pulled during a loan leaves the other one as the only card.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn the_only_card_goes_before_a_loan() {
    use Status::{Absent, Ready};
    let bus = served();
    let mut phone = Phone::new(&bus, Slot::Two, Slot::Two, [Ready; 2]);
    Phone::apn_record("data.test");
    phone.loan = Some((Slot::One, false));
    assert_eq!(phone.run(4), ["0"]);
    phone.put([Ready, Absent]);
    assert_eq!(phone.run(2), [""; 0]);
    assert!(!phone.data.borrowed() && phone.data.carrier() == Some(Slot::One));
    // The loan of a card which is gone counts for nothing.
    phone.put([Absent, Ready]);
    phone.run(1);
    assert_eq!(phone.data.data_sim(), Some(Slot::Two));
}

/// Two cards, and the modem has no answer yet about the network of SIM1: its
/// lookup waits for the other card. The data returns to SIM1 all the same.
#[test]
#[ignore = "isolated synthetic UID 0 / GID 0 with an empty /sys/kernel/debug"]
fn the_data_returns_to_sim1_before_its_lookup_has_an_answer() {
    let bus = served();
    let mut phone = Phone::new(&bus, Slot::One, Slot::Two, [Status::Ready; 2]);
    // The module has the access point already, so the plain command is due.
    Phone::apn_record("data.test");
    let owner = phone.owner(Slot::One);
    assert_eq!(phone.run(4), ["0"], "{}", phone.state());
    assert!(phone.data.profiles.primary_home(owner).is_none());
    assert!(phone.data.primary_access(owner).unwrap().apn.is_some());
}

/// The record of a healthy module, as `working_port` wants it.
fn healthy_port() {
    let path = Path::new(DEBUG).join("a22x_sms/state");
    let text = fs::read_to_string(&path).unwrap();
    Phone::node(
        "state",
        &format!(
            "{text}irq_rc=0 sms_seen=0 sms_acked=0 sms_bad=0 d17d_lost=0\n\
             d17q_seq0=0 d17q_seq1=0 d17q_bad0=0 d17q_bad1=0\n\
             d17c_ready=1 d17c_uncertain=0\n"
        ),
        0o400,
    );
}

/// 24.12., 13:18:55: one message sent from SIM2, over IMS. At 13:20:19 its
/// IMS session was closed, and no other one followed.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_message_holds_the_next_ims_session_only_while_it_is_on_its_way() {
    use crate::transport::OpKind;
    use a22x_ims_runtime::iface;
    let bus = Fixture::new().unwrap();
    // The answer comes, never, or after its request was given up.
    for (answered, late) in [(true, false), (false, false), (true, true)] {
        let mut phone = Phone::new(&bus, Slot::Two, Slot::Two, [Status::Absent, Status::Ready]);
        healthy_port();
        let owner = phone.owner(Slot::Two);
        let sample = iface::Sample {
            generation: iface::Generation {
                run_ns: RUN,
                epoch: u64::from(phone.events[1] / 3),
                card_event: u64::from(phone.events[1]),
            },
            sim_ready: true,
            ps_act: 33,
            ps: 2,
            helper_running: false,
            link: iface::Link::Missing,
        };
        let io = phone.work.io().unwrap();
        io.interface_ready(owner, sample).unwrap();
        for serial in 1..=2 {
            let asked = io.reserve_op(owner, serial, 1, OpKind::SmsSubmit).unwrap();
            let until = crate::engine::boottime().unwrap() + 5_000_000_000;
            io.write(asked, crate::transport::Output::Lookup, until)
                .unwrap();
            assert_eq!(
                io.interface_ready(owner, sample),
                Err(Error::InProgress),
                "a request on its way"
            );
            let row = format!("{serial} 70 040a020991\n");
            if answered && !late {
                Phone::node("calls1", &row, 0o400);
                io.scan().unwrap();
                while io.poll().unwrap().is_some() {}
            }
            io.settle(asked).unwrap();
            io.interface_ready(owner, sample)
                .unwrap_or_else(|e| panic!("answered={answered} late={late}: {e:?}"));
            if late {
                // It still belongs to that request, and is no obstacle after
                // its owner has taken it.
                Phone::node("calls1", &row, 0o400);
                io.scan().unwrap();
                while io.poll().unwrap().is_some() {}
                io.interface_ready(owner, sample).unwrap();
            }
        }
    }
}

/// 24.12., SIM2 put in alone after SIM1: the turn put its claims on the disk
/// for longer than the command may take, and Define was refused before the
/// write. The real port and journal, after each change of the tray, while the
/// data line has not moved yet.
#[test]
#[ignore = "requires an isolated UID 0 / GID 0 synthetic TMPDIR"]
fn a_slow_turn_after_a_change_of_the_tray_still_sends_the_ims_command() {
    use a22x_ims_runtime::iface;
    use Status::{Absent, Ready};
    let bus = Fixture::new().unwrap();
    let command = Path::new(DEBUG).join("a22x_sms/calls");
    let trays = [
        [Absent, Absent],
        [Ready, Absent],
        [Absent, Ready],
        [Ready, Ready],
    ];
    for from in trays {
        for to in trays.into_iter().filter(|t| t[1] == Ready) {
            for lane in Slot::ALL {
                let mut phone = Phone::new(&bus, Slot::Two, lane, from);
                phone.put([Absent, Absent]);
                phone.put(to);
                healthy_port();
                Phone::node("calls", "", 0o600);
                let owner = phone.owner(Slot::Two);
                let sample = iface::Sample {
                    generation: iface::Generation {
                        run_ns: RUN,
                        epoch: u64::from(phone.events[1] / 3),
                        card_event: u64::from(phone.events[1]),
                    },
                    sim_ready: true,
                    ps_act: 33,
                    ps: 2,
                    helper_running: false,
                    link: iface::Link::Missing,
                };
                let io = phone.work.io().unwrap();
                io.interface_ready(owner, sample).unwrap();
                let mut machine = iface::Interface::new(owner).unwrap();
                let begun = crate::engine::boottime().unwrap();
                let action = iface::Action::Define;
                let intent = machine.issue(owner, 1, begun, sample, action).unwrap();
                let marker = io.reserve_interface(owner, 1).unwrap();
                std::thread::sleep(Duration::from_millis(250));
                let until = begun + 20_000_000_000;
                let sent = io.submit_interface(marker, &mut machine, intent, sample, begun, until);
                assert!(sent.is_ok(), "{from:?} {to:?} {lane:?}: {:?}", sent.err());
                assert!(!fs::read_to_string(&command).unwrap().is_empty());
                // A deadline which has really passed still sends nothing.
                io.settle_interface(marker, 1).unwrap();
                Phone::node("calls", "", 0o600);
                let mut machine = iface::Interface::new(owner).unwrap();
                let intent = machine.issue(owner, 2, begun, sample, action).unwrap();
                let marker = io.reserve_interface(owner, 2).unwrap();
                let until = begun + 100_000_000;
                let sent = io.submit_interface(marker, &mut machine, intent, sample, begun, until);
                assert_eq!(sent.err(), Some(Error::Timeout));
                assert!(fs::read_to_string(&command).unwrap().is_empty());
            }
        }
    }
}
