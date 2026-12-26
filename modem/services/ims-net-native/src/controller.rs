// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Binding, Exit, Fault, Lease, Match, Mode, Port, Result, Route, Setting, Source};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Readiness {
    Waiting,
    Ready,
}

#[derive(Clone, Copy)]
enum Effect {
    Add,
    /// Our own entry lost its source: take it away, then add it again.
    Again,
    Renew,
}

pub(crate) struct Controller {
    mode: Mode,
    history: crate::cid3::History,
    owner: Option<Binding>,
    configured: bool,
    last_source: Option<Source>,
    require_new: bool,
    installed: [Option<Route>; 2],
    /// The IPv4 address which this owner has put on the link.
    address: Option<(crate::Identity, std::net::Ipv6Addr)>,
    touched: bool,
    blocked: bool,
    /// Since when this session has no address, and whether its questions for
    /// a router have become rare.
    asks: Option<Duration>,
    rests: bool,
}

fn check(port: &impl Port, owner: &Binding) -> Result<()> {
    if port.binding()? != *owner {
        Err(Fault::Stale)
    } else {
        Ok(())
    }
}

fn private_policy(port: &impl Port) -> Result<()> {
    for key in [Setting::NoDefault, Setting::NoRouterPreference] {
        if port.setting(key)? != 0 {
            return Err(Fault::Stale);
        }
    }
    Ok(())
}

fn live(port: &impl Port, owner: &Binding, source: Source) -> Result<Lease> {
    private_policy(port)?;
    let lease = port.leases(owner)?.usable.ok_or(Fault::Stale)?;
    if lease.source != source || lease.valid_s < 2 {
        return Err(Fault::Stale);
    }
    check(port, owner)?;
    Ok(lease)
}

