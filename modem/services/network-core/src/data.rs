use crate::{Binding, Error, Outcome, Settings, Slot, Target, IFACE, SEC};

/// The file can be absent, unreadable (including invalid UTF-8), or readable.
/// A malformed readable preference never falls back to another slot.
#[derive(Clone, Copy)]
pub enum Setting<'a> {
    Missing,
    Invalid,
    Text(&'a str),
}

impl Setting<'_> {
    pub fn explicit(self) -> Option<Slot> {
        match self {
            Self::Text(raw) => match raw.trim() {
                "1" => Some(Slot::One),
                "2" => Some(Slot::Two),
                _ => None,
            },
            _ => None,
        }
    }
}

pub fn data_choice(setting: Setting<'_>) -> Option<Slot> {
    match setting {
        Setting::Missing => Some(Slot::One),
        _ => setting.explicit(),
    }
}

/// The SIM for mobile data when `only` is the one card in the phone. The
/// stored choice of the user stays as it is and counts again as soon as its
/// card is back. A malformed choice is not replaced by a guess.
pub fn stand_in(setting: Setting<'_>, only: Option<Slot>) -> Option<Slot> {
    let chosen = data_choice(setting)?;
    only.filter(|slot| *slot != chosen)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Lane {
    pub slot: Slot,
    pub phase: u64,
    pub want: u64,
    pub step: u64,
    pub fail: u64,
    pub switches: u64,
}

impl Lane {
    pub fn parse(raw: &str) -> Option<Self> {
        let keys = ["lane", "phase", "want", "step", "fail", "switches"];
        let mut values = [None; 6];
        for word in raw.split_whitespace() {
            let (key, value) = word.split_once('=').unwrap_or((word, ""));
            let Some(i) = keys.iter().position(|k| *k == key) else {
                continue;
            };
            if values[i].is_some()
                || !(1..=10).contains(&value.len())
                || !value.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            values[i] = Some(value.parse::<u64>().ok()?);
        }
        let [slot, phase, want, step, fail, switches] = values;
        Some(Self {
            slot: match slot? {
                0 => Slot::One,
                1 => Slot::Two,
                _ => return None,
            },
            phase: phase?,
            want: want?,
            step: step?,
            fail: fail?,
            switches: switches?,
        })
    }
}

/// A PDN alone never entitles a client to the addresses.
pub fn data_owner(lane: Option<Lane>, selected: Option<Slot>) -> Option<Slot> {
    let l = lane?;
    selected.filter(|s| *s == l.slot && l.want == 0 && l.phase == 5 && l.step == 0)
}

/// Borrowed result of automatic home-network resolution. Never logged or
/// retained in the state machine. Only SIM2 requires a profile on a switch.
pub struct Apn<'a> {
    kind: &'static str,
    name: &'a str,
    user: &'a str,
    password: &'a str,
}

impl<'a> Apn<'a> {
    pub fn new(kind: u8, name: &'a str, user: &'a str, password: &'a str) -> Result<Self, Error> {
        let kind = match kind {
            2 => "ip",
            5 => "ipv6",
            6 => "ipv4v6",
            _ => return Err(Error::Unsupported),
        };
        if name.is_empty()
            || [name, user, password]
                .iter()
                .any(|s| s.len() > 99 || !s.bytes().all(|b| b.is_ascii_graphic()))
            || [user, password]
                .iter()
                .any(|s| matches!(*s, "-" | "reopen"))
        {
            return Err(Error::InvalidArgs);
        }
        Ok(Self {
            kind,
            name,
            user,
            password,
        })
    }

    /// The adapter owns serialization. A missing member of a supplied pair
    /// maps to "-" in the existing lane format.
    pub fn fields(&self) -> (&'static str, &'a str, Option<(&'a str, &'a str)>) {
        let pair = (!self.user.is_empty() || !self.password.is_empty()).then_some((
            if self.user.is_empty() { "-" } else { self.user },
            if self.password.is_empty() {
                "-"
            } else {
                self.password
            },
        ));
        (self.kind, self.name, pair)
    }
}

/// Evidence for the continuous SIM2 dwell. A profile still resolving
/// or belonging to a replaced card cannot release the dwell gate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProfileWork {
    Disabled,
    Pending,
    Resolved(Binding),
    Submitted(Binding),
}

/// Only the packet domain chooses the dwell. LTE with a secondary NR
/// cell still has ACT 33. A change to ACT 36 starts a separate interval.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PacketRat {
    Unconfirmed,
    Other(u8),
    Lte,
    Standalone,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Secondary {
    pub card: Binding,
    pub ready: bool,
    pub packet_state: u32,
    pub rat: PacketRat,
    pub profile: ProfileWork,
}

