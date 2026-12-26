// SPDX-License-Identifier: GPL-2.0-or-later
//! A session with IPv4 alone, on a synthetic link.
use super::*;

fn ip(text: &str) -> Ipv6Addr {
    format!("::ffff:{text}").parse().unwrap()
}

const TEXT: &str = "v4=10.20.30.40 pcscf4=10.0.0.5,10.0.0.6,0.0.0.0\n";

#[test]
fn an_ipv4_alias_names_one_address_and_its_proxies() {
    let parsed = Alias::parse(TEXT.as_bytes()).unwrap().unwrap();
    assert!(parsed.is_v4() && parsed.local == ip("10.20.30.40"));
    assert!(parsed.peers == [Some(ip("10.0.0.5")), Some(ip("10.0.0.6"))]);
    let one = b"v4=10.20.30.40 pcscf4=0.0.0.0,10.0.0.6,10.0.0.6\n";
    let peers = Alias::parse(one).unwrap().unwrap().peers;
    assert!(peers == [Some(ip("10.0.0.6")), None]);
    for bad in [
        "v4=10.20.30.40\n",
        "v4=0.0.0.0 pcscf4=10.0.0.5\n",
        "v4=10.20.30.40 pcscf4=0.0.0.0\n",
        "v4=10.20.30.40 pcscf4=10.20.30.40\n",
        "v4=10.20.30.40 pcscf4=224.0.0.1\n",
        "v4=10.20.30.40 pcscf4=10.0.0.5 x\n",
        "v4=10.20.30.040 pcscf4=10.0.0.5\n",
        "v4=::1 pcscf4=10.0.0.5\n",
        "v4=10.20.30.40 pcscf4=10.0.0.5",
    ] {
        assert!(Alias::parse(bad.as_bytes()).is_err(), "{bad}");
    }
}

struct Link {
    owner: Binding,
    up: bool,
    loose: bool,
    address: Match,
    old: Option<Ipv6Addr>,
    routes: Vec<Route>,
    foreign: bool,
    /// The next change is confirmed but does not take effect.
    lost: bool,
    log: Vec<&'static str>,
}

impl Link {
    fn new() -> Self {
        let mut owner = owner(1);
        owner.alias = Alias::parse(TEXT.as_bytes()).unwrap();
        Self {
            owner,
            up: false,
            loose: false,
            address: Match::Missing,
            old: None,
            routes: vec![],
            foreign: false,
            lost: false,
            log: vec![],
        }
    }
    fn lost(&mut self) -> bool {
        std::mem::take(&mut self.lost)
    }
}

impl Port for Link {
    fn attached(&self) -> bool {
        true
    }
    fn binding(&self) -> Result<Binding> {
        Ok(self.owner.clone())
    }
    fn setting(&self, which: Setting) -> Result<u32> {
        assert!(which == Setting::Up, "IPv6 is not configured here");
        Ok(u32::from(self.up))
    }
    fn configure(&mut self, which: Setting) -> Result<()> {
        assert!(which == Setting::Up);
        self.log.push("up");
        self.up = true;
        Ok(())
    }
    fn leases(&self, _: &Binding) -> Result<Leases> {
        panic!("no router announces an IPv4 address")
    }
    fn route(&self, target: Route) -> Result<Match> {
        Ok(if self.foreign {
            Match::Foreign
        } else if self.routes.contains(&target) {
            Match::Exact(u32::MAX)
        } else {
            Match::Missing
        })
    }
    fn add(&mut self, target: Route, _: u32) -> Result<()> {
        assert!(self.address != Match::Missing, "a route needs its source");
        self.log.push("route");
        if !self.lost() {
            self.routes.push(target);
        }
        Ok(())
    }
    fn refresh(&mut self, _: Route, _: u32) -> Result<()> {
        panic!("an IPv4 route does not lapse")
    }
    fn remove(&mut self, target: Route) -> Result<()> {
        self.log.push("unroute");
        self.routes.retain(|r| *r != target);
        Ok(())
    }
    fn v4_address(&self, _: &Binding, _: Ipv6Addr) -> Result<Match> {
        Ok(self.address)
    }
    fn v4_loose(&self) -> Result<bool> {
        Ok(self.loose)
    }
    fn set_v4_loose(&mut self) -> Result<()> {
        self.log.push("loose");
        self.loose = true;
        Ok(())
    }
    fn v4_leftover(&self, _: &Binding, own: Ipv6Addr) -> Result<Option<Ipv6Addr>> {
        assert!(self.old != Some(own));
        Ok(self.old)
    }
    fn set_v4_address(&mut self, address: Ipv6Addr, present: bool) -> Result<()> {
        if !present && self.old == Some(address) {
            self.log.push("clean");
            self.old = None;
            return Ok(());
        }
        self.log.push(if present { "address" } else { "forget" });
        if !self.lost() {
            self.address = if present {
                Match::Exact(u32::MAX)
            } else {
                Match::Missing
            };
        }
        Ok(())
    }
    fn primary_capture(&self, _: &Binding) -> Result<cid3::Snapshot> {
        panic!("there is no second prefix")
    }
    fn retire(&mut self, _: &Binding, _: &cid3::Plan) -> Result<()> {
        panic!("there is no second prefix")
    }
    fn stopping(&self) -> bool {
        false
    }
}

