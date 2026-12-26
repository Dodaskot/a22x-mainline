//! Queries of the in-process IMS registration owner. The answers contain
//! subscriber data or SIM keys, so they never enter the event queue. Only
//! the one query which waits for a reply ring row can take a copy of it.
use super::{
    clock, decode, Attempt, Binding, Command, Delivery, Kind, Node, Result, Ring, Slot, Wire,
};
use a22x_ims_access::{equipment_radio, EquipmentError, RadioGeneration, Sensitive};
use a22x_ims_access::{Fault, Query, Receipt, Reply};
use std::time::Duration;

/// The module refuses a second command until its thread took the first one,
/// and an unexplained refusal stops this writer for good. ims.py waited
/// 100 ms before another try. Our own queries wait for that long instead.
const QUIET_NS: u64 = 100_000_000;
/// Any other command waits this long after one of our queries.
const SETTLE_NS: u64 = 30_000_000;

struct Wanted {
    owner: Binding,
    floor: u32,
}

/// At most one query per kind. A late reply only ends its own query.
#[derive(Default)]
pub(super) struct Access {
    wanted: [Option<Wanted>; 3],
    replies: [Option<(Binding, Sensitive)>; 3],
    /// One read of a SIM file (0505) at a time, as for the other kinds.
    file: Option<Wanted>,
    file_reply: Option<(Binding, Sensitive)>,
    written_ns: u64,
}

impl Access {
    pub(super) fn forget(&mut self, owner: Binding) {
        for slot in &mut self.wanted {
            slot.take_if(|w| w.owner == owner);
        }
        for slot in &mut self.replies {
            slot.take_if(|r| r.0 == owner);
        }
        self.file.take_if(|w| w.owner == owner);
        self.file_reply.take_if(|r| r.0 == owner);
    }

    /// The first row after the query, on the port of its own SIM.
    fn row(&mut self, owner: Binding, sequence: u32, command: &[u8], data: &[u8]) {
        if command == b"0505/2" {
            if self
                .file
                .take_if(|w| w.owner == owner && sequence > w.floor)
                .is_some()
            {
                let data = Sensitive::new(decode(data).unwrap_or_default());
                self.file_reply = Some((owner, data));
            }
            return;
        }
        let kind = match command {
            b"0a02/2" | b"0a02/3" => Reply::Identity,
            b"1618/2" => Reply::Cell,
            _ if command.starts_with(b"0509/") => Reply::Challenge,
            _ => return,
        } as usize;
        if self.wanted[kind]
            .take_if(|w| w.owner == owner && sequence > w.floor)
            .is_some()
        {
            // A broken row is an empty answer, which no query accepts.
            let data = Sensitive::new(decode(data).unwrap_or_default());
            self.replies[kind] = Some((owner, data));
        }
    }

    /// Our own look at the ring. The event cursor of MM does not move, and
    /// this also works while MM drains its workers and reads no events.
    fn scan(&mut self, owner: Binding, ring: &Ring) {
        let port: &[u8] = if owner.slot == Slot::One {
            b"ipc0"
        } else {
            b"ipc1"
        };
        for row in &ring.rows[..ring.count] {
            let mut fields = ring.fields(row);
            if fields.next() == Some(port) {
                let command = fields.next().unwrap_or_default();
                self.row(
                    owner,
                    row.sequence,
                    command,
                    fields.next().unwrap_or_default(),
                );
            }
        }
    }

    fn take(&mut self, owner: Binding, reply: Reply) -> Option<Sensitive> {
        self.replies[reply as usize]
            .take_if(|r| r.0 == owner)
            .map(|r| r.1)
    }
}

impl Wire {
    /// Give the module's thread time to take our last query.
    pub(super) fn settle_access(&self) -> Result<()> {
        let wait = self
            .access
            .written_ns
            .saturating_add(SETTLE_NS)
            .saturating_sub(clock()?.boot_ns);
        if wait != 0 {
            std::thread::sleep(Duration::from_nanos(wait.min(SETTLE_NS)));
        }
        Ok(())
    }

    pub(crate) fn access_quiet(&self) -> Result<bool> {
        Ok(clock()?.boot_ns.saturating_sub(self.io.last_write_ns()) >= QUIET_NS)
    }

