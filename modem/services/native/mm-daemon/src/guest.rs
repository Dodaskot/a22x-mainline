//! Read-only, memory-only smoke profile for a QEMU RAM guest. It has no
//! hardware root, queue path, command endpoint or runtime input overrides.
use a22x_n084_io::{Error, Slot};
use std::fs::File;
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Node {
    State,
    Card,
    Secondary,
    Signal,
    Calls,
    Calls1,
    Sec,
    Inbox2,
    Ack,
    Command,
    SecondaryNr,
    // The guest reader explicitly reports Unsupported for both optional
    // sources. It never consults a real lane or a real dual-SIM endpoint.
    Dual,
    SignalLane,
}
impl Node {
    pub fn calls(s: Slot) -> Self {
        if s == Slot::One {
            Self::Calls
        } else {
            Self::Calls1
        }
    }
}
#[derive(Clone)]
pub struct Nodes;
impl Nodes {
    pub fn system() -> Result<Self, Error> {
        let device =
            std::fs::read("/sys/firmware/devicetree/base/model").map_err(|_| Error::Protocol)?;
        let marker = std::fs::read("/lab/native-test-only").map_err(|_| Error::Protocol)?;
        let comm = std::fs::read("/proc/1/comm").map_err(|_| Error::Protocol)?;
        let network = std::fs::read_dir("/sys/class/net")
            .map_err(|_| Error::Protocol)?
            .map(|entry| entry.map(|e| e.file_name()))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|_| Error::Protocol)?;
        if std::env::consts::ARCH != "aarch64"
            || device != b"linux,dummy-virt\0"
            || marker != b"Synthetic n084 guest\n"
            || comm != b"systemd\n"
            || network != ["lo"]
        {
            return Err(Error::Protocol);
        }
        Ok(Self)
    }
    pub fn open(&self, _: Node) -> Result<File, Error> {
        Err(Error::Unsupported)
    }
    pub fn read(&self, node: Node) -> Result<Vec<u8>, Error> {
        Ok(match node{
            Node::State=>b"stop=0 finished=0 error=0 blocked=0 t_first=41333\nd17q_v=1 d17d_v=1 d17e_run=41333789012 d17d_run=41333789012\nregistered=12 domain=3 state=2 act=33 scg=0 rsrp=-92 nr_rsrp=0\n".to_vec(),
            Node::Card=>b"SIM1 READY events=2 latest=INIT_COMPLETE query=READY\nSIM2 NO_REPORT events=0 latest=NO_REPORT query=NOT_SENT\n".to_vec(),
            Node::Secondary=>b"version=2 run_ns=41333789012 channel=195 boundary=9 card_event=9 cs_event=10 ps_event=11 epoch=5 events=11 status=READY cs=6 ps=6 cs_act=33 ps_act=33\n".to_vec(),
            _=>return Err(Error::Unsupported),
        })
    }
}