#[test]
fn the_session_is_set_up_once_and_taken_down_in_reverse() {
    for mode in [Mode::Service, Mode::Sim2Once] {
        let (mut link, mut c) = (Link::new(), Controller::new(mode));
        for _ in 0..3 {
            assert_eq!(c.tick(&mut link), Ok(Ready));
        }
        assert_eq!(link.log, ["up", "loose", "address", "route", "route"]);
        let routes: Vec<_> = link.routes.iter().map(|r| r.peer).collect();
        assert_eq!(routes, [ip("10.0.0.5"), ip("10.0.0.6")]);
        assert!(link
            .routes
            .iter()
            .all(|r| r.source.address == ip("10.20.30.40")));
        link.log.clear();
        c.stop(&mut link).unwrap();
        let undone: &[&str] = match mode {
            Mode::Service => &["unroute", "unroute", "forget"],
            Mode::Sim2Once => &[],
        };
        assert_eq!(link.log, undone);
    }
}

#[test]
fn a_new_session_replaces_the_address_and_a_foreign_one_is_left_alone() {
    let (mut link, mut c) = (Link::new(), Controller::new(Mode::Service));
    c.tick(&mut link).unwrap();
    link.log.clear();
    let next = b"v4=10.20.30.41 pcscf4=10.0.0.5\n";
    link.owner.alias = Alias::parse(next).unwrap();
    assert_eq!(c.tick(&mut link), Ok(Ready));
    assert_eq!(
        link.log,
        ["unroute", "unroute", "forget", "address", "route"]
    );
    // The operator can come back with IPv6 later.
    link.owner.alias = None;
    assert_eq!(c.tick(&mut link), Ok(Waiting));
    assert!(link.routes.is_empty() && link.address == Match::Missing);

    for route in [false, true] {
        let (mut link, mut c) = (Link::new(), Controller::new(Mode::Service));
        link.foreign = route;
        if !route {
            link.address = Match::Foreign;
        }
        assert_eq!(c.tick(&mut link), Err(Fault::Busy));
        assert!(link.routes.is_empty() && !link.log.contains(&"forget"));
    }
}

#[test]
fn a_change_without_its_readback_is_never_repeated() {
    let (mut link, mut c) = (Link::new(), Controller::new(Mode::Sim2Once));
    (link.up, link.loose, link.lost) = (true, true, true);
    assert_eq!(c.tick(&mut link), Err(Fault::Unknown));
    assert_eq!(c.tick(&mut link), Err(Fault::Unknown));
    assert_eq!(link.log, ["address"]);
}

/// The one-shot call for SIM2 has no memory of the session before.
#[test]
fn the_address_of_an_earlier_session_goes_away_first() {
    let (mut link, mut c) = (Link::new(), Controller::new(Mode::Sim2Once));
    (link.up, link.loose) = (true, true);
    link.old = Some(ip("10.20.30.99"));
    assert_eq!(c.tick(&mut link), Ok(Ready));
    assert_eq!(link.log, ["clean", "address", "route", "route"]);
}

/// The module takes the link down when the card changes, and the next session
/// can name the very same private addresses. Neither the long-lived owner of
/// SIM1 nor the one-shot call for SIM2 may leave the link without them.
#[test]
fn the_same_alias_after_a_change_of_the_card_is_set_up_again() {
    for mode in [Mode::Service, Mode::Sim2Once] {
        // Down drops the routes. The kernel keeps an IPv4 address, unless
        // somebody flushed it.
        for kept in [true, false] {
            let (mut link, mut c) = (Link::new(), Controller::new(mode));
            assert_eq!(c.tick(&mut link), Ok(Ready));
            link.log.clear();
            link.up = false;
            link.routes.clear();
            if !kept {
                link.address = Match::Missing;
            }
            assert_eq!(c.tick(&mut link), Ok(Ready));
            let expected: &[&str] = if kept {
                &["up", "route", "route"]
            } else {
                &["up", "address", "route", "route"]
            };
            assert_eq!(link.log, expected);
            assert!(link.address != Match::Missing && link.routes.len() == 2);
            assert_eq!(c.tick(&mut link), Ok(Ready));
            assert_eq!(link.log.len(), expected.len());
        }
    }
}