    pub(crate) fn access_query(
        &mut self,
        a: Attempt,
        query: &Query<'_>,
        keep: bool,
        expires: u64,
    ) -> Result<Delivery> {
        let (command, reply) = match query {
            Query::Identity => (Command::ImsSubscriber, Some(Reply::Identity)),
            Query::Equipment => (Command::ImsEquipment, None),
            Query::Cell => (Command::ImsCell, Some(Reply::Cell)),
            Query::Challenge { rand, autn } => (
                Command::ImsAuthenticate { rand, autn },
                Some(Reply::Challenge),
            ),
            Query::Detached => (Command::ImsRegistration(&[0, 0, 0, 0, 6, 2]), None),
            Query::Idle => (Command::ImsStatus(&[2]), None),
        };
        let fd = self.nodes.open(Node::Command)?;
        self.confirm_line(a.owner)?;
        let floor = self.boundary(a.owner, true)?;
        let now = clock()?.boot_ns;
        let sent = self
            .io
            .submit_on(a.owner, a.tag, now, expires, fd, command)?;
        self.access.written_ns = now;
        if let Some(reply) = reply.filter(|_| keep) {
            self.access.replies[reply as usize] = None;
            self.access.wanted[reply as usize] = Some(Wanted {
                owner: a.owner,
                floor,
            });
        }
        Ok(sent)
    }

    pub(crate) fn access_reply(&mut self, owner: Binding, reply: Reply) -> Option<Sensitive> {
        self.current(owner).ok()?;
        let floor = self.access.wanted[reply as usize].as_ref().map(|w| w.floor);
        if let Some(floor) = floor {
            let raw = self.nodes.read(Node::Sec);
            // A partial or unreadable snapshot is only not an answer yet.
            if let Ok(Some(ring)) = Ring::passive(raw, Kind::Sec, floor) {
                self.access.scan(owner, &ring);
            }
        }
        self.access.take(owner, reply)
    }

    /// One read of a SIM file. Its answer comes from `file_reply` only.
    pub(crate) fn file_query(
        &mut self,
        a: Attempt,
        body: &[u8; a22x_n084_io::SIM_READ],
        expires: u64,
    ) -> Result<Delivery> {
        let fd = self.nodes.open(Node::Command)?;
        self.confirm_line(a.owner)?;
        let floor = self.boundary(a.owner, true)?;
        let now = clock()?.boot_ns;
        let sent = self
            .io
            .submit_on(a.owner, a.tag, now, expires, fd, Command::SimRead(body))?;
        self.access.written_ns = now;
        self.access.file_reply = None;
        self.access.file = Some(Wanted {
            owner: a.owner,
            floor,
        });
        Ok(sent)
    }

    /// One request of a supplementary service. Its answers are ordinary
    /// events of the shared ring, after the rows which are there now.
    pub(crate) fn line_service(
        &mut self,
        a: Attempt,
        request: &a22x_line_services::wire::Request,
        expires: u64,
    ) -> Result<Delivery> {
        let fd = self.nodes.open(Node::Command)?;
        self.confirm_line(a.owner)?;
        // Unread rows can hold a late answer to an earlier request.
        if self.boundary(a.owner, true)? != self.sec || !self.events.is_empty() {
            return Err(super::Error::InProgress);
        }
        let (sub, body) = (request.sub, request.body());
        let command = if request.set {
            Command::LineServiceSet { sub, body }
        } else {
            Command::LineServiceGet { sub, body }
        };
        let now = clock()?.boot_ns;
        let sent = self
            .io
            .submit_on(a.owner, a.tag, now, expires, fd, command)?;
        self.access.written_ns = now;
        Ok(sent)
    }

    /// The answer to the last read of a SIM file, once it is there.
    pub(crate) fn file_reply(&mut self, owner: Binding) -> Option<Sensitive> {
        self.current(owner).ok()?;
        if let Some(floor) = self.access.file.as_ref().map(|w| w.floor) {
            let raw = self.nodes.read(Node::Sec);
            if let Ok(Some(ring)) = Ring::passive(raw, Kind::Sec, floor) {
                self.access.scan(owner, &ring);
            }
        }
        self.access
            .file_reply
            .take_if(|r| r.0 == owner)
            .map(|r| r.1)
    }

    pub(crate) fn equipment(&self) -> std::result::Result<Receipt, Fault> {
        let mut buffer = [0; 64];
        let result = match self.nodes.equipment(&mut buffer) {
            Ok(Some(n)) => Receipt::parse(&buffer[..n]).map_err(|_| Fault::Lost),
            Ok(None) => Err(Fault::Missing),
            Err(_) => Err(Fault::Lost),
        };
        buffer.fill(0);
        std::hint::black_box(&buffer);
        result
    }

