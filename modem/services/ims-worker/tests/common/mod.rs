#![allow(dead_code)]
use a22x_ims_worker::{
    marker::{Bound, Store},
    registration::{Action, Grant, Kind, ResultOf, State},
    session::{Network, Session},
    Binding, Clock, Slot, SECOND,
};
use std::io;
use std::net::Ipv6Addr;

pub const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
pub const TWO: Binding = Binding {
    slot: Slot::Two,
    generation: 7,
};
pub fn at(seconds: u64) -> Clock {
    Clock {
        boot_ns: seconds * SECOND,
        mono_ns: seconds * SECOND,
    }
}
pub fn peer(n: u16) -> Ipv6Addr {
    Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, n)
}
pub fn network(lte: bool, local: u16, proxy: u16) -> Network {
    Network {
        lte,
        session: Session::new(peer(local), peer(proxy), Some(peer(8))),
    }
}
pub fn grant(lifetime: u32) -> ResultOf {
    ResultOf::Granted(Grant {
        lifetime,
        peer: peer(2),
        sole_aor: true,
        subscribe: true,
    })
}
#[derive(Default)]
pub struct Memory {
    pub prior: Bound,
    pub writes: Vec<(Slot, Bound)>,
    pub refuse: bool,
}
impl Store for Memory {
    fn load(&self, _: Slot, _: u64) -> io::Result<Bound> {
        Ok(self.prior)
    }
    fn write(&mut self, slot: Slot, _: u64, bound: Bound) -> io::Result<()> {
        if self.refuse {
            return Err(io::ErrorKind::Other.into());
        }
        self.writes.push((slot, bound));
        Ok(())
    }
}
pub fn online(s: &mut State<Memory>, now: Clock, life: u32) {
    let mut out = Vec::new();
    let owner = s.owner();
    s.sample(owner, now, network(true, 1, 2)).unwrap();
    s.tick(owner, now, false, &mut out).unwrap();
    assert_eq!(s.pending().unwrap().kind, Kind::Initial);
    assert_eq!(s.marker().current(), Bound::Unknown);
    out.clear();
    s.complete(s.pending().unwrap(), now, grant(life), &mut out)
        .unwrap();
    assert!(matches!(
        out.as_slice(),
        [Action::Subscribe { .. }, Action::Confirm { .. }]
    ));
    assert!(!s.usable());
    out.clear();
    s.complete(s.pending().unwrap(), now, ResultOf::Confirmed, &mut out)
        .unwrap();
    assert!(matches!(out.as_slice(), [Action::Registered { .. }]));
    assert!(s.usable());
}
