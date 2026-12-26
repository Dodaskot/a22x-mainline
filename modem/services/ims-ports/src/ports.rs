use super::*;
use dispatch::{group, mo, mt, multi, reg_event, Output};
use profile::{Active, Snapshot};

#[derive(Default)]
struct Line {
    owner: Option<Binding>,
    last_epoch: u64,
    last_dialog: u64,
    last_inline: u64,
    uncertain: Option<Key>,
    active: Option<Active>,
}

impl Line {
    fn check(&self, binding: Binding) -> Result<(), Error> {
        if self.owner != Some(binding) {
            return Err(Error::Stale);
        }
        if self.uncertain.is_some() {
            return Err(Error::Aborted);
        }
        Ok(())
    }
    fn get(&self, binding: Binding, epoch: u64) -> Result<&Active, Error> {
        self.check(binding)?;
        self.active
            .as_ref()
            .filter(|a| a.snapshot.epoch == epoch)
            .ok_or(Error::Stale)
    }
    fn get_mut(&mut self, binding: Binding, epoch: u64) -> Result<&mut Active, Error> {
        self.check(binding)?;
        self.active
            .as_mut()
            .filter(|a| a.snapshot.epoch == epoch)
            .ok_or(Error::Stale)
    }
    fn reserve(&mut self, binding: Binding, epoch: u64, dialog: u64) -> Result<&mut Active, Error> {
        self.get(binding, epoch)?;
        if dialog <= self.last_dialog {
            return Err(Error::Stale);
        }
        // Consume the number before asking a builder to do any work, even
        // when entropy or configuration validation subsequently fails.
        self.last_dialog = dialog;
        let active = self.get_mut(binding, epoch)?;
        if active.sdp_dialog.is_some() {
            return Err(Error::InProgress);
        }
        active.group_attempted = false;
        active.group_dialog = None;
        Ok(active)
    }
}

/// One synchronous bridge for both service lanes. Each binding has independent
/// monotonic IDs, a registration lifetime, dialog state, and an uncertainty
/// fence. No implementation here opens a connection or executes a CP plan.
pub struct Ports<E, I, O = (), A = (), G = ()> {
    entropy: E,
    inline: I,
    lines: [Line; 2],
    outgoing: [O; 2],
    incoming: [A; 2],
    groups: [Option<G>; 2],
    now: u64,
}

impl<E, I> Ports<E, I> {
    pub fn new(entropy: E, inline: I) -> Self {
        Self::with_calls(entropy, inline, [(), ()], [(), ()])
    }
}
impl<E, I, O, A> Ports<E, I, O, A> {
    pub fn with_calls(entropy: E, inline: I, outgoing: [O; 2], incoming: [A; 2]) -> Self {
        Self {
            entropy,
            inline,
            lines: Default::default(),
            outgoing,
            incoming,
            groups: [None, None],
            now: 0,
        }
    }
    pub fn with_groups<G>(self) -> Ports<E, I, O, A, G> {
        Ports {
            entropy: self.entropy,
            inline: self.inline,
            lines: self.lines,
            outgoing: self.outgoing,
            incoming: self.incoming,
            groups: [None, None],
            now: self.now,
        }
    }
}

