use super::*;
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub owner: Binding,
    pub tag: u64,
    serial: u64,
    part: u8,
}
#[allow(dead_code)]
pub enum Output<'a> {
    Ussd(&'a [u8; 185], Option<u32>),
    Other,
}
#[derive(Clone, Copy)]
pub enum SecFrame {
    Indication,
    Verdict,
    Management(u16),
    Other,
}
pub struct Event {
    pub owner: Binding,
    pub sequence: u32,
    pub stamp_ms: u32,
    pub data: Vec<u8>,
}
#[derive(Default)]
pub struct Transport {
    pub raw: Option<Vec<u8>>,
    pub tag: u64,
    pub refuse: bool,
    pub receipt: VecDeque<Attempt>,
    pub open: BTreeMap<u64, Binding>,
    pub unknown: bool,
}
impl Transport {
    pub fn boundary(&self, owner: Binding, sec: bool, floor: u32) -> Result<u32> {
        assert!(sec);
        mark("read".into());
        let snapshot = ussd::Snapshot::parse(self.raw.as_deref().ok_or(Error::Aborted)?)?;
        snapshot.visit_since(floor, |_| Ok(()))?;
        note(format!(
            "boundary:{}:{floor}:{}",
            owner.slot as usize,
            snapshot.head()
        ));
        Ok(snapshot.head())
    }
    pub fn reserve(&mut self, owner: Binding, serial: u64, part: u8) -> Result<Attempt> {
        assert_eq!(part, 0);
        assert!(!self.unknown);
        self.tag += 1;
        note(format!("reserve:{serial}:{}", self.tag));
        assert!(self.open.insert(self.tag, owner).is_none());
        Ok(Attempt {
            serial,
            part,
            owner,
            tag: self.tag,
        })
    }
    pub fn write(&mut self, a: Attempt, out: Output<'_>, deadline: u64) -> Result<Delivery> {
        let Output::Ussd(bytes, cut) = out else {
            panic!()
        };
        assert!(deadline > clocks()?.boot_ns && self.open.get(&a.tag) == Some(&a.owner));
        if let Some(value) = cut {
            assert_eq!(
                ussd::Snapshot::parse(self.raw.as_deref().unwrap())?.head(),
                value
            );
        }
        mark(format!("write:{}:{}", a.owner.slot as usize, hex(bytes)));
        if self.refuse {
            return Err(Error::Rejected);
        }
        self.receipt.push_back(a);
        Ok(Delivery::Written)
    }
    pub fn settle(&mut self, a: Attempt) -> Result<()> {
        assert_eq!(self.open.remove(&a.tag), Some(a.owner));
        note(format!("settle:{}", a.tag));
        Ok(())
    }
    pub fn unknown(&mut self) {
        self.unknown = true;
        note("unknown".into());
    }
}
impl Attempt {
    pub fn fixture(tag: u64, owner: Binding, serial: u64, part: u8) -> Self {
        Self {
            tag,
            owner,
            serial,
            part,
        }
    }
    pub fn matches_serial(&self, serial: u64) -> bool {
        self.tag != 0 && self.serial == serial && self.part == 0
    }
}