impl Secondary {
    pub fn packet(self) -> (PacketRat, u32) {
        (self.rat, self.packet_state)
    }

    /// Keep the longer wait for intermediate low-speed registrations.
    pub fn dwell_ms(self) -> u64 {
        if matches!(self.rat, PacketRat::Lte | PacketRat::Standalone) {
            500
        } else {
            10_000
        }
    }

    pub fn eligible(self) -> bool {
        self.card.slot == Slot::Two
            && self.card.generation != 0
            && self.ready
            && matches!(self.packet_state, 2 | 6)
            && self.rat != PacketRat::Unconfirmed
            && match self.profile {
                ProfileWork::Disabled => self.rat != PacketRat::Standalone,
                ProfileWork::Pending => false,
                ProfileWork::Resolved(card) | ProfileWork::Submitted(card) => card == self.card,
            }
    }
}

#[derive(Clone, Copy, Default)]
pub struct View {
    pub lane: Option<Lane>,
    pub selected: Option<Slot>,
    pub present: bool,
    /// Either data switched off or flight mode.
    pub blocked: bool,
    pub secondary: Option<Secondary>,
}

impl View {
    fn valid(self, binding: Binding) -> bool {
        self.present
            && !self.blocked
            && self.selected == Some(binding.slot)
            && self.lane.is_some_and(|lane| lane.want == 0)
    }

    fn eligible(self, binding: Binding) -> bool {
        binding.slot == Slot::One
            || self
                .secondary
                .is_some_and(|s| s.card == binding && s.eligible())
    }
}

#[derive(Clone, Copy, Default)]
pub enum Preparing {
    #[default]
    No,
    Checking,
    Validated,
}

#[derive(Default)]
pub struct Request<'a> {
    pub current: View,
    /// Fresh preference, lane and card immediately before switching.
    pub confirmed: Option<View>,
    pub apn: Option<Apn<'a>>,
    /// None selects the legacy single NM device.
    pub settings: Option<&'a Settings>,
    pub session: bool,
    pub connected: [bool; 2],
    pub preparing: Preparing,
    pub nm_busy: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Operation {
    pub binding: Binding,
    pub serial: u64,
}

