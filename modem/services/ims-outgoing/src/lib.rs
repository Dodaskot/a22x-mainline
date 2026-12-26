//! Complete the outgoing port from an approved snapshot of one registration.
//! No I/O, subscriber lookup, signal delivery, timers or implicit retries.
//! The dispatcher owns the existing MO driver and the transition to multi.
#![forbid(unsafe_code)]
pub use a22x_ims_ports::{dispatch, Binding, Context, Entropy, Error, Outgoing};
pub use dispatch::adapters::DialPlan;
use dispatch::{
    adapters::{outgoing::Session, sip, worker::session::Session as Bearer},
    cp, mo,
};
use std::sync::Arc;

mod access;
pub use access::{AccessReplies, AccessReply, AccessRequest, AccessSource, LiveAccess};

/// Only a validated network report can construct a header value.
pub struct AccessHeader(String);

/// Optional one-shot observation from the existing owner. The adapter only
/// accepts a completed read for this binding, epoch, dialog and clock sample.
/// Missing, late or non-LTE observations omit P-Access-Network-Info.
pub trait Access {
    fn network_info(
        &mut self,
        binding: Binding,
        epoch: u64,
        dialog: u64,
        now_ns: u64,
    ) -> Option<[u8; 37]> {
        let _ = (binding, epoch, dialog, now_ns);
        None
    }

    fn observe(&mut self, request: AccessRequest) -> Option<AccessHeader> {
        let AccessRequest {
            binding,
            epoch,
            dialog,
            now_ns,
        } = request;
        let bytes = self.network_info(binding, epoch, dialog, now_ns)?;
        sip::pani_from_network_info(&bytes).map(AccessHeader)
    }

    /// Also discard an unused offer on an error or pre-INVITE fallback.
    fn discard(&mut self) {}
}

impl Access for () {}

impl<F> Access for F
where
    F: FnMut(Binding, u64, u64, u64) -> Option<[u8; 37]>,
{
    fn network_info(&mut self, b: Binding, e: u64, d: u64, ns: u64) -> Option<[u8; 37]> {
        self(b, e, d, ns)
    }
}

/// No identities, full destinations, access reports or SIP packets are retained.
struct Lane {
    generation: u64,
    epoch: u64,
    dialog: u64,
    /// Last registration of the client before this one.
    client: u64,
    now_ns: u64,
    prefix: Option<[u8; 6]>,
}

struct ConfirmedHome {
    binding: Binding,
    epoch: u64,
    plmn: Box<str>,
}

/// Two independent generation cursors and one shared, immutable public plan.
/// F is the owner's national-number formatter. The plan checks its result.
pub struct Calls<F, A = ()> {
    plan: Arc<DialPlan>,
    format: F,
    fresh_branch: fn() -> u64,
    access: A,
    lanes: [Option<Lane>; 2],
    /// None retains the explicit six-digit lookup API for standalone owners.
    homes: Option<[Option<ConfirmedHome>; 2]>,
}

impl<F> Calls<F>
where
    F: FnMut(&str, &str) -> Option<String>,
{
    /// The branch callback is carried into the existing dialog engine. It
    /// must return fresh entropy at each invocation and must never do I/O.
    pub fn new(plan: Arc<DialPlan>, format: F, fresh_branch: fn() -> u64) -> Self {
        Self {
            plan,
            format,
            fresh_branch,
            access: (),
            lanes: [None, None],
            homes: None,
        }
    }
}

impl<F, A> Calls<F, A> {
    pub fn with_access<B: Access>(self, access: B) -> Calls<F, B> {
        Calls {
            plan: self.plan,
            format: self.format,
            fresh_branch: self.fresh_branch,
            access,
            lanes: self.lanes,
            homes: self.homes,
        }
    }

