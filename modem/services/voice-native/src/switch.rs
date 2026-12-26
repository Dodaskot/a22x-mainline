// SPDX-License-Identifier: GPL-2.0-or-later
//! Exclusive PCM 2 handover. Record intent before a potentially partial
//! operation. Do not mix the local microphone until teardown is confirmed.
use crate::controls::{Request, Route, CROSS, DIRECT, OUT_OFF};
use crate::engine::{Driver, Engine, Node, Status, NS_MS, NS_SEC};
use crate::protocol::{DL_MUTE, UL_MUTE};
use crate::{invalid, Result};
use std::io::ErrorKind;

#[derive(Default)]
enum GraphState {
    #[default]
    Absent,
    Running,
    StopUnconfirmed,
}

#[derive(Default)]
pub struct Switch {
    pub token: Option<String>,
    child: GraphState,
    owned: usize,
    detached: bool,
    mute_pending: bool,
    pub active: bool,
    pub blocked: bool,
    /// The headset plays the tone of the ringing peer.
    rings: bool,
    last_check: u64,
}

impl Switch {
    pub fn exclusive(&self) -> bool {
        self.mute_pending || self.detached || self.blocked || self.active || self.owned > 0
    }
}

impl<D: Driver> Engine<D> {
    pub fn publish(&mut self, state: Status) {
        if let Some(token) = self.switch.token.as_deref() {
            self.io.status(token, state)
        }
    }

    fn quiet(&mut self) -> Result<()> {
        self.mute(UL_MUTE, true, true)?;
        self.mute(DL_MUTE, true, true)
    }

    fn check_direct(&mut self, on: bool) -> Result<()> {
        if self.io.read(Node::Direct)?.trim() != if on { "1" } else { "0" } {
            return Err(invalid("unexpected local audio ownership"));
        }
        Ok(())
    }

    fn direct(&mut self, on: bool) -> Result<()> {
        self.io.write(Node::Direct, if on { b"1" } else { b"0" })?;
        self.check_direct(on)
    }

    fn verify(&mut self, expected: &[&str]) -> Result<()> {
        self.check_direct(false)?;
        self.io.verify_mixer(expected, false)
    }

    fn current_request(&mut self) -> Result<bool> {
        self.check_running()?;
        let req = self.request()?;
        if req.token() != self.switch.token.as_deref() || req.token().is_none() {
            return Err(invalid("handover superseded"));
        }
        Ok(req.muted)
    }

    fn check_mute(&mut self, muted: bool) -> Result<()> {
        if self.current_request()? != muted {
            return Err(invalid("mute superseded"));
        }
        Ok(())
    }

    // Both the graph and speech acknowledgements can span a call change.
    // Never open the uplink or report success for a superseded route.
    fn hfp_uplink(&mut self, muted: bool) -> Result<()> {
        self.check_mute(muted)?;
        self.mute(UL_MUTE, muted, true)?;
        self.check_mute(muted)?;
        self.muted = muted;
        Ok(())
    }

    fn expect_graph(&mut self, cmd: Option<u8>, want: u8, ms: u64) -> Result<()> {
        self.check_running()?;
        if let Some(action) = cmd {
            self.io.graph_write(action)?;
        }
        let deadline = self.io.now().saturating_add(ms * NS_MS);
        loop {
            self.check_running()?;
            let remain = deadline.saturating_sub(self.io.now());
            if remain == 0 {
                return Err(std::io::Error::new(ErrorKind::TimedOut, "graph timeout"));
            }
            match self.io.graph_read((remain / NS_MS).clamp(1, 25))? {
                Some(observed) if observed == want => return Ok(()),
                Some(_) => return Err(invalid("graph acknowledgement")),
                None => {
                    self.receive()?;
                    self.end_local_ring()?;
                }
            }
        }
    }

    /// The music of the headset has to stop first, which can take seconds. The
    /// conversation goes on at the phone, so its mute button must work.
    fn await_headset(&mut self) -> Result<()> {
        let deadline = self.io.now().saturating_add(12_500 * NS_MS);
        loop {
            match self.expect_graph(None, b'L', 200) {
                Err(e) if e.kind() == ErrorKind::TimedOut && self.io.now() < deadline => (),
                result => return result,
            }
            let muted = self.current_request()?;
            if self.muted != muted {
                self.mute(UL_MUTE, muted, false)?;
                self.muted = muted;
            }
        }
    }

