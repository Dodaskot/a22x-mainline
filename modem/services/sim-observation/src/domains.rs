// SPDX-License-Identifier: MIT
use super::{
    drift_mark, slot2_objects, Binding, CardKey, Clocks, Display, Reading, Sample, Slot, Snapshot,
    Status, MAX_CLOCK_DRIFT_NS,
};

#[derive(Clone, Copy)]
pub struct Context {
    pub binding: Binding,
    pub clocks: Clocks,
    pub radio_on: bool,
}

/// Typed projection of the independently checked reply. A missing field
/// invalidates the response at the adapter and must clear the state.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct DomainReply {
    pub version: u8,
    pub channel: u16,
    pub key: CardKey,
    pub issued: u64,
    pub op: u8,
    pub phase: u8,
    pub observed: u64,
    pub enabled: i16,
    pub reg: i16,
    pub act: i16,
    pub fenced: u8,
}
impl DomainReply {
    /// For an adapter which has already checked framing, channel, key,
    /// phase, enabled and fence fields against the pending request.
    pub fn validated(
        event: Snapshot,
        op: u8,
        issued: u64,
        observed: u64,
        reg: u8,
        act: u8,
    ) -> Self {
        Self {
            version: 1,
            channel: 195,
            key: event.key(),
            issued,
            op,
            phase: 2,
            observed,
            enabled: -1,
            reg: reg.into(),
            act: act.into(),
            fenced: 0,
        }
    }
}
#[derive(Clone, Copy)]
struct Reply {
    value: Reading,
    observed: u64,
}
struct Window {
    anchor: Snapshot,
    context: Context,
    ps: Option<Reply>,
    cs: Option<Reply>,
    visible: bool,
}

impl Window {
    fn current(&self, event: Snapshot, ctx: Context) -> bool {
        self.anchor == event
            && self.context.binding == ctx.binding
            && ctx.radio_on
            && ctx.clocks.boottime_ns >= self.context.clocks.boottime_ns
            && ctx.clocks.monotonic_ns >= self.context.clocks.monotonic_ns
            && (drift_mark(ctx.clocks) - drift_mark(self.context.clocks)).abs()
                < i128::from(MAX_CLOCK_DRIFT_NS)
            && self
                .cs
                .or(self.ps)
                .is_none_or(|d| d.observed <= ctx.clocks.boottime_ns)
    }

    fn receive(&mut self, ctx: Context, r: DomainReply) -> bool {
        let ps = self.ps.is_none();
        let now = ctx.clocks.boottime_ns;
        if self.cs.is_some()
            || r.version != 1
            || r.channel != 195
            || r.key != self.anchor.key()
            || r.op != if ps { 3 } else { 2 }
            || r.phase != 2
            || r.enabled != -1
            || r.fenced != 0
            || r.issued < self.context.clocks.boottime_ns
            || r.issued > r.observed
            || r.observed > now
            || now - r.issued >= 4_000_000_000
            || self.ps.is_some_and(|p| p.observed >= r.issued)
            || !matches!(r.reg, 1..=4 | 6)
            || !matches!(r.act, 1..=3 | 33 | 255)
            || (matches!(r.reg, 2 | 6) && r.act == 255)
        {
            return false;
        }
        let value = Reading {
            reg: r.reg as u8,
            act: r.act as u8,
        };
        let reported = if ps {
            self.anchor.ps()
        } else {
            self.anchor.cs()
        };
        if reported.is_some_and(|d| Reading::from(d) != value) {
            return false;
        }
        let place = if ps { &mut self.ps } else { &mut self.cs };
        *place = Some(Reply {
            value,
            observed: r.observed,
        });
        true
    }
    fn confirm(&mut self) -> bool {
        let (Some(ps), Some(cs)) = (self.ps, self.cs) else {
            return false;
        };
        let registered = |d: Reply| matches!(d.value.reg, 2 | 6).then_some(d.value.reg);
        let a = registered(ps);
        let b = registered(cs);
        self.visible = (a.is_some() || b.is_some()) && (a.is_none() || b.is_none() || a == b);
        self.visible
    }
}