impl<E, I, O, A, G> Ports<E, I, O, A, G> {
    pub fn advance(&mut self, now_ns: u64) -> Result<(), Error> {
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        Ok(())
    }
    /// Begin an already accepted initial grant. A subsequent refresh must use
    /// refresh(), never grant(). Close the old epoch before replacing a SIM.
    pub fn grant(
        &mut self,
        view: ProfileView<'_>,
        now_ns: u64,
        availability: Availability,
        policy_rows: &[(&str, &str)],
    ) -> Result<(), Error> {
        let i = view.binding.slot as usize;
        let line = &self.lines[i];
        if line.uncertain.is_some() {
            return Err(Error::Aborted);
        }
        if line.active.is_some() {
            return Err(Error::InProgress);
        }
        if line
            .owner
            .is_some_and(|b| view.binding.generation < b.generation)
            || (line.owner == Some(view.binding) && view.epoch <= line.last_epoch)
            || now_ns < self.now
        {
            return Err(Error::Stale);
        }
        let snapshot = Snapshot::capture(view, now_ns, availability.network)?;
        let mode = snapshot.mode(policy_rows);
        let line = &mut self.lines[i];
        if line.owner != Some(view.binding) {
            *line = Line {
                owner: Some(view.binding),
                ..Line::default()
            };
        }
        self.now = now_ns;
        line.last_epoch = view.epoch;
        line.active = Some(Active::new(snapshot, availability, mode));
        Ok(())
    }
    /// Replace the path atomically within the same epoch. A refused refresh
    /// leaves the previous route, CP profile, SDP state, and cookie intact.
    pub fn refresh(
        &mut self,
        view: ProfileView<'_>,
        now_ns: u64,
        availability: Availability,
    ) -> Result<(), Error> {
        let active = self.lines[view.binding.slot as usize].get_mut(view.binding, view.epoch)?;
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        if now_ns >= active.snapshot.until_ns {
            return Err(Error::Timeout);
        }
        let next = Snapshot::capture(view, now_ns, availability.network)?;
        if !active.snapshot.same_owner(&next) {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        active.snapshot = next;
        active.availability = availability;
        Ok(())
    }
    /// Supply the owner's current LTE and session observations each turn.
    pub fn availability(
        &mut self,
        binding: Binding,
        epoch: u64,
        now_ns: u64,
        value: Availability,
    ) -> Result<(), Error> {
        let active = self.lines[binding.slot as usize].get_mut(binding, epoch)?;
        if now_ns < self.now {
            return Err(Error::Stale);
        }
        self.now = now_ns;
        active.availability = value;
        Ok(())
    }
    pub fn usable(&self, binding: Binding, epoch: u64) -> bool {
        self.lines[binding.slot as usize]
            .get(binding, epoch)
            .is_ok_and(|a| a.usable(self.now))
    }

    /// The one-row carrier lookup supplied with a codec must belong to this
    /// grant. A foreign HOME would otherwise look like a missing carrier.
    pub fn accepts_voice(&self, view: ProfileView<'_>) -> bool {
        self.lines[view.binding.slot as usize]
            .get(view.binding, view.epoch)
            .is_ok_and(|a| {
                a.usable(self.now)
                    && a.snapshot.home.as_ref() == view.home
                    && a.snapshot.policy == view.policy
                    && a.snapshot.ps == view.ps
                    && a.snapshot.until_ns == view.until_ns
            })
    }

    pub fn deadline_ns(&self, binding: Binding) -> Option<u64> {
        let line = &self.lines[binding.slot as usize];
        line.check(binding).ok()?;
        line.active.as_ref().map(Active::deadline)
    }
    pub fn close(&mut self, binding: Binding, epoch: u64) -> Result<(), Error> {
        let i = binding.slot as usize;
        let line = &mut self.lines[i];
        if line.owner != Some(binding)
            || !line
                .active
                .as_ref()
                .is_some_and(|a| a.snapshot.epoch == epoch)
        {
            return Err(Error::Stale);
        }
        // Drop private fields, but keep the ID ceilings and any outstanding
        // uncertainty until the exact key has a terminal receipt.
        line.active = None;
        self.groups[i] = None;
        Ok(())
    }
    /// The client of this line has ended and its last receipt is settled. The
    /// next one counts its dialogs and packets from one again. The epoch
    /// ceiling stays, so nothing of the old client fits the new one.
    pub fn next_client(&mut self, binding: Binding) -> Result<(), Error> {
        let line = &mut self.lines[binding.slot as usize];
        // A client of another card, or one which never registered, left no
        // count here. The next grant of a new card starts empty anyway.
        if line.owner != Some(binding) {
            return Ok(());
        }
        line.check(binding)?;
        if line.active.is_some() {
            return Err(Error::InProgress);
        }
        line.last_dialog = 0;
        line.last_inline = 0;
        Ok(())
    }
    pub fn set_group(&mut self, binding: Binding, epoch: u64, group: G) -> Result<(), Error> {
        let i = binding.slot as usize;
        let active = self.lines[i].get_mut(binding, epoch)?;
        if self.now >= active.deadline() {
            return Err(Error::Timeout);
        }
        active.group_dialog = None;
        self.groups[i] = Some(group);
        Ok(())
    }
    /// The caller can inspect a generator failure separately from an operator
    /// policy that did not advertise USSI. Neither case retries automatically.
    pub fn policy_error(&self, binding: Binding, epoch: u64) -> Option<Error> {
        self.lines[binding.slot as usize]
            .get(binding, epoch)
            .ok()?
            .policy_error
    }
    pub fn uncertain(&self, binding: Binding) -> Option<Key> {
        self.lines[binding.slot as usize]
            .uncertain
            .filter(|k| k.binding == binding)
    }
    pub fn reconcile(&mut self, key: Key, outcome: Outcome) -> Result<(), Error> {
        let line = &mut self.lines[key.binding.slot as usize];
        if line.uncertain != Some(key) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InvalidArgs);
        }
        line.uncertain = None;
        Ok(())
    }
    /// Return zero when no outbound setup owns this dialog. The dispatcher
    /// rejects this sentinel before entering the MO driver.
    pub fn outgoing_sdp_version(&self, binding: Binding, epoch: u64, dialog: u64) -> u64 {
        self.lines[binding.slot as usize]
            .get(binding, epoch)
            .ok()
            .filter(|a| a.usable(self.now) && a.outgoing && a.sdp_dialog == Some(dialog))
            .map_or(0, |a| a.sdp_ver)
    }
    /// Only a definite failure to construct the driver can release setup
    /// without an SDP receipt. It never makes a dialog number reusable.
    pub fn voice_setup_failed(&mut self, binding: Binding, epoch: u64, dialog: u64) {
        if let Ok(active) = self.lines[binding.slot as usize].get_mut(binding, epoch) {
            if active.sdp_dialog == Some(dialog) && !active.group_attempted {
                active.sdp_dialog = None;
            }
        }
    }
    /// Consume only the exact dialog's SDP ceiling. Other dispatch
    /// outputs stay with the owner, including all asynchronous effects.
    pub fn observe(&mut self, output: &Output) -> Result<(), Error> {
        if let Output::SdpVersion {
            binding,
            dialog,
            version,
        } = *output
        {
            let line = &mut self.lines[binding.slot as usize];
            line.check(binding)?;
            let active = line.active.as_mut().ok_or(Error::Stale)?;
            if active.sdp_dialog != Some(dialog) || version < active.sdp_ver {
                return Err(Error::Stale);
            }
            if version == u64::MAX {
                return Err(Error::TooMany);
            }
            active.sdp_ver = version;
            active.sdp_dialog = None;
        }
        Ok(())
    }
    pub fn inline_mut(&mut self) -> &mut I {
        &mut self.inline
    }
    pub fn outgoing_mut(&mut self, slot: Slot) -> &mut O {
        &mut self.outgoing[slot as usize]
    }
    pub fn incoming_mut(&mut self, slot: Slot) -> &mut A {
        &mut self.incoming[slot as usize]
    }
}