    /// Each HOME was confirmed against one admitted table. Preserve it for
    /// another reference to that table, never across replacement or rollback.
    /// Dialog cursors survive even when the owner withdraws the catalogue.
    pub fn install_plan(&mut self, plan: Arc<DialPlan>) {
        if self.homes.is_none() || !Arc::ptr_eq(&self.plan, &plan) {
            self.homes = Some([None, None]);
        }
        self.plan = plan;
    }

    /// Pin only the public six-digit lookup key for the two possible MNC
    /// lengths. Never pass a complete subscriber identifier. A missing key
    /// still permits international destinations. Rebinding cannot clear a
    /// previous operation watermark within the same card generation.
    pub fn bind(&mut self, binding: Binding, prefix: Option<&str>) -> Result<(), Error> {
        if binding.generation == 0 {
            return Err(Error::InvalidArgs);
        }
        let prefix: Option<[u8; 6]> = prefix
            .map(|s| {
                if !s.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(Error::InvalidArgs);
                }
                s.as_bytes().try_into().map_err(|_| Error::InvalidArgs)
            })
            .transpose()?;
        let lane = &mut self.lanes[binding.slot as usize];
        if let Some(previous) = lane {
            if previous.generation > binding.generation {
                return Err(Error::Stale);
            }
            if previous.generation == binding.generation {
                return if previous.prefix == prefix {
                    Ok(())
                } else {
                    Err(Error::Stale)
                };
            }
        }
        *lane = Some(Lane {
            generation: binding.generation,
            epoch: 0,
            dialog: 0,
            client: 0,
            now_ns: 0,
            prefix,
        });
        Ok(())
    }

    /// A new client of the same card counts its dialogs from one again. Its
    /// registration still has to be newer than all of the old client.
    pub fn next_client(&mut self, binding: Binding) {
        if let Some(lane) = &mut self.lanes[binding.slot as usize] {
            if lane.generation == binding.generation {
                lane.dialog = 0;
                lane.client = lane.epoch;
            }
        }
    }

    fn reserve(&mut self, c: Context<'_>) -> Result<Option<[u8; 6]>, Error> {
        let i = c.binding.slot as usize;
        if c.binding.generation == 0 || c.epoch == 0 || c.dialog == 0 {
            return Err(Error::Stale);
        }
        if self.lanes[i]
            .as_ref()
            .is_none_or(|l| l.generation < c.binding.generation)
        {
            // An unconfigured replacement never inherits a previous home plan.
            self.bind(c.binding, None)?;
        }
        let lane = self.lanes[i].as_mut().ok_or(Error::Stale)?;
        if c.binding.generation != lane.generation
            || c.epoch < lane.epoch
            || c.epoch <= lane.client
            || c.dialog <= lane.dialog
            || c.now_ns < lane.now_ns
        {
            return Err(Error::Stale);
        }
        // Consume once before calling even a fallible owner callback.
        lane.epoch = c.epoch;
        lane.dialog = c.dialog;
        lane.now_ns = c.now_ns;
        Ok(lane.prefix)
    }
}