    fn graph_mute(&mut self, muted: bool) -> Result<()> {
        let cmd = if muted { b'm' } else { b'u' };
        self.expect_graph(Some(cmd), cmd.to_ascii_uppercase(), 280)
    }

    fn crosspoint(&mut self, index: usize, on: bool) -> Result<()> {
        self.io
            .mixer(&[(CROSS[index], if on { "on" } else { "off" })], true)
    }

    /// The peer can answer in the middle of the way to the headset, and its
    /// first words must not have the tone of the phone in them.
    fn end_local_ring(&mut self) -> Result<()> {
        if self.local_ring && (self.switch.active || !self.ringing()?) {
            self.local_ring = false;
            self.io.tone(false)?;
        }
        Ok(())
    }

    /// The tone in the headset. The network's own sound comes from the modem.
    fn headset_ring(&mut self) -> Result<()> {
        let rings = self.ringing()?;
        if self.switch.rings != rings {
            let cmd = if rings { b't' } else { b'n' };
            self.expect_graph(Some(cmd), cmd.to_ascii_uppercase(), 280)?;
            self.switch.rings = rings;
        }
        self.end_local_ring()
    }

    fn enter(&mut self) -> Result<()> {
        let start = self.io.now();
        self.io.backend()?;
        self.io.frontends(false)?;
        self.check_direct(true)?;
        self.io.verify_mixer(&DIRECT, true)?;
        self.current_request()?;
        self.io.spawn_graph()?;
        self.switch.child = GraphState::Running;
        self.await_headset()?;
        self.io.same_desktop()?;
        self.current_request()?;
        // Check that the headset link really delivers before the call leaves
        // the handset: a failure here ends the attempt with nothing touched.
        let linked = self.io.now();
        self.expect_graph(Some(b'w'), b'B', 4500)?;
        let warm = self.io.now();
        self.current_request()?;
        self.io.frontends(false)?;
        self.switch.mute_pending = true;
        self.quiet()?;
        self.switch.detached = true;
        self.direct(false)?;
        self.verify(&[])?;
        self.io.mixer(OUT_OFF, true)?;
        for index in 0..CROSS.len() {
            self.switch.owned = index + 1;
            self.crosspoint(index, true)?;
        }
        self.verify(&CROSS)?;
        self.expect_graph(Some(b'o'), b'P', 1650)?;
        self.io.frontends(true)?;
        self.verify(&CROSS)?;
        self.notify(true, None)?;
        let muted = self.current_request()?;
        self.graph_mute(muted)?;
        self.io.graph_alive()?;
        self.io.same_desktop()?;
        self.check_mute(muted)?;
        self.mute(DL_MUTE, false, true)?;
        self.hfp_uplink(muted)?;
        self.switch.active = true;
        self.switch.mute_pending = false;
        self.switch.last_check = self.io.now();
        self.publish(Status::Active);
        let ms = |from: u64, to: u64| to.saturating_sub(from) / NS_MS;
        crate::note(&format!(
            "the headset has the call after {} ms (link {}, sound {}, change {})",
            ms(start, self.switch.last_check),
            ms(start, linked),
            ms(linked, warm),
            ms(warm, self.switch.last_check)
        ));
        Ok(())
    }

    fn disconnect(&mut self) -> Result<()> {
        match self.switch.child {
            GraphState::Absent => (),
            GraphState::StopUnconfirmed => return Err(invalid("graph exit unconfirmed")),
            GraphState::Running => {
                self.switch.child = GraphState::StopUnconfirmed;
                self.io.stop_graph()?;
                self.switch.child = GraphState::Absent;
            }
        }
        while self.switch.owned > 0 {
            self.crosspoint(self.switch.owned - 1, false)?;
            self.switch.owned -= 1;
        }
        Ok(())
    }