impl<E: Entropy, I, O, A, G> Ports<E, I, O, A, G> {
    /// Build a CP profile under this binding, never accept an arbitrary
    /// prebuilt profile whose private owner cannot be verified.
    pub fn set_voice(
        &mut self,
        binding: Binding,
        epoch: u64,
        templates: cp::Templates<'_>,
        carriers: &[(&str, i64)],
    ) -> Result<Arc<cp::Profile>, Error> {
        let active = self.lines[binding.slot as usize].get_mut(binding, epoch)?;
        if self.now >= active.deadline() {
            return Err(Error::Timeout);
        }
        if active.voice.is_some() {
            return Err(Error::InProgress);
        }
        let profile =
            cp::Profile::from_hex(binding, templates, Some(&active.snapshot.home), carriers)
                .map_err(|_| Error::InvalidArgs)?;
        let mut bytes = [0; 4];
        self.entropy.fill(binding, &mut bytes)?;
        active.sdp_id = u64::from(u32::from_be_bytes(bytes) & 0x7fff_ffff);
        let profile = Arc::new(profile);
        active.voice = Some(Arc::clone(&profile));
        Ok(profile)
    }
}

impl<E: Entropy, I: Inline, O: Outgoing, A: Incoming, G: dispatch::Ports> dispatch::Ports
    for Ports<E, I, O, A, G>
{
    fn endpoint(&self, binding: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        let active = self.lines[binding.slot as usize].get(binding, epoch).ok()?;
        active
            .reachable(self.now)
            .then(|| active.snapshot.endpoint())
    }
    fn registration(&self, binding: Binding, epoch: u64) -> Option<ussi::Registration<'_>> {
        let active = self.lines[binding.slot as usize].get(binding, epoch).ok()?;
        active
            .usable(self.now)
            .then(|| active.snapshot.registration())
    }
    fn ussi_policy(&mut self, binding: Binding, epoch: u64) -> Option<(u64, Mode)> {
        let active = self.lines[binding.slot as usize]
            .get_mut(binding, epoch)
            .ok()?;
        // The dispatcher invokes this method on Action::Registered after CP
        // confirmation, before its public registered notification is consumed.
        if active.advertised || !active.reachable(self.now) {
            return None;
        }
        active.advertised = true;
        let mode = active.mode?;
        let mut bytes = [0; 8];
        if let Err(error) = self.entropy.fill(binding, &mut bytes) {
            active.policy_error = Some(error);
            return None;
        }
        Some((u64::from_be_bytes(bytes), mode))
    }
    fn entropy(&mut self, binding: Binding, dest: &mut [u8]) -> Result<(), Error> {
        let line = &self.lines[binding.slot as usize];
        line.check(binding)?;
        if !line.active.as_ref().is_some_and(|a| a.reachable(self.now)) {
            return Err(Error::WrongState);
        }
        self.entropy.fill(binding, dest)
    }
    fn inline(&mut self, key: Key, source: Source, answer: bool, packet: &str) -> Outcome {
        let line = &mut self.lines[key.binding.slot as usize];
        if line.owner != Some(key.binding) || key.serial <= line.last_inline {
            return Outcome::Rejected;
        }
        line.last_inline = key.serial;
        if line.uncertain.is_some() {
            return Outcome::Rejected;
        }
        let Some(active) = line.active.as_ref() else {
            return Outcome::Rejected;
        };
        let allowed = match source {
            Source::Subscription => active.reachable(self.now),
            // An answer goes back as long as the path exists.
            Source::Sms if answer => active.reachable(self.now),
            Source::Ussi | Source::Sms => active.usable(self.now),
            _ => false,
        };
        if !allowed
            || packet.is_empty()
            || packet.len() > sip::MAX_HEADER + 4 + sip::MAX_BODY
            || packet.contains('\0')
        {
            return Outcome::Rejected;
        }
        let result = self
            .inline
            .submit(key, active.snapshot.epoch, source, answer, packet);
        if result == Outcome::Unknown {
            line.uncertain = Some(key);
        }
        result
    }
    fn outgoing(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        number: &str,
        multi: bool,
    ) -> Result<mo::Config, Error> {
        let i = binding.slot as usize;
        let active = self.lines[i].reserve(binding, epoch, dialog)?;
        let ctx = active.context(dialog, self.now)?;
        let result = self.outgoing[i].outgoing(ctx, number, multi, &mut self.entropy)?;
        if result.multi != multi || !active.outgoing_matches(&ctx, &result) {
            return Err(Error::Stale);
        }
        active.sdp_dialog = Some(dialog);
        active.outgoing = true;
        Ok(result)
    }
    fn outgoing_sdp_version(&self, binding: Binding, epoch: u64, dialog: u64) -> u64 {
        Self::outgoing_sdp_version(self, binding, epoch, dialog)
    }
    fn voice_setup_failed(&mut self, binding: Binding, epoch: u64, dialog: u64) {
        Self::voice_setup_failed(self, binding, epoch, dialog);
    }
    fn incoming(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        invite: String,
        multi: bool,
    ) -> Result<mt::Config, Error> {
        let i = binding.slot as usize;
        let active = self.lines[i].reserve(binding, epoch, dialog)?;
        let ctx = active.context(dialog, self.now)?;
        let result = self.incoming[i].incoming(ctx, invite, multi, &mut self.entropy)?;
        if !Arc::ptr_eq(ctx.profile, &result.profile)
            || result.incoming.owner != binding
            || result.incoming.multi != multi
            || result.incoming.session.me != active.snapshot.path.local()
            || result.incoming.contact != ctx.registration.contact
            || result.pc != ctx.registration.port
            || result.security_verify != ctx.registration.server
            || result.incoming.session.sdp_id != ctx.sdp_id
            || result.incoming.session.sdp_ver != ctx.sdp_ver
        {
            return Err(Error::Stale);
        }
        active.sdp_dialog = Some(dialog);
        active.outgoing = false;
        Ok(result)
    }
    fn group_config(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        last_serial: u64,
    ) -> Result<group::Config, Error> {
        let i = binding.slot as usize;
        let active = self.lines[i].get_mut(binding, epoch)?;
        if !active.usable(self.now) || active.sdp_dialog != Some(dialog) || active.group_attempted {
            return Err(Error::Stale);
        }
        active.group_attempted = true;
        let result = self.groups[i]
            .as_mut()
            .ok_or(Error::Unsupported)?
            .group_config(binding, epoch, dialog, last_serial)?;
        if result.last_serial != last_serial || !active.snapshot.group_matches(&result.path) {
            return Err(Error::Stale);
        }
        active.group_dialog = Some(dialog);
        Ok(result)
    }
    fn group(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
    ) -> Option<&mut dyn multi::Control> {
        let i = binding.slot as usize;
        let active = self.lines[i].get(binding, epoch).ok()?;
        // The existing group still owns its cleanup after session loss.
        // New handoffs must separately pass group_config's live-path check.
        if active.group_dialog != Some(dialog) {
            return None;
        }
        self.groups[i].as_mut()?.group(binding, epoch, dialog)
    }
    fn group_queued(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        last_serial: u64,
    ) -> Result<group::queued::Config, Error> {
        let i = binding.slot as usize;
        // An installed synchronous group keeps its own path.
        let fresh = self.outgoing[i]
            .fresh()
            .filter(|_| self.groups[i].is_none())
            .ok_or(Error::Unsupported)?;
        let active = self.lines[i].get_mut(binding, epoch)?;
        if !active.usable(self.now) || active.sdp_dialog != Some(dialog) || active.group_attempted {
            return Err(Error::Stale);
        }
        active.group_attempted = true;
        let config = group::queued::Config {
            path: active.snapshot.group_path(),
            server_port: active.snapshot.ps,
            last_serial,
            profile: Arc::clone(active.voice.as_ref().ok_or(Error::Unsupported)?),
            fresh,
        };
        active.group_dialog = Some(dialog);
        Ok(config)
    }
    fn group_outgoing(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        number: &str,
    ) -> Result<mo::Config, Error> {
        let i = binding.slot as usize;
        let active = self.lines[i].get(binding, epoch)?;
        if active.group_dialog != Some(dialog) || self.groups[i].is_some() {
            return Err(Error::Stale);
        }
        let ctx = active.context(dialog, self.now)?;
        let result = self.outgoing[i].second(ctx, number, &mut self.entropy)?;
        if !result.multi || !active.outgoing_matches(&ctx, &result) {
            return Err(Error::Stale);
        }
        Ok(result)
    }
}