pub enum Intent<'a> {
    Idle,
    Switch {
        op: Operation,
        from: Lane,
        apn: Option<Apn<'a>>,
    },
    Connect {
        op: Operation,
        target: Target<'a>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Event {
    pub serial: u64,
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Update {
    pub op: Operation,
    /// On successful lane write call bearer-core's switch handler with the old slot.
    pub switched_from: Option<Slot>,
    pub outcome: Outcome,
}

struct Reconnect {
    binding: Binding,
    at: u64,
    remaining: u8,
    inspected: bool,
}

struct Pending {
    op: Operation,
    started: u64,
    /// The last switch before this one.
    previous: Option<u64>,
    switch: Option<(Lane, bool)>,
    /// Original deadline of a read brought forward for a confirmed user move.
    inspection: Option<u64>,
}

/// One physical data lane shared between two independent card generations.
/// All scheduling uses BOOTTIME ns. Unknown completions retain the single
/// lane barrier until the owner reconciles the original operation.
#[derive(Default)]
pub struct State {
    /// Card, packet RAT and registration, and the BOOTTIME deadline.
    dwell: Option<(Binding, (PacketRat, u32), u64)>,
    last_switch: Option<u64>,
    /// Accepted write and count before it. Completion still requires a
    /// matching increment and a settled current lane from the module.
    accepted: Option<(Operation, u64)>,
    /// Only the first reconnect following an accepted switch can complete
    /// a watched choice. Ordinary recovery never inherits that request.
    first_reconnect: bool,
    /// After a switch that was never sent: the switch before it, and the
    /// moment from which the next one may be tried.
    refused: Option<(Option<u64>, u64)>,
    reconnect: Option<Reconnect>,
    pending: Option<Pending>,
    uncertain: Option<Operation>,
    last_serial: u64,
    retired: [u64; 2],
    wake: Option<(Binding, u64)>,
}

impl State {
    pub fn schedule_reconnect(
        &mut self,
        binding: Binding,
        now_ns: u64,
        delay_ns: u64,
    ) -> Result<(), Error> {
        self.check(binding)?;
        if self.uncertain.is_some() {
            return Err(Error::InProgress);
        }
        let at = now_ns.saturating_add(delay_ns);
        self.wake = Some((binding, at));
        self.reconnect = Some(Reconnect {
            binding,
            at,
            remaining: 3,
            inspected: false,
        });
        Ok(())
    }

    /// A profile notification during a slow move invalidates the target.
    /// Only a still-unused, confirmed switch can await a fresh full walk.
    pub fn settings_changed(&self, settings: &mut Settings, now_ns: u64) {
        self.settings_updated(settings, now_ns, None);
    }

    pub fn settings_updated(&self, settings: &mut Settings, now_ns: u64, path: Option<&str>) {
        if let Some((moved, _)) = self.accepted.filter(|(moved, _)| {
            self.first_reconnect
                && self.pending.is_none()
                && self.uncertain.is_none()
                && self
                    .reconnect
                    .as_ref()
                    .is_some_and(|r| r.binding == moved.binding)
        }) {
            settings.review_move(moved, now_ns);
        } else {
            if self.pending.is_some() || self.uncertain.is_some() || self.first_reconnect {
                settings.changed(now_ns);
            } else {
                settings.changed_profile(now_ns, path);
            }
        }
    }

    /// Consume the first attempt even if its directed NM checks later fail.
    /// The caller still verifies the local file, radio and bearer before both
    /// offering and sending the activation.
    pub fn take_selection<'a>(
        &mut self,
        settings: &'a mut Settings,
        from: Binding,
        op: Operation,
        lane: Lane,
        now_ns: u64,
    ) -> Option<crate::SelectedProfile<'a>> {
        let p = self.pending.as_ref()?;
        if p.op != op || p.switch.is_some() || !std::mem::take(&mut self.first_reconnect) {
            return None;
        }
        let (moved, count) = self.accepted?;
        if lane.fail != 0
            || data_owner(Some(lane), Some(op.binding.slot)).is_none()
            || count.checked_add(1) != Some(lane.switches)
            || crate::within(p.started, now_ns, crate::READ_BUDGET_NS).is_err()
        {
            return None;
        }
        settings.selected_profile(from, moved, op, now_ns)
    }

    pub fn cancel_reconnect(&mut self) {
        self.first_reconnect = false;
        if let Some(r) = self.reconnect.take() {
            if self.wake == Some((r.binding, r.at)) {
                self.wake = None;
            }
        }
        if let Some((_, skip)) = self.pending.as_mut().and_then(|p| p.switch.as_mut()) {
            *skip = true;
        }
    }

    fn check(&self, binding: Binding) -> Result<(), Error> {
        if binding.generation <= self.retired[binding.slot as usize] {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn prepare<'a>(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        request: Request<'a>,
    ) -> Result<Intent<'a>, Error> {
        self.prepare_with_inspection(binding, serial, now_ns, request, None)
    }

    /// The caller can bring forward one *read* for a verified change. An
    /// inspection cannot issue an action without the full selected-profile
    /// grant and two fresh neutral observations with device auto off.
    pub fn prepare_with_inspection<'a>(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        mut request: Request<'a>,
        previous: Option<Binding>,
    ) -> Result<Intent<'a>, Error> {
        self.check(binding)?;
        if self.pending.is_some() || self.uncertain.is_some() {
            return Err(Error::InProgress);
        }
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        self.last_serial = serial;
        self.retired[binding.slot as usize] = binding.generation - 1;
        self.wake = None;
        let op = Operation { binding, serial };
        let mut current = request.current;
        if !current.valid(binding) {
            self.dwell = None;
            return Ok(Intent::Idle);
        }
        let lane = current.lane.ok_or(Error::WrongState)?;
        let slot = binding.slot;
        if self
            .reconnect
            .as_ref()
            .is_some_and(|r| r.binding != binding)
        {
            self.cancel_reconnect();
        }
        if slot == Slot::Two && current.eligible(binding) {
            // A conflicting second cut breaks the interval even if the
            // original RAT reappears before the old timer expires.
            if let Some(next) = request.confirmed.filter(|_| lane.slot != slot) {
                if !next.valid(binding) || !next.eligible(binding) || next.lane != Some(lane) {
                    self.dwell = None;
                    return Ok(Intent::Idle);
                }
                if next.secondary.map(Secondary::packet) != current.secondary.map(Secondary::packet)
                {
                    self.dwell = None;
                    current = next;
                    request.confirmed = None;
                    request.apn = None;
                }
            }
            if let Some(card) = current.secondary.filter(|card| {
                !self
                    .dwell
                    .is_some_and(|(b, packet, _)| b == binding && packet == card.packet())
            }) {
                let end = now_ns.saturating_add(card.dwell_ms() * 1_000_000);
                self.dwell = Some((binding, card.packet(), end));
            }
        } else {
            self.dwell = None;
        }
        if slot != lane.slot {
            // The long pause protects the modem from repeated switches, not
            // from a moment when it was busy. A failure it counted keeps it.
            let (last, again) = self
                .refused
                .filter(|_| lane.fail == 0)
                .unwrap_or((self.last_switch, 0));
            // The old interval also blocked an explicit return chosen in
            // Settings after a successful switch. Keep it for autonomous
            // retries, any failure and any ambiguity about the last write.
            let returning = lane.fail == 0
                && self.accepted.is_some_and(|(moved, count)| {
                    data_owner(Some(lane), Some(moved.binding.slot)).is_some()
                        && count.checked_add(1) == Some(lane.switches)
                        && request.settings.is_some_and(|s| s.chose_after(moved, slot))
                });
            let pause = if lane.fail > 1 {
                120 * SEC
            } else if returning {
                3 * SEC
            } else {
                30 * SEC
            };
            let mut due = last.map_or(0, |t| t.saturating_add(pause));
            due = due.max(again);
            if slot == Slot::Two {
                let Some((_, _, dwell)) = self.dwell else {
                    return Ok(Intent::Idle);
                };
                due = due.max(dwell);
            }
            if now_ns < due {
                self.wake = Some((binding, due));
                return Ok(Intent::Idle);
            }
            let Some(confirm) = request.confirmed else {
                // A busy profile turn can withhold the second sample. The
                // idle owner otherwise waits ten seconds for a full turn.
                // A same-turn confirm clears this wake on entry to prepare.
                if self.refused.is_none()
                    && lane.fail == 0
                    && data_owner(Some(lane), Some(lane.slot)).is_some()
                    && !request.nm_busy
                    && matches!(request.preparing, Preparing::No)
                    && (slot != Slot::Two
                        || current
                            .secondary
                            .is_some_and(|s| s.profile != ProfileWork::Disabled))
                {
                    if let Some(at) = request
                        .settings
                        .and_then(|s| s.lane_sample(lane.slot, slot, now_ns))
                    {
                        self.wake = Some((binding, at));
                    }
                }
                return Ok(Intent::Idle);
            };
            if !confirm.valid(binding) || confirm.lane != Some(lane) || !confirm.eligible(binding) {
                self.dwell = None;
                return Ok(Intent::Idle);
            }
            let apn = match (slot, request.apn) {
                (Slot::One, _) => None,
                (Slot::Two, Some(apn)) => Some(apn),
                _ => return Ok(Intent::Idle),
            };
            // The last one that may have been sent.
            let last = self.last_switch.replace(now_ns);
            let previous = self.refused.take().map_or(last, |(sent, _)| sent);
            self.reconnect = None;
            self.pending = Some(Pending {
                op,
                started: now_ns,
                previous,
                inspection: None,
                switch: Some((
                    lane,
                    slot == Slot::Two && matches!(request.preparing, Preparing::Validated),
                )),
            });
            return Ok(Intent::Switch {
                op,
                from: lane,
                apn,
            });
        }
        if slot == Slot::Two && !matches!(request.preparing, Preparing::No) {
            return Ok(Intent::Idle);
        }
        let Some(reconnect) = &mut self.reconnect else {
            return Ok(Intent::Idle);
        };
        let connected = request.connected[if request.settings.is_none() {
            0
        } else {
            slot as usize
        }];
        if connected {
            self.first_reconnect = false;
            self.reconnect = None;
            return Ok(Intent::Idle);
        }
        let inspection = (now_ns < reconnect.at).then_some(reconnect.at);
        if inspection.is_some() {
            self.wake = Some((binding, reconnect.at));
            if !self.first_reconnect
                || reconnect.inspected
                || reconnect.remaining != 3
                || self.last_switch.and_then(|t| t.checked_add(3 * SEC)) != inspection
                || lane.fail != 0
                || request.connected != [false; 2]
                || !matches!(request.preparing, Preparing::No)
                || !current.eligible(binding)
                || !self.accepted.is_some_and(|(moved, count)| {
                    count.checked_add(1) == Some(lane.switches)
                        && previous
                            .zip(request.settings)
                            .is_some_and(|(from, settings)| {
                                settings.selected_version(from, moved, op, now_ns).is_some()
                            })
                })
            {
                return Ok(Intent::Idle);
            }
        }
        if !request.session || data_owner(Some(lane), current.selected) != Some(slot) {
            return Ok(Intent::Idle);
        }
        let target = match request.settings {
            None => Target {
                interface: IFACE,
                path: None,
            },
            Some(settings) => match settings.reconnect_target(slot) {
                Some(target) => target,
                None => {
                    self.reconnect = None;
                    return Ok(Intent::Idle);
                }
            },
        };
        // The quiet window may overlap the first usable session. Wait
        // for its full read instead of spending the sole directed attempt.
        if request.nm_busy
            || self.first_reconnect && request.settings.is_some_and(|s| s.reviewing_move(now_ns))
        {
            return Ok(Intent::Idle);
        }
        reconnect.inspected |= inspection.is_some();
        reconnect.remaining -= 1;
        if reconnect.remaining == 0 {
            self.reconnect = None;
        } else {
            reconnect.at = now_ns.saturating_add(20 * SEC);
            self.wake = Some((binding, reconnect.at));
        }
        self.pending = Some(Pending {
            op,
            started: now_ns,
            previous: self.last_switch,
            switch: None,
            inspection,
        });
        Ok(Intent::Connect { op, target })
    }

    pub fn inspecting(&self, op: Operation) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.op == op && p.inspection.is_some())
    }

    /// An unanswered or unsuitable *read* leaves the regular auto window.
    /// Once the first grant has been taken, even a refusal or a lost reply
    /// must go through observe and can never restore that grant.
    pub fn defer_inspection(&mut self, op: Operation) -> bool {
        let Some(at) = self
            .pending
            .as_ref()
            .filter(|p| p.op == op && p.switch.is_none() && self.first_reconnect)
            .and_then(|p| p.inspection)
        else {
            return false;
        };
        let Some(r) = self
            .reconnect
            .as_mut()
            .filter(|r| r.binding == op.binding && r.inspected && r.remaining == 2)
        else {
            return false;
        };
        r.remaining += 1;
        r.at = at;
        self.wake = Some((op.binding, at));
        self.pending = None;
        true
    }

    pub fn observe(
        &mut self,
        binding: Binding,
        now_ns: u64,
        event: Event,
    ) -> Result<Update, Error> {
        let p = self.pending.as_ref().ok_or(Error::Stale)?;
        if p.op
            != (Operation {
                binding,
                serial: event.serial,
            })
            || now_ns < p.started
        {
            return Err(Error::Stale);
        }
        let Pending {
            op,
            started,
            previous,
            switch,
            ..
        } = self.pending.take().ok_or(Error::Stale)?;
        let mut switched_from = None;
        self.first_reconnect = false;
        if event.outcome == Outcome::Unknown {
            self.accepted = None;
            self.reconnect = None;
            self.uncertain = Some(op);
            self.wake = None;
        } else if let (Outcome::Confirmed, Some((from, skip))) = (event.outcome, switch) {
            self.accepted = Some((op, from.switches));
            switched_from = Some(from.slot);
            if !skip {
                self.schedule_reconnect(binding, started, 3 * SEC)?;
                self.first_reconnect =
                    from.fail == 0 && data_owner(Some(from), Some(from.slot)).is_some();
            }
        } else if event.outcome == Outcome::Rejected && switch.is_some() {
            self.refused = Some((previous, now_ns.saturating_add(SEC)));
        }
        Ok(Update {
            op,
            switched_from,
            outcome: event.outcome,
        })
    }

    pub fn interrupt(&mut self, binding: Binding) {
        self.first_reconnect = false;
        self.accepted = None;
        let retired = &mut self.retired[binding.slot as usize];
        *retired = (*retired).max(binding.generation);
        let invalidated = |b: Binding| b.slot == binding.slot && b.generation <= *retired;
        if self.dwell.is_some_and(|(b, ..)| invalidated(b)) {
            self.dwell = None;
        }
        if self.wake.is_some_and(|(b, _)| invalidated(b)) {
            self.wake = None;
        }
        if self
            .reconnect
            .as_ref()
            .is_some_and(|r| invalidated(r.binding))
        {
            self.reconnect = None;
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| invalidated(p.op.binding))
        {
            self.uncertain = self.pending.take().map(|p| p.op);
            self.reconnect = None;
        }
    }

    pub fn uncertain(&self) -> Option<Operation> {
        self.uncertain
    }

    /// Only call after independently determining what happened. This does
    /// not schedule any retry, even if a reconnect was previously pending.
    pub fn reconciled(&mut self, op: Operation, outcome: Outcome) -> Result<(), Error> {
        if self.uncertain != Some(op) || outcome == Outcome::Unknown {
            return Err(Error::Stale);
        }
        self.uncertain = None;
        self.dwell = None;
        Ok(())
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        if self.pending.is_some() || self.uncertain.is_some() {
            None
        } else {
            self.wake.map(|(_, at)| at)
        }
    }
}