    /// Non-personal counters of the first port, like ims.py.
    pub(crate) fn equipment_radio(&self) -> std::result::Result<RadioGeneration, EquipmentError> {
        let text = |node| {
            self.nodes
                .read(node)
                .ok()
                .and_then(|raw| String::from_utf8(raw).ok())
        };
        let state = std::cell::OnceCell::new();
        equipment_radio(text(Node::Card).as_deref(), || {
            state.get_or_init(|| text(Node::State)).as_deref()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_n084_io::Slot;

    #[test]
    fn a_reply_belongs_to_one_query_of_one_sim() {
        let owner = |slot, generation| Binding { slot, generation };
        let (one, two) = (owner(Slot::One, 1), owner(Slot::Two, 1));
        let mut a = Access::default();
        // Nobody asked, so nothing is kept.
        a.row(one, 5, b"0509/2", b"0200");
        assert!(a.take(one, Reply::Challenge).is_none());
        a.wanted[Reply::Challenge as usize] = Some(Wanted {
            owner: one,
            floor: 5,
        });
        for (port, sequence, command) in [
            (one, 5, &b"0509/2"[..]),
            (two, 6, b"0509/2"),
            (owner(Slot::One, 2), 6, b"0509/2"),
            (one, 6, b"1618/2"),
            (one, 6, b"0a02/2"),
            (one, 6, b"0505/2"),
        ] {
            a.row(port, sequence, command, b"0200");
            assert!(a.replies.iter().all(Option::is_none));
        }
        a.row(one, 7, b"0509/2", b"0200");
        a.row(one, 8, b"0509/2", b"ffff");
        assert!(a.take(two, Reply::Challenge).is_none());
        assert_eq!(a.take(one, Reply::Challenge).unwrap()[..], [2, 0]);
        assert!(a.take(one, Reply::Challenge).is_none());
        // The answer is found in a real snapshot, on its own port.
        for (owner, expected) in [(one, 0x11), (two, 0x22)] {
            a.wanted[Reply::Cell as usize] = Some(Wanted { owner, floor: 1 });
            let text = b"1 5 ipc0 1618/2 ff\n2 5 ipc0 8001/2 160103\n3 6 ipc0 1618/2 11\n4 6 ipc1 1618/2 22\n";
            a.scan(owner, &Ring::parse(text.to_vec(), Kind::Sec).unwrap());
            assert_eq!(a.take(owner, Reply::Cell).unwrap()[..], [expected]);
        }
        // Only these two types answer an identity query. A replaced card
        // loses both the question and the answer.
        for (command, kept) in [(&b"0a02/1"[..], false), (b"0a02/3", true)] {
            a.wanted[Reply::Identity as usize] = Some(Wanted {
                owner: two,
                floor: 0,
            });
            a.row(two, 9, command, b"bad");
            assert_eq!(a.replies[Reply::Identity as usize].is_some(), kept);
        }
        assert!(a.take(two, Reply::Identity).unwrap().is_empty());
        a.wanted[0] = Some(Wanted {
            owner: two,
            floor: 0,
        });
        a.replies[1] = Some((two, Sensitive::new(vec![1])));
        a.forget(one);
        assert!(a.wanted[0].is_some() && a.replies[1].is_some());
        a.forget(two);
        assert!(a.wanted[0].is_none() && a.replies[1].is_none());
    }

    #[test]
    fn a_sim_file_answer_belongs_to_its_own_read() {
        let owner = |slot, generation| Binding { slot, generation };
        let (one, two) = (owner(Slot::One, 1), owner(Slot::Two, 1));
        let mut a = Access::default();
        a.row(one, 3, b"0505/2", b"900000");
        assert!(a.file_reply.is_none());
        a.file = Some(Wanted {
            owner: two,
            floor: 4,
        });
        // An older row, the other SIM, another command, or a notification.
        a.row(two, 4, b"0505/2", b"900000");
        a.row(one, 5, b"0505/2", b"900000");
        a.row(two, 5, b"0509/2", b"9000");
        a.row(two, 5, b"0505/3", b"900000");
        assert!(a.file_reply.is_none() && a.file.is_some());
        a.row(two, 6, b"0505/2", b"9000020102");
        assert!(a.file.is_none());
        assert_eq!(a.file_reply.as_ref().unwrap().1[..], [0x90, 0, 2, 1, 2]);
        // The IMS kinds are untouched by a file read.
        assert!(a.wanted.iter().all(Option::is_none));
        a.forget(two);
        assert!(a.file_reply.is_none());
    }
}