    fn restore(&mut self, route: Route) -> Result<()> {
        if self.switch.detached {
            self.quiet()?
        }
        self.disconnect()?;
        if self.switch.detached {
            self.io.frontends(false)?;
            self.verify(&[])?;
            self.local_mixer(route, true)?;
            self.direct(true)?;
            self.notify(true, Some(route))?;
        } else if self.switch.mute_pending {
            self.check_direct(true)?;
        }
        if self.switch.detached || self.switch.mute_pending {
            self.mute(DL_MUTE, false, true)?;
            let muted = self.request()?.muted;
            self.mute(UL_MUTE, muted, true)?;
            self.muted = muted;
        }
        if self.switch.detached {
            self.current = route;
        }
        self.switch.detached = false;
        self.switch.mute_pending = false;
        Ok(())
    }

    fn leave(&mut self, route: Route) -> bool {
        self.switch.active = false;
        self.switch.rings = false;
        let touched = self.switch.mute_pending || self.switch.detached;
        if self.restore(route).is_ok() {
            self.publish(Status::Reverted);
        } else {
            self.switch.blocked = true;
            let _ = self.disconnect();
            self.publish(Status::Blocked);
        }
        touched || self.switch.blocked
    }

    pub fn shutdown_switch(&mut self) -> Result<()> {
        if self.switch.exclusive() {
            let _ = self.quiet();
        }
        let cleaned = self.disconnect().and_then(|()| {
            if self.switch.detached {
                self.io.frontends(false)?;
                self.verify(&[])?;
            }
            Ok(())
        });
        if cleaned.is_err() {
            self.switch.blocked = true;
        }
        self.switch.active = false;
        self.publish(if self.switch.blocked {
            Status::Blocked
        } else {
            Status::Reverted
        });
        cleaned
    }

    /// The caller has stopped speech, detached the direct path, reaped
    /// the local streams, set the idle mixer and disabled the mailbox.
    /// Only read back the final state. A failed graph stop, a remaining
    /// crosspoint or a new PCM owner must keep the original lease blocked.
    pub(super) fn confirm_idle_return(&mut self) -> Result<()> {
        if !self.stopping_after_detach()
            || !self.switch.blocked
            || self.switch.token.is_none()
            || self.switch.active
            || !matches!(self.switch.child, GraphState::Absent)
            || self.switch.owned != 0
        {
            return Err(invalid("audio teardown incomplete"));
        }
        self.io.frontends(false)?;
        self.verify(&[])?;
        if self.io.read(Node::Enable)?.trim() != "N" {
            return Err(invalid("speech still enabled"));
        }
        self.publish(Status::Reverted);
        self.switch.blocked = false;
        Ok(())
    }

    fn maintain(&mut self, muted: bool) -> Result<()> {
        self.io.graph_alive()?;
        self.headset_ring()?;
        if self.io.now().saturating_sub(self.switch.last_check) >= NS_SEC {
            self.io.same_desktop()?;
            self.io.frontends(true)?;
            self.verify(&CROSS)?;
            self.switch.last_check = self.io.now();
        } else if self.muted == muted {
            return Ok(());
        }
        let muted = self.current_request()?;
        if self.muted != muted {
            self.graph_mute(muted)?;
            self.hfp_uplink(muted)?;
        }
        Ok(())
    }

    pub fn switch_step(&mut self, req: &Request, route: Route) -> bool {
        if self.switch.blocked {
            return true;
        }
        if self.switch.active {
            if req.token() != self.switch.token.as_deref() {
                return self.leave(route);
            }
            if let Err(e) = self.maintain(req.muted) {
                crate::note(&format!("headset lost: {}", crate::reason(&e)));
                return self.leave(route);
            }
            return true;
        }
        let Some(token) = req.token() else {
            return false;
        };
        // Losing the worker consumes the request, even if the device returns.
        if self.switch.token.as_deref() == Some(token) {
            return false;
        }
        self.switch.token = Some(token.into());
        if let Err(e) = self.enter() {
            crate::note(&format!("voice stays on the phone: {}", crate::reason(&e)));
            // A preflight refusal can fall through to local controls, but
            // only if the caller's original mute and route still apply.
            return self.leave(route) || !matches!(self.request(), Ok(current) if &current == req);
        }
        true
    }
}