impl<F, A> Outgoing for Calls<F, A>
where
    F: FnMut(&str, &str) -> Option<String>,
    A: Access,
{
    fn outgoing(
        &mut self,
        context: Context<'_>,
        number: &str,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<mo::Config, Error> {
        let result = self.build(context, number, multi, entropy);
        self.access.discard();
        result
    }

    // The dialog number was consumed by the call that became the group. No
    // access offer names a second call, so its INVITE goes without one.
    fn second(
        &mut self,
        context: Context<'_>,
        number: &str,
        entropy: &mut dyn Entropy,
    ) -> Result<mo::Config, Error> {
        let i = context.binding.slot as usize;
        if self.lanes[i].is_none() {
            // The first call of this card came in. No home key is pinned yet.
            self.bind(context.binding, None)?;
        }
        let lane = self.lanes[i]
            .as_mut()
            .filter(|l| {
                l.generation == context.binding.generation
                    && l.epoch <= context.epoch
                    && l.dialog <= context.dialog
                    && l.now_ns <= context.now_ns
            })
            .ok_or(Error::Stale)?;
        lane.now_ns = context.now_ns;
        let key = lane.prefix;
        self.access.discard();
        self.assemble(key, context, number, true, entropy)
    }

    fn fresh(&self) -> Option<fn() -> u64> {
        Some(self.fresh_branch)
    }
}

impl<F, A> Calls<F, A>
where
    F: FnMut(&str, &str) -> Option<String>,
    A: Access,
{
    fn build(
        &mut self,
        context: Context<'_>,
        number: &str,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<mo::Config, Error> {
        let key = self.reserve(context)?;
        self.assemble(key, context, number, multi, entropy)
    }

    fn assemble(
        &mut self,
        key: Option<[u8; 6]>,
        context: Context<'_>,
        number: &str,
        multi: bool,
        entropy: &mut dyn Entropy,
    ) -> Result<mo::Config, Error> {
        let registration = context.registration;
        let local = registration.me.parse().map_err(|_| Error::Protocol)?;
        let proxy = registration.pcscf.parse().map_err(|_| Error::Protocol)?;
        let path = Bearer::new(local, proxy, None).ok_or(Error::Protocol)?;
        if registration.port == 0 || registration.proxy_port == 0 || context.ps == 0 {
            return Err(Error::Protocol);
        }
        // The server of a conference comes from the operator's settings and
        // not from a dial plan. No number of a user looks like this.
        let mut normalized = if multi && number.starts_with("sip:") {
            Some(std::borrow::Cow::Borrowed(number))
        } else if let Some(homes) = &self.homes {
            let home = homes[context.binding.slot as usize]
                .as_ref()
                .filter(|h| h.binding == context.binding && h.epoch == context.epoch)
                .map_or("", |h| h.plmn.as_ref());
            self.plan
                .full_number_for_home_with(number, home, &mut self.format)
        } else {
            let prefix = key
                .as_ref()
                .and_then(|v| std::str::from_utf8(v).ok())
                .unwrap_or_default();
            self.plan.full_number_with(number, prefix, &mut self.format)
        };
        // Only a national conversion (owned) depends on the catalogue.
        // Entropy and the optional observation are both owner callbacks.
        let regional = matches!(normalized, Some(std::borrow::Cow::Owned(_)));
        let current = || !regional || self.plan.current();
        let mut bytes = [0; 12];
        let mut pani = None;
        if normalized.is_some() {
            entropy.fill(context.binding, &mut bytes)?;
            if current() {
                pani = self
                    .access
                    .observe(AccessRequest {
                        binding: context.binding,
                        epoch: context.epoch,
                        dialog: context.dialog,
                        now_ns: context.now_ns,
                    })
                    .map(|header| header.0);
            }
            if !current() {
                // Still before INVITE. Keep the dialog spent and return the
                // driver's ordinary fallback without the obsolete target.
                normalized = None;
                pani = None;
                bytes.fill(0);
            }
        }
        let (id, tag) = bytes.split_at(8);
        let session = Session {
            me: path.local(),
            // TS 24.229 §5.1.2A.1.1 uses the UE's protected server port
            // in Via. The transport still sends from its own client port.
            port: context.ps,
            pcscf: path.primary(),
            proxy_port: registration.proxy_port,
            routes: registration.routes.to_owned(),
            identity: registration.identity.to_owned(),
            contact: registration.contact.to_owned(),
            server: registration.server.to_owned(),
            pani,
            rtp_port: cp::RTP,
            sdp_id: context.sdp_id,
            call_id: u64::from_be_bytes(id.try_into().unwrap()),
            from_tag: u32::from_be_bytes(tag.try_into().unwrap()),
            fresh_branch: self.fresh_branch,
        };
        Ok(mo::Config {
            session,
            normalized: normalized.map(|s| s.into_owned()),
            policy: context.policy,
            multi,
            profile: Arc::clone(context.profile),
        })
    }
}