/// UI supplement only. No path from a diagnostic reply to a registration
/// witness, signal measurement, card selection or service authorization.
#[derive(Default)]
pub struct Slot2Domains {
    window: Option<Window>,
}
impl Slot2Domains {
    pub fn clear(&mut self) {
        self.window = None;
    }

    pub fn begin(&mut self, event: Snapshot, ctx: Context) -> bool {
        self.clear();
        if !ctx.radio_on
            || ctx.binding.slot != Slot::Two
            || ctx.binding.generation == 0
            || event.status() != Status::Ready
        {
            return false;
        }
        self.window = Some(Window {
            anchor: event,
            context: ctx,
            ps: None,
            cs: None,
            visible: false,
        });
        true
    }
    pub fn current(&self, event: Snapshot, ctx: Context) -> bool {
        self.window
            .as_ref()
            .is_some_and(|window| window.current(event, ctx))
    }
    pub fn visible(&self, event: Snapshot, ctx: Context) -> bool {
        self.window
            .as_ref()
            .is_some_and(|w| w.visible && w.current(event, ctx))
    }

    fn check(
        &mut self,
        event: Snapshot,
        ctx: Context,
        f: impl FnOnce(&mut Window) -> bool,
    ) -> bool {
        let ok = self
            .window
            .as_mut()
            .is_some_and(|w| w.current(event, ctx) && f(w));
        if !ok {
            self.clear();
        }
        ok
    }
    pub fn receive(&mut self, event: Snapshot, ctx: Context, reply: DomainReply) -> bool {
        self.check(event, ctx, |w| w.receive(ctx, reply))
    }
    /// Called only on a separate successful settings confirmation.
    pub fn confirm(&mut self, event: Snapshot, ctx: Context) -> bool {
        self.check(event, ctx, Window::confirm)
    }

    /// Return a fresh display on every call, so stale additions disappear.
    /// The caller retains the original shown fields unchanged between calls.
    pub fn decorate(&self, event: Snapshot, ctx: Context, shown: Sample) -> Option<Display> {
        let mut view = slot2_objects(shown)?;
        self.decorate_view(&mut view, event, ctx, shown);
        Some(view)
    }

    /// Apply only the four presentation fields to a freshly derived display.
    /// This preserves the local capability and observed lock status.
    pub fn decorate_view(&self, view: &mut Display, event: Snapshot, ctx: Context, shown: Sample) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let (Some(cs), Some(ps)) = (window.cs, window.ps) else {
            return;
        };
        if !window.visible
            || !window.current(event, ctx)
            || shown.status != Status::Ready
            || shown.epoch != event.key().epoch
            || shown.events != event.events()
            || shown.cs.is_some_and(|v| v != cs.value)
            || shown.ps.is_some_and(|v| v != ps.value)
        {
            return;
        }
        if shown.cs.is_none() || shown.ps.is_none() {
            let Some(extra) = slot2_objects(Sample {
                cs: Some(cs.value),
                ps: Some(ps.value),
                ..shown
            }) else {
                return;
            };
            view.modem_state = extra.modem_state;
            view.access_technologies = extra.access_technologies;
            view.registration = extra.registration;
            view.active = extra.active;
        }
    }

    /// Evidence for displaying signal quality in this session only. Receive
    /// checked every reported domain against the same immutable snapshot.
    /// This does not establish registration or service authority.
    pub fn confirms_signal(&self, event: Snapshot, ctx: Context, since_boot_ns: u64) -> bool {
        let Some(window) = &self.window else {
            return false;
        };
        let (Some(ps), Some(cs)) = (window.ps, window.cs) else {
            return false;
        };
        let start = window.context.clocks.boottime_ns;
        self.visible(event, ctx)
            && since_boot_ns <= start
            && start <= ps.observed
            && ps.observed < cs.observed
            && cs.observed <= ctx.clocks.boottime_ns
    }
}
