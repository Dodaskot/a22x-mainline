//! Anonymous, synthetic records only. No system devices or bus connections.
use super::*;
use crate::transport::Template;

const RUN: u64 = 10_000_000;
const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const IDLE: &str =
    "type=0x06 apn=data.test auth=0x00 user_len=0 pass_len=0 pending=0 set=19 reopen=0\n";

fn parse(raw: &str) -> Result<Template> {
    Template::parse(OWNER, RUN, raw.as_bytes())
}

#[test]
fn template_is_anonymous_and_exactly_the_n086_record() {
    let empty = "type=0x00 apn= auth=0x00 user_len=0 pass_len=0 pending=0 set=0 reopen=0\n";
    assert_eq!(parse(empty).unwrap().revision, 0);
    assert_eq!(parse(IDLE).unwrap().revision, 19);
    assert!(parse(IDLE).unwrap().confirm(parse(IDLE).unwrap()).is_ok());
    let last = parse(&IDLE.replace("set=19", "set=4294967295")).unwrap();
    assert_eq!(last.revision.checked_add(1), None);
    for (a, b) in [
        ("type=0x06", "type=0x00"),
        ("auth=0x00", "auth=0x13"),
        ("user_len=0", "user_len=1"),
        ("pass_len=0", "pass_len=1"),
        ("pending=0", "pending=1"),
        ("reopen=0", "reopen=1"),
        ("data.test", ""),
        ("set=19", "set=019"),
        ("set=19", "set=4294967296"),
        ("set=19", "set=19 set=19"),
        ("reopen=0", "reopen=0 epoch=1"),
        ("reopen=0", "reopen=0\n"),
        ("\n", ""),
    ] {
        assert!(parse(&IDLE.replace(a, b)).is_err());
    }
}

#[test]
fn revision_alone_cannot_validate_a_changed_binding_or_template() {
    for case in 0..5 {
        let fresh = match case {
            0 => Template::parse(
                Binding {
                    generation: 8,
                    ..OWNER
                },
                RUN,
                IDLE.as_bytes(),
            ),
            1 => Template::parse(OWNER, RUN + 1, IDLE.as_bytes()),
            2 => parse(&IDLE.replace("set=19", "set=20")),
            3 => parse(&IDLE.replace("data.test", "other.test")),
            _ => parse(&IDLE.replace("type=0x06", "type=0x02")),
        }
        .unwrap();
        assert!(matches!(
            parse(IDLE).unwrap().confirm(fresh),
            Err(Error::Stale)
        ));
    }
    for (b, run) in [
        (OWNER, 0),
        (
            Binding {
                slot: Slot::Two,
                ..OWNER
            },
            RUN,
        ),
        (
            Binding {
                generation: 0,
                ..OWNER
            },
            RUN,
        ),
    ] {
        assert!(Template::parse(b, run, IDLE.as_bytes()).is_err());
    }
}

#[cfg(not(feature = "service"))]
mod private {
    use super::*;
    use std::fs::{self, DirBuilder, File};
    use std::io::Write;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "ctl-{}-{}",
                std::process::id(),
                clock().unwrap().realtime_ns
            ));
            DirBuilder::new().mode(0o700).create(&path).unwrap();
            let this = Self(path.join("n084"));
            DirBuilder::new().mode(0o700).create(&this.0).unwrap();
            this.write("state",b"stop=0 finished=0 error=0 blocked=0 t_first=10\nd17q_v=1 d17d_v=1 d17e_run=10000000 d17d_run=10000000\nregistered=12 domain=3 state=2 act=33 scg=0\n");
            this.write(
                "sim-card-status",
                b"SIM1 READY events=2 latest=READY\nSIM2 READY events=3 latest=READY\n",
            );
            this.write("sim2_v2",b"version=2 run_ns=10000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=33 ps_act=33\n");
            this
        }
        fn write(&self, name: &str, bytes: &[u8]) -> File {
            let mut fd = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(self.0.join(name))
                .unwrap();
            fd.write_all(bytes).unwrap();
            fd
        }
        fn nodes(&self) -> Nodes {
            Nodes::fixture(self.0.parent().unwrap(), self.0.metadata().unwrap().uid()).unwrap()
        }
        fn wire(&self) -> Wire {
            let mut io = Io::new(
                self.write("test-lock", b""),
                self.write("test-command", b""),
            )
            .unwrap();
            io.bind(OWNER).unwrap();
            Wire {
                nodes: self.nodes(),
                run: RUN,
                io,
                lines: [
                    Some(Line {
                        owner: OWNER,
                        witness: Some(Witness::Primary(2)),
                        sec: 0,
                    }),
                    None,
                ],
                calls: [0; 2],
                sec: 0,
                initial_sec: InitialSec(Some(0)),
                sms: None,
                sms_open: None,
                events: VecDeque::new(),
            }
        }
        fn unchanged(&self) {
            assert_eq!(self.0.join("test-command").metadata().unwrap().len(), 0);
            assert_eq!(fs::read(self.0.join("apn")).unwrap(), IDLE.as_bytes());
        }
    }

    #[test]
    fn wire_opens_two_read_only_fds_without_issuing_a_command() {
        let f = Fixture::new();
        f.write("apn", IDLE.as_bytes());
        let mut wire = f.wire();
        let reply = wire.apn_control(OWNER).unwrap();
        assert_eq!(
            (reply.owner, reply.run_ns, reply.revision),
            (OWNER, RUN, 19)
        );
        assert!(wire.events.is_empty());
        assert!(wire.nodes.read(Node::Apn).is_err());
        assert!(wire
            .apn_control(Binding {
                slot: Slot::Two,
                ..OWNER
            })
            .is_err());
        assert!(wire
            .apn_control(Binding {
                generation: 8,
                ..OWNER
            })
            .is_err());
        wire.lines[0].as_mut().unwrap().witness = Some(Witness::Primary(3));
        assert!(wire.apn_control(OWNER).is_err());
        f.unchanged();
    }

    #[test]
    fn missing_at_start_and_same_bytes_on_another_inode_are_not_readmitted() {
        let f = Fixture::new();
        let mut wire = f.wire();
        f.write("apn", IDLE.as_bytes());
        assert!(wire.apn_control(OWNER).is_err());
        let pinned = f.nodes();
        let fd = pinned.open(Node::Apn).unwrap();
        pinned.confirm_apn(&fd).unwrap();
        fs::rename(f.0.join("apn"), f.0.join("prior-apn")).unwrap();
        f.write("apn", IDLE.as_bytes());
        assert!(pinned.confirm_apn(&fd).is_err());
        assert!(pinned.open(Node::Apn).is_err());
        f.unchanged();
    }
}