impl Controller {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            history: Default::default(),
            owner: None,
            configured: false,
            last_source: None,
            require_new: false,
            installed: [None, None],
            address: None,
            touched: false,
            blocked: false,
            asks: None,
            rests: false,
        }
    }

    pub fn failed(&self, err: Fault) -> Exit {
        if self.blocked || self.touched || err == Fault::Unknown {
            Exit::Unknown
        } else if err == Fault::Busy {
            Exit::Busy
        } else {
            Exit::Unavailable
        }
    }

    /// Whether everything this call may have changed can be read back with
    /// one meaning only. Reads, no effect. A change without its own proof
    /// (`blocked`) is never cleared by a later look.
    fn known(&self, port: &impl Port) -> bool {
        let Some(owner) = self.owner.as_ref().filter(|_| !self.blocked) else {
            return false;
        };
        // An IPv4 link has no router to listen to and nothing else to set.
        let v4 = owner.alias.as_ref().is_some_and(|a| a.is_v4());
        check(port, owner).is_ok()
            && Setting::ORDER
                .iter()
                .filter(|s| !v4 || **s == Setting::Up)
                .all(|&s| port.setting(s) == Ok(self.wanted(s)))
            && self.installed.iter().flatten().all(|&r| {
                matches!(
                    port.route(r),
                    Ok(Match::Missing | Match::Exact(_) | Match::Orphan)
                )
            })
            && check(port, owner).is_ok()
    }

    /// The end of a one-shot call which has no address or not all routes.
    /// Waiting too long for the network is no uncertainty about the link.
    pub fn conclude(&self, port: &impl Port, err: Fault) -> Exit {
        match self.failed(err) {
            Exit::Unknown if err != Fault::Stopped && self.known(port) => Exit::Unfinished,
            exit => exit,
        }
    }

    fn detach(&mut self) {
        // A lost directory descriptor ends the lifetime, even if a future
        // device happens to have exactly the same numeric identifiers.
        self.history = Default::default();
        self.owner = None;
        self.installed = [None, None];
        self.address = None;
        self.unset();
        self.require_new = self.last_source.is_some();
    }

    /// The next session begins with settings and questions of its own.
    fn unset(&mut self) {
        (self.configured, self.rests, self.asks) = (false, false, None);
    }

    /// What a setting has to be now.
    fn wanted(&self, which: Setting) -> u32 {
        match which {
            Setting::Pause if self.rests => Setting::Rest.value(),
            _ => which.value(),
        }
    }

    /// Without an answer for some time the kernel asks less and less often.
    fn patience(&mut self, port: &mut impl Port, now: Duration) -> Result<()> {
        let Some(owner) = self.owner.clone().filter(|_| self.configured) else {
            return Ok(());
        };
        if self.rests || owner.alias.as_ref().is_none_or(crate::Alias::is_v4) {
            return Ok(());
        }
        let since = *self.asks.get_or_insert(now);
        if now.saturating_sub(since) < ASKS_FOR {
            return Ok(());
        }
        self.apply(
            port,
            &owner,
            false,
            |p| p.configure(Setting::Rest),
            |p| Ok(p.setting(Setting::Pause)? == Setting::Rest.value()),
        )?;
        self.rests = true;
        Ok(())
    }

    /// The latch is set before any possible delivery. A matching readback,
    /// bracketed by the same link lifetime, is the only success path.
    fn apply<P: Port>(
        &mut self,
        port: &mut P,
        owner: &Binding,
        stopping: bool,
        effect: impl FnOnce(&mut P) -> Result<()>,
        verified: impl FnOnce(&P) -> Result<bool>,
    ) -> Result<()> {
        check(port, owner)?;
        if !stopping && port.stopping() {
            return Err(Fault::Stopped);
        }
        self.blocked = true;
        self.touched = true;
        let done = effect(port).is_ok()
            && check(port, owner).is_ok()
            && matches!(verified(port), Ok(true))
            && check(port, owner).is_ok();
        if !done {
            return Err(Fault::Unknown);
        }
        self.blocked = false;
        Ok(())
    }

    fn release(
        &mut self,
        port: &mut impl Port,
        owner: &Binding,
        slot: usize,
        stopping: bool,
    ) -> Result<()> {
        let Some(old) = self.installed[slot] else {
            return Ok(());
        };
        // Never translate an old interface index onto a replacement. A
        // foreign entry for the same destination does not belong to us.
        if old.iface == owner.iface && matches!(port.route(old)?, Match::Exact(_) | Match::Orphan) {
            self.apply(
                port,
                owner,
                stopping,
                |p| p.remove(old),
                |p| Ok(p.route(old)? == Match::Missing),
            )?;
        }
        self.installed[slot] = None;
        Ok(())
    }

    /// Take our IPv4 address off the link, after its routes.
    fn release_address(
        &mut self,
        port: &mut impl Port,
        owner: &Binding,
        stopping: bool,
    ) -> Result<()> {
        let Some((iface, own)) = self.address else {
            return Ok(());
        };
        if iface == owner.iface && matches!(port.v4_address(owner, own)?, Match::Exact(_)) {
            self.apply(
                port,
                owner,
                stopping,
                |p| p.set_v4_address(own, false),
                |p| Ok(p.v4_address(owner, own)? == Match::Missing),
            )?;
        }
        self.address = None;
        Ok(())
    }

    /// The session itself has said everything: one address, one or two
    /// proxies. Nothing lapses, so an entry with our private marks can only
    /// be from an earlier run of this owner and is taken over.
    fn turn_v4(
        &mut self,
        port: &mut impl Port,
        owner: &Binding,
        alias: &crate::Alias,
    ) -> Result<Readiness> {
        let own = alias.local;
        if port.setting(Setting::Up)? != Setting::Up.value() {
            // The driver takes the link down between two sessions, and the next
            // one can have the very same addresses. Only its routes are gone.
            self.apply(
                port,
                owner,
                false,
                |p| p.configure(Setting::Up),
                |p| Ok(p.setting(Setting::Up)? == Setting::Up.value()),
            )?;
        }
        if !port.v4_loose()? {
            self.apply(port, owner, false, |p| p.set_v4_loose(), |p| p.v4_loose())?;
        }
        self.configured = true;
        if let Some(old) = port.v4_leftover(owner, own)? {
            self.apply(
                port,
                owner,
                false,
                |p| p.set_v4_address(old, false),
                |p| Ok(p.v4_leftover(owner, own)?.is_none()),
            )?;
        }
        match port.v4_address(owner, own)? {
            Match::Exact(_) => {}
            Match::Missing => self.apply(
                port,
                owner,
                false,
                |p| p.set_v4_address(own, true),
                |p| Ok(matches!(p.v4_address(owner, own)?, Match::Exact(_))),
            )?,
            _ => return Err(Fault::Busy),
        }
        self.address = Some((owner.iface, own));
        for (slot, peer) in alias.peers.into_iter().enumerate() {
            let Some(peer) = peer else { continue };
            let target = Route {
                iface: owner.iface,
                peer,
                source: Source {
                    address: own,
                    created: 0,
                },
            };
            match port.route(target)? {
                Match::Exact(_) => {}
                Match::Missing => self.apply(
                    port,
                    owner,
                    false,
                    |p| p.add(target, 0),
                    |p| Ok(matches!(p.route(target)?, Match::Exact(_))),
                )?,
                _ => return Err(Fault::Busy),
            }
            self.installed[slot] = Some(target);
        }
        check(port, owner)?;
        if port.stopping() {
            return Err(Fault::Stopped);
        }
        Ok(Readiness::Ready)
    }

    fn prepare(&mut self, port: &mut impl Port, owner: &Binding) -> Result<()> {
        for which in Setting::ORDER {
            let value = port.setting(which)?;
            if value != self.wanted(which) {
                if self.configured {
                    return Err(Fault::Stale);
                }
                if matches!(which, Setting::Up | Setting::AcceptRa) {
                    private_policy(port)?;
                }
                self.apply(
                    port,
                    owner,
                    false,
                    |p| p.configure(which),
                    |p| Ok(p.setting(which)? == which.value()),
                )?;
            }
        }
        self.configured = true;
        check(port, owner)
    }

    fn current_lease(&self, port: &impl Port, owner: &Binding) -> Result<crate::Leases> {
        let mut leases = port.leases(owner)?;
        leases.usable = leases.usable.filter(|s| {
            // A cstamp is a wrapping centisecond count. A stale address,
            // including one from before an intervening generation, must not
            // become the preferred source again. Reject ambiguous ordering.
            s.valid_s >= 2
                && self.last_source.is_none_or(|old| {
                    (!self.require_new && old == s.source)
                        || (s.source.created.wrapping_sub(old.created) as i32) > 0
                })
        });
        Ok(leases)
    }

    pub fn tick(&mut self, port: &mut impl Port) -> Result<Readiness> {
        let result = self.turn(port);
        if result.is_err() {
            self.history.interrupt();
        }
        result
    }

    fn turn(&mut self, port: &mut impl Port) -> Result<Readiness> {
        if self.blocked {
            return Err(Fault::Unknown);
        }
        if port.stopping() {
            return Err(Fault::Stopped);
        }
        let owner = port.binding()?;
        check(port, &owner)?;
        if self.owner.as_ref() != Some(&owner) {
            if self.mode == Mode::Sim2Once && self.owner.is_some() {
                return Err(Fault::Stale);
            }
            if self
                .owner
                .as_ref()
                .is_some_and(|old| old.iface != owner.iface)
            {
                self.history = Default::default();
            }
            self.history.interrupt();
            self.require_new = self.last_source.is_some();
            self.owner = Some(owner.clone());
            self.unset();
            for i in 0..2 {
                self.release(port, &owner, i, false)?;
            }
            self.release_address(port, &owner, false)?;
        }
        let Some(alias) = &owner.alias else {
            self.history = Default::default();
            if self.mode == Mode::Sim2Once {
                return Err(Fault::Missing);
            }
            for i in 0..2 {
                self.release(port, &owner, i, false)?;
            }
            return Ok(Readiness::Waiting);
        };
        // The module takes the link down when its session is over. That ends
        // the addresses and routes of this configuration, also when the next
        // session happens to get the same alias. Begin as with a new alias.
        if self.mode == Mode::Service && self.configured && port.setting(Setting::Up)? == 0 {
            self.history = Default::default();
            self.require_new = self.last_source.is_some();
            self.unset();
            for i in 0..2 {
                self.release(port, &owner, i, false)?;
            }
        }
        if alias.is_v4() {
            return self.turn_v4(port, &owner, alias);
        }
        self.prepare(port, &owner)?;
        let leases = self.current_lease(port, &owner)?;
        let lease = leases.usable;
        check(port, &owner)?;
        for i in 0..2 {
            if let Some(old) = self.installed[i] {
                if old.iface != owner.iface
                    || !alias.peers.contains(&Some(old.peer))
                    || lease.is_none_or(|v| v.source != old.source)
                {
                    self.release(port, &owner, i, false)?;
                }
            }
        }
        let lease = if let Some(lease) = lease {
            lease
        } else {
            self.require_new = self.last_source.is_some();
            if !leases.multiple
                || self.mode != Mode::Service
                || self.installed.iter().any(Option::is_some)
            {
                self.history.interrupt();
                return Ok(Readiness::Waiting);
            }
            let Some(plan) = self.history.confirm(port, &owner, self.last_source) else {
                return Ok(Readiness::Waiting);
            };
            private_policy(port)?;
            self.apply(
                port,
                &owner,
                false,
                |p| p.retire(&owner, &plan),
                |p| Ok(plan.readback(p, &owner)),
            )?;
            // Only the ordinary, unambiguous selection can configure routes.
            let live = self
                .current_lease(port, &owner)?
                .usable
                .filter(|s| s.source == plan.remaining())
                .ok_or(Fault::Stale)?;
            check(port, &owner)?;
            live
        };
        self.last_source = Some(lease.source);
        self.require_new = false;

        if alias.peers.contains(&Some(lease.source.address)) {
            return Err(Fault::Invalid);
        }
        let targets = alias.peers.map(|peer| {
            peer.map(|peer| Route {
                iface: owner.iface,
                peer,
                source: lease.source,
            })
        });
        // Detect an existing collision on either destination before adding
        // the first route. The kernel still enforces exclusive creation.
        // A route only lives as long as its bounded lifetime: our own entry
        // is renewed in place at half-life. The one-shot lane has no memory
        // between calls; its owner calls again to renew, so there an exact
        // entry with our private protocol, metric, interface and current
        // source is taken as ours and renewed, never left to lapse.
        let lifetime = lease.valid_s.min(crate::MAX_ROUTE_SECONDS);
        let mut work = [None, None];
        for (i, target) in targets.into_iter().flatten().enumerate() {
            match port.route(target)? {
                Match::Missing => work[i] = Some((target, Effect::Add)),
                Match::Exact(left) if self.installed.contains(&Some(target)) => {
                    if crate::renewal_due(left, lifetime) {
                        work[i] = Some((target, Effect::Renew))
                    }
                }
                Match::Exact(_) if self.mode == Mode::Sim2Once => {
                    work[i] = Some((target, Effect::Renew))
                }
                Match::Orphan if self.mode == Mode::Sim2Once => {
                    work[i] = Some((target, Effect::Again))
                }
                _ => return Err(Fault::Busy),
            }
        }
        for (target, effect) in work.into_iter().flatten() {
            let slot = self
                .installed
                .iter()
                .position(|v| *v == Some(target))
                .or_else(|| self.installed.iter().position(Option::is_none))
                .ok_or(Fault::Invalid)?;
            if matches!(effect, Effect::Again) {
                self.apply(
                    port,
                    &owner,
                    false,
                    |p| p.remove(target),
                    |p| Ok(p.route(target)? == Match::Missing),
                )?;
            }
            // Even when SLAAC advertises infinite validity, bound the route.
            let valid = live(port, &owner, target.source)?
                .valid_s
                .min(crate::MAX_ROUTE_SECONDS);
            self.apply(
                port,
                &owner,
                false,
                |p| match effect {
                    Effect::Add | Effect::Again => p.add(target, valid),
                    Effect::Renew => p.refresh(target, valid),
                },
                |p| {
                    live(p, &owner, target.source)?;
                    Ok(match (effect, p.route(target)?) {
                        (Effect::Add | Effect::Again, Match::Exact(_)) => true,
                        // Proof that the kernel took the new lifetime.
                        (Effect::Renew, Match::Exact(left)) => {
                            left <= valid && left.saturating_add(2) >= valid
                        }
                        _ => false,
                    })
                },
            )?;
            self.installed[slot] = Some(target);
        }
        if work.iter().any(Option::is_some) {
            self.history.interrupt();
            for r in self.installed.into_iter().flatten() {
                if !matches!(port.route(r)?, Match::Exact(_)) {
                    return Err(Fault::Stale);
                }
            }
        }
        live(port, &owner, lease.source)?;
        if port.stopping() {
            return Err(Fault::Stopped);
        }
        if self.mode == Mode::Service {
            self.history.ready(port, &owner, lease, self.installed);
        }
        Ok(Readiness::Ready)
    }

    pub fn stop(&mut self, port: &mut impl Port) -> Result<()> {
        if self.blocked {
            return Err(Fault::Unknown);
        }
        if self.mode == Mode::Sim2Once {
            return Ok(());
        }
        let Some(owner) = self.owner.clone() else {
            return Ok(());
        };
        check(port, &owner)?;
        for i in 0..2 {
            self.release(port, &owner, i, true)?;
        }
        self.release_address(port, &owner, true)?;
        check(port, &owner)
    }
}

