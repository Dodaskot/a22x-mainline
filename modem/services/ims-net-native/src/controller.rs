// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Binding, Exit, Fault, Lease, Match, Mode, Port, Result, Route, Setting, Source};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Readiness {
    Waiting,
    Ready,
}

pub(crate) struct Controller {
    mode: Mode,
    owner: Option<Binding>,
    configured: bool,
    last_source: Option<Source>,
    require_new: bool,
    installed: [Option<Route>; 2],
    touched: bool,
    blocked: bool,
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
    let lease = port.lease(owner)?.ok_or(Fault::Stale)?;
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
            owner: None,
            configured: false,
            last_source: None,
            require_new: false,
            installed: [None, None],
            touched: false,
            blocked: false,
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

    fn detach(&mut self) {
        // A lost directory descriptor ends the lifetime, even if a future
        // device happens to have exactly the same numeric identifiers.
        self.owner = None;
        self.installed = [None, None];
        self.configured = false;
        self.require_new = self.last_source.is_some();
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
        if old.iface == owner.iface && port.route(old)? == Match::Exact {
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

    fn prepare(&mut self, port: &mut impl Port, owner: &Binding) -> Result<()> {
        for which in Setting::ORDER {
            let value = port.setting(which)?;
            if value != which.value() {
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

    pub fn tick(&mut self, port: &mut impl Port) -> Result<Readiness> {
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
            self.require_new = self.last_source.is_some();
            self.owner = Some(owner.clone());
            self.configured = false;
            for i in 0..2 {
                self.release(port, &owner, i, false)?;
            }
        }
        let Some(alias) = &owner.alias else {
            if self.mode == Mode::Sim2Once {
                return Err(Fault::Missing);
            }
            for i in 0..2 {
                self.release(port, &owner, i, false)?;
            }
            return Ok(Readiness::Waiting);
        };
        self.prepare(port, &owner)?;
        let lease = port.lease(&owner)?.filter(|s| {
            // A cstamp is a wrapping centisecond count. A stale address,
            // including one from before an intervening generation, must not
            // become the preferred source again. Reject ambiguous ordering.
            s.valid_s >= 2
                && self.last_source.is_none_or(|old| {
                    (!self.require_new && old == s.source)
                        || (s.source.created.wrapping_sub(old.created) as i32) > 0
                })
        });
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
        let Some(lease) = lease else {
            self.require_new = self.last_source.is_some();
            return Ok(Readiness::Waiting);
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
        let mut missing = [None, None];
        for (i, target) in targets.into_iter().flatten().enumerate() {
            match port.route(target)? {
                Match::Missing => missing[i] = Some(target),
                Match::Exact if self.installed.contains(&Some(target)) => (),
                _ => return Err(Fault::Busy),
            }
        }
        for target in missing.into_iter().flatten() {
            let slot = self
                .installed
                .iter()
                .position(|v| *v == Some(target))
                .or_else(|| self.installed.iter().position(Option::is_none))
                .ok_or(Fault::Invalid)?;
            // Even when SLAAC advertises infinite validity, bound the route.
            let valid = live(port, &owner, target.source)?
                .valid_s
                .min(crate::MAX_ROUTE_SECONDS);
            self.apply(
                port,
                &owner,
                false,
                |p| p.add(target, valid),
                |p| {
                    live(p, &owner, target.source)?;
                    Ok(p.route(target)? == Match::Exact)
                },
            )?;
            self.installed[slot] = Some(target);
        }
        if missing[0].is_some() || missing[1].is_some() {
            for r in self.installed.into_iter().flatten() {
                if port.route(r)? != Match::Exact {
                    return Err(Fault::Stale);
                }
            }
        }
        live(port, &owner, lease.source)?;
        if port.stopping() {
            return Err(Fault::Stopped);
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
        check(port, &owner)
    }
}

/// Selection, timing and stop policy are testable without mounting Linux
/// resources, registering handlers, opening sockets or waiting in real time.
pub(crate) fn drive<P: Port>(
    mode: Mode,
    mut open: impl FnMut(Mode) -> Result<P>,
    stopping: impl Fn() -> bool,
    mut wait: impl FnMut(Duration),
    elapsed: impl Fn() -> Duration,
) -> Exit {
    let mut controller = Controller::new(mode);
    let mut port = None;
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
                    wait(Duration::from_secs(5));
                    continue;
                }
                Err(f) => return controller.failed(f),
            }
        }
        let Some(p) = port.as_mut() else {
            return Exit::Unavailable;
        };
        const ONCE_LIMIT: Duration = Duration::from_secs(12);
        if mode == Mode::Sim2Once && elapsed() >= ONCE_LIMIT {
            return controller.failed(Fault::Missing);
        }
        let result = controller.tick(p);
        if mode == Mode::Sim2Once {
            match result {
                Ok(Readiness::Ready) => return Exit::Success,
                Ok(Readiness::Waiting) => {
                    let remaining = ONCE_LIMIT.saturating_sub(elapsed());
                    if remaining.is_zero() {
                        return controller.failed(Fault::Missing);
                    }
                    wait(Duration::from_secs(2).min(remaining));
                    continue;
                }
                Err(f) => return controller.failed(f),
            }
        }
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
        wait(Duration::from_secs(5))
    }
}