/// An address stands, or nothing has happened for long: how often to look.
const LOOK: Duration = Duration::from_secs(5);
/// The module names a new session on a link which is there already, and the
/// kernel does not report that. So a line without an address is looked at
/// often for some time, after its loss and after every change of a link.
const SOON: Duration = Duration::from_secs(1);
const SOON_FOR: Duration = Duration::from_secs(120);
/// So long a line asks for a router every 2 s, see [`Setting::Rest`].
const ASKS_FOR: Duration = Duration::from_secs(30);

/// Selection, timing and stop policy are testable without mounting Linux
/// resources, registering handlers, opening sockets or waiting in real time.
pub(crate) fn drive<P: Port>(
    mode: Mode,
    mut open: impl FnMut(Mode) -> Result<P>,
    stopping: impl Fn() -> bool,
    mut wait: impl FnMut(Duration) -> bool,
    elapsed: impl Fn() -> Duration,
) -> Exit {
    let mut controller = Controller::new(mode);
    let mut journal = crate::journal::Journal::new(mode);
    let mut port = None;
    // The last moment with an address or with a change of a link.
    let mut news = elapsed();
    loop {
        if stopping() {
            if mode == Mode::Sim2Once {
                return controller.failed(Fault::Stopped);
            }
            return match port.as_mut() {
                Some(p) => {
                    if controller.stop(p).is_ok() {
                        Exit::Success
                    } else {
                        Exit::Unknown
                    }
                }
                _ => Exit::Success,
            };
        }
        if port.is_none() {
            match open(mode) {
                Ok(p) => port = Some(p),
                Err(Fault::Busy) => return Exit::Busy,
                Err(Fault::Missing) if mode == Mode::Service => {
                    // The first session makes the link, which is reported.
                    if wait(LOOK) {
                        news = elapsed();
                    }
                    continue;
                }
                Err(f) => return controller.failed(f),
            }
        }
        let Some(p) = port.as_mut() else {
            return Exit::Unavailable;
        };
        // As long as the stock RIL of the A226B waits for a router (DZC3,
        // libsec-ril.so 0x28b00c). It closes the session after that as well.
        const ONCE_LIMIT: Duration = Duration::from_secs(15);
        let mut result = controller.tick(p);
        journal.look(&result, p, elapsed());
        if mode == Mode::Sim2Once {
            // The deadline itself still gets a look: an answer to the last
            // solicitation can arrive during the wait before it.
            let end = match result {
                Ok(Readiness::Ready) => Exit::Success,
                Ok(Readiness::Waiting) => {
                    let remaining = ONCE_LIMIT.saturating_sub(elapsed());
                    if !remaining.is_zero() {
                        wait(Duration::from_secs(2).min(remaining));
                        continue;
                    }
                    controller.conclude(p, Fault::Missing)
                }
                Err(f) => controller.conclude(p, f),
            };
            journal.end(end, p, elapsed());
            return end;
        }
        match result {
            Ok(Readiness::Ready) => (controller.asks, news) = (None, elapsed()),
            Ok(Readiness::Waiting) => {
                if let Err(fault) = controller.patience(p, elapsed()) {
                    result = Err(fault);
                }
            }
            Err(_) => {}
        }
        let soon = result != Ok(Readiness::Ready) && elapsed().saturating_sub(news) < SOON_FOR;
        match result {
            Err(Fault::Unknown) => {
                // Remain latched even under a legacy Restart=always unit.
                // No reads or effects until the service is explicitly stopped.
                while !stopping() {
                    wait(Duration::from_secs(1));
                }
                return Exit::Unknown;
            }
            Err(Fault::Stopped) => continue,
            Err(_) if !p.attached() => {
                controller.detach();
                port = None;
            }
            _ => (),
        }
        if wait(if soon { SOON } else { LOOK }) {
            news = elapsed();
        }
    }
}
