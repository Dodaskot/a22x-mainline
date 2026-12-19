//! Driver-owned MM Bearer/1. Only a successful Exported receipt makes a
//! context public. The paired service has no dedicated route producer.
//! Keep its discovery and withdrawal path independent of the private driver.
use super::{Binding, Manager, Slot};
use a22x_telephony::Error;
type Result<T> = std::result::Result<T, Error>;
#[cfg(not(feature = "service"))]
use crate::source::{Source, Witness};
use crate::{bearers::View, bus::*};
use a22x_bearer_core::{BEARER1, MMS_BEARER};
#[cfg(any(not(feature = "guest"), test))]
use a22x_mms_service::MAX_LIFETIME_NS;
#[cfg(not(feature = "service"))]
use a22x_mms_service::{
    Action, Context, Database, DriverRequest, Event, ExportToken, Registration, Unavailable,
};
use a22x_mms_service::{Bearer, Family, Intent, Method as MmsMethod, State};
use dbus::{arg::ArgType, Message};
#[cfg(not(feature = "service"))]
use std::fs::File;
#[cfg(not(feature = "service"))]
use std::os::unix::fs::{FileExt, MetadataExt};

#[cfg(not(feature = "service"))]
const APNS: &[u8] = br#"<apns><apn mcc="001" mnc="01" apn="mms.test" type="mms" mmsc="http://mmsc.test/submit"/></apns>"#;

/// A bounded, synthetic, read-only driver reply. Every field, including the
/// two independent ownership counters, belongs to one controller generation.
#[cfg(not(feature = "service"))]
#[derive(Clone, Copy, PartialEq, Eq)]
struct Proof {
    run: u64,
    owner: Binding,
    card: u32,
    serial: u64,
    issued_ns: u64,
    until_ns: u64,
    address: u8,
}

#[cfg(not(feature = "service"))]
impl Proof {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let line = std::str::from_utf8(bytes).ok()?.strip_suffix('\n')?;
        let mut words = line.split(' ');
        let mut number = |name: &str| {
            let digits = words.next()?.strip_prefix(name)?;
            let n = digits.parse::<u64>().ok()?;
            (n != 0 && n != u64::MAX && n.to_string() == digits).then_some(n)
        };
        let run = number("v1-run=")?;
        let generation = number("generation=")?;
        let card = number("card=")?.try_into().ok()?;
        let serial = number("serial=")?;
        let issued_ns = number("issued_ns=")?;
        let until_ns = number("until_ns=")?;
        let address = number("ipv4=192.0.2.")?.try_into().ok()?;
        if !words.eq([
            "home=00101",
            "operator=00101",
            "primary=data.test",
            "apn=mms.test",
            "cid=4",
            "interface=mms0",
            "role=mms",
            "identity=1",
            "isolated=1",
            "confirmed=1",
        ]) || !(10..=254).contains(&address)
            || !(1..=MAX_LIFETIME_NS).contains(&until_ns.saturating_sub(issued_ns))
            || issued_ns < run
        {
            return None;
        }
        Some(Self {
            run,
            owner: Binding {
                slot: Slot::One,
                generation,
            },
            card,
            serial,
            issued_ns,
            until_ns,
            address,
        })
    }

    fn read(file: &File) -> Option<Self> {
        let m = file.metadata().ok()?;
        if !m.is_file()
            || m.nlink() != 1
            || m.mode() & 0o7777 != 0o600
            || !(1..=512).contains(&m.len())
        {
            return None;
        }
        let mut data = [0; 513];
        let count = file.read_at(&mut data, 0).ok()?;
        let stamp = |m: &std::fs::Metadata| {
            (
                m.dev(),
                m.ino(),
                m.nlink(),
                m.len(),
                m.ctime(),
                m.ctime_nsec(),
                m.mtime(),
                m.mtime_nsec(),
            )
        };
        if count as u64 != m.len() || stamp(&m) != stamp(&file.metadata().ok()?) {
            return None;
        }
        Self::parse(&data[..count])
    }

    fn live(self, now: u64) -> bool {
        self.issued_ns <= now && now < self.until_ns
    }
}

fn family(ip: Option<&Family>) -> Props {
    let mut fields = properties! {"method"=>Bearer::ip_method(ip)};
    if let Some(ip) = ip {
        fields.extend(properties! {"address"=>ip.address.clone(),"prefix"=>ip.prefix});
        if !ip.gateway.is_empty() {
            fields.insert("gateway".into(), value(ip.gateway.clone()));
        }
        for (i, dns) in ip.dns.iter().enumerate() {
            fields.insert(format!("dns{}", i + 1), value(dns.clone()));
        }
    }
    fields
}

fn fields(b: Bearer<'_>) -> Props {
    properties! {
        "Interface"=>b.interface.to_owned(),"Connected"=>Bearer::CONNECTED,
        "Ip4Config"=>family(b.v4),"Ip6Config"=>family(b.v6),
        "Properties"=>properties!{"apn"=>b.apn.to_owned(),"apn-type"=>Bearer::APN_TYPE},
        "ConnectionError"=>(String::new(),String::new()),
        "Suspended"=>Bearer::SUSPENDED,"Multiplexed"=>Bearer::MULTIPLEXED,"Stats"=>Props::new(),
        "ReloadStatsSupported"=>Bearer::RELOAD_STATS_SUPPORTED,
        "IpTimeout"=>Bearer::IP_TIMEOUT,"BearerType"=>Bearer::BEARER_TYPE,
        "ProfileId"=>Bearer::PROFILE_ID
    }
}

fn changed(path: &str, interface: &str, fields: Props) -> Message {
    signal(path, PROPS, "PropertiesChanged").append3(interface, fields, Vec::<String>::new())
}

fn listing(active: bool, connected: bool) -> Props {
    let mut paths = Vec::<ObjectPath>::new();
    let active = active && connected;
    if connected {
        paths.push(BEARER1.into());
        if active {
            paths.push(MMS_BEARER.into());
        }
    }
    let count = 1 + u32::from(active);
    properties! {"Bearers"=>paths,"MaxBearers"=>count,"MaxActiveBearers"=>count}
}

// D18 validates a Disconnect/DeleteBearer target before the general APN
// policy. A retained request after expiry does not own a public path.
fn check_target(path: &str, target: &str, present: impl FnOnce() -> bool) -> Result<()> {
    if target != MMS_BEARER {
        return Ok(());
    }
    if path == &*modem(Slot::One) && present() {
        Err(Error::Unsupported)
    } else {
        Err(Error::InvalidArgs)
    }
}

// A refreshed confirmation necessarily advances the deadline. Keep only
// these opaque coordinates across polls, never a second copy of the link.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Export {
    request: Intent,
    deadline: u64,
}

struct Active<'a> {
    key: Export,
    bearer: Bearer<'a>,
}

#[cfg(any(not(feature = "guest"), test))]
fn active(state: &State, owner: Binding, now: u64) -> Option<Active<'_>> {
    let link = state.context()?;
    if owner.slot != Slot::One
        || link.request.binding() != owner
        || state.intent() != Some(link.request)
        || !(1..=MAX_LIFETIME_NS).contains(&link.expires_at_ns.saturating_sub(now))
    {
        return None;
    }
    Some(Active {
        key: Export {
            request: link.request,
            deadline: link.expires_at_ns,
        },
        bearer: state.published()?,
    })
}

fn announcement(previous: Option<Export>, current: Active<'_>) -> Option<Message> {
    if previous == Some(current.key) {
        return None;
    }
    if previous.is_some_and(|old| old.request == current.key.request) {
        Some(changed(MMS_BEARER, BEARER, fields(current.bearer)))
    } else {
        Some(changed(&modem(Slot::One), MODEM, listing(true, true)))
    }
}

#[derive(Default)]
pub(super) struct Publication {
    announced: Option<Export>,
    withdrawn: Option<Export>,
    #[cfg(not(feature = "service"))]
    pub(super) input: Option<File>,
    #[cfg(not(feature = "service"))]
    seen: u64,
    #[cfg(not(feature = "service"))]
    confirmed: Option<Proof>,
    #[cfg(not(feature = "service"))]
    token: Option<ExportToken>,
}

impl Publication {
    // Last delivered membership only. A live read still needs current_mms().
    pub(super) fn owner(&self) -> Option<Binding> {
        Some(self.announced?.request.binding())
    }

    // A transient loss of radio or owner evidence may hide a link before
    // the next Inbox poll. The old confirmation cannot restore itself.
    #[cfg(any(not(feature = "guest"), test))]
    fn fresh(&self, key: Export) -> bool {
        self.withdrawn
            .is_none_or(|old| key.request != old.request || key.deadline > old.deadline)
    }

    #[cfg(not(feature = "service"))]
    fn clear(&mut self) {
        self.confirmed = None;
        self.token = None;
    }

    fn withdraw(&mut self, owner: Binding, current: Binding, connected: bool) -> Vec<Message> {
        if self
            .announced
            .is_none_or(|old| old.request.binding() != owner)
        {
            return Vec::new();
        }
        self.withdrawn = self.announced.take();
        let mut messages = vec![changed(
            MMS_BEARER,
            BEARER,
            properties! {"Connected"=>false},
        )];
        if current == owner {
            messages.push(changed(&modem(Slot::One), MODEM, listing(false, connected)));
        }
        messages
    }
}

impl Manager<'_> {
    fn internet(&self, owner: Binding) -> Option<View> {
        self.data_view(Slot::One)
            .filter(|v| v.owner == owner && v.config.connected() && v.state == 11)
    }

    #[cfg(not(feature = "service"))]
    fn witness(&self, source: &Source, now: u64) -> Option<(Proof, Registration<'static>)> {
        let proof = Proof::read(self.mms.input.as_ref()?)?;
        let line = self.backend.line(Slot::One);
        let radio = self.radios[0]?;
        let view = self.internet(proof.owner)?;
        if now < proof.issued_ns
            || source.epoch() != Some(proof.run)
            || line.owner != proof.owner
            || radio.owner != Witness::Primary(proof.card)
            || source.recovery_cards()?
                != format!(
                    "SIM1 READY events={} latest=INIT_COMPLETE query=READY\n",
                    proof.card
                )
            || line.state != radio.status
            || !line.state.registered()
            || !matches!(
                (radio.registration, radio.packet_code),
                (1, Some(2)) | (5, Some(6))
            )
            || radio.unlock != 1
            || radio.packet != 2
        {
            return None;
        }
        // The fixed home, APN, distinct isolated interface and affirmative
        // identity/session receipts are mandatory tokens of this lab ABI.
        Some((
            proof,
            Registration {
                present: line.state.visible(),
                session: view.config.connected(),
                identity_received: true,
                ready: line.state.unlocked(),
                connected: view.config.connected(),
                modem_connected: view.state == 11,
                unlock_required: radio.unlock,
                primary_slot: proof.owner.slot.number().into(),
                single_slot: true,
                active: true,
                home: "00101",
                operator: "00101",
                packet_service_state: radio.packet,
                registration_state: radio.registration,
                primary_apn: Some("data.test"),
            },
        ))
    }

    #[cfg(feature = "guest")]
    fn current_mms(&self) -> Option<Active<'_>> {
        // The guest has neither an attached Inbox nor a route owner.
        None
    }

    #[cfg(not(feature = "guest"))]
    fn current_mms(&self) -> Option<Active<'_>> {
        let rx = self.work.incoming.as_ref()?;
        let state = rx.mms.state();
        let owner = state.context()?.request.binding();
        let radio = self.published_radio(Slot::One)?;
        let line = self.backend.line(Slot::One);
        if rx.mms.reset_pending()
            || rx.faulted()
            || line.owner != owner
            || self.internet(owner).is_none()
            || radio.status != line.state
            || !line.state.registered()
            || radio.unlock != 1
            || radio.packet != 2
            || !matches!(
                (radio.registration, radio.packet_code),
                (1, Some(2)) | (5, Some(6))
            )
            || state.roaming() != Some(radio.registration == 5)
        {
            return None;
        }
        let now = a22x_n084_io::clock().ok()?.boot_ns;
        #[cfg(not(feature = "service"))]
        {
            let proof = self.mms.confirmed?;
            if self.mms.token.is_none()
                || proof.owner != owner
                || radio.owner != Witness::Primary(proof.card)
                || !proof.live(now)
                || Proof::read(self.mms.input.as_ref()?)? != proof
            {
                return None;
            }
        }
        #[cfg(feature = "service")]
        {
            // These are vetoes only. HOME, a registered radio and a normal
            // data bearer cannot create or confirm an MMS request.
            if self.authority_binding(Slot::One) != Some(owner)
                || radio.card != a22x_profile_native::Status::Ready
                || self.data.as_ref()?.primary_home(owner)?.as_str() != state.profile()?.home
            {
                return None;
            }
        }
        active(state, owner, now).filter(|link| self.mms.fresh(link.key))
    }

    /// Return the exact exporter that authorized this binary publication.
    /// A valid data link on another line cannot stand in for the proof.
    pub(super) fn mms_owner(&self) -> Option<Binding> {
        Some(self.current_mms()?.key.request.binding())
    }

    pub(super) fn mms_interfaces(&self) -> Option<Interfaces> {
        Some(Interfaces::from([(
            BEARER.into(),
            fields(self.current_mms()?.bearer),
        )]))
    }

    pub(super) fn mms_project(&self, out: &mut Interfaces) {
        if self.current_mms().is_some() {
            if let Some(fields) = out.get_mut(MODEM) {
                fields.extend(listing(true, true));
            }
        }
    }

    /// Called in the same publication batch as ordinary data changes. A
    /// cleared or expired export must be retired even if the primary IP
    /// configuration did not change. No driver is started by this path.
    pub(super) fn announce_mms(&mut self) -> crate::Result<()> {
        let Some(current) = self.current_mms() else {
            if let Some(old) = self.mms.announced {
                self.announce_mms_withdrawal(old.request.binding())?;
            }
            return Ok(());
        };
        let key = current.key;
        if let Some(message) = announcement(self.mms.announced, current) {
            self.send(message)?;
            self.mms.announced = Some(key);
        }
        Ok(())
    }

    /// Check the original key sequence. A duplicate cannot hide a reserved
    /// APN behind an otherwise valid default Internet activation.
    pub(super) fn mms_guard(
        &self,
        path: &str,
        iface: &str,
        member: &str,
        message: &Message,
    ) -> Result<()> {
        if matches!(
            (iface, member),
            (SIMPLE, "Disconnect") | (MODEM, "DeleteBearer")
        ) {
            let target = message
                .read1::<ObjectPath>()
                .map_err(|_| Error::InvalidArgs)?;
            return check_target(path, &target, || self.current_mms().is_some());
        }
        if path != &*modem(Slot::One) && path != MMS_BEARER {
            return Ok(());
        }
        let state = self
            .work
            .incoming
            .as_ref()
            .filter(|rx| !rx.mms.reset_pending())
            .map(|rx| rx.mms.state())
            .filter(|s| {
                s.intent()
                    .is_some_and(|i| i.binding() == self.backend.line(Slot::One).owner)
            });
        Self::guard_activation(path, iface, member, message, state)
    }

    fn guard_activation(
        path: &str,
        iface: &str,
        member: &str,
        message: &Message,
        state: Option<&State>,
    ) -> Result<()> {
        let reserved = match (iface, member) {
            (BEARER, _) if path == MMS_BEARER => true,
            (SIMPLE, "Connect") | (MODEM, "CreateBearer") => {
                let mut it = message.iter_init();
                let mut dict = it.recurse(ArgType::Array).ok_or(Error::InvalidArgs)?;
                let mut apn = None;
                let mut role = None;
                let mut count = 0;
                while dict.arg_type() != ArgType::Invalid {
                    count += 1;
                    if count > 64 {
                        return Err(Error::TooMany);
                    }
                    let mut entry = dict.recurse(ArgType::DictEntry).ok_or(Error::InvalidArgs)?;
                    let key = entry.read::<&str>().map_err(|_| Error::InvalidArgs)?;
                    let mut value = entry.recurse(ArgType::Variant).ok_or(Error::InvalidArgs)?;
                    match key {
                        "apn" if state.is_none() => {}
                        "apn" if apn.is_none() => {
                            apn = Some(value.read::<&str>().map_err(|_| Error::InvalidArgs)?)
                        }
                        "apn-type" if role.is_none() => {
                            role = Some(value.read::<u32>().map_err(|_| Error::InvalidArgs)?)
                        }
                        "apn" | "apn-type" => return Err(Error::InvalidArgs),
                        _ => (),
                    }
                    dict.next();
                }
                let apn_type = role.unwrap_or(0);
                apn_type & Bearer::APN_TYPE != 0
                    || state.is_some_and(|s| s.reserved(MmsMethod::Connect { apn_type, apn }))
            }
            _ => false,
        };
        if reserved {
            Err(Error::Unsupported)
        } else {
            Ok(())
        }
    }

    #[cfg(not(feature = "service"))]
    fn withdraw_mms(&mut self) -> crate::Result<()> {
        self.retire_mms(None)
    }

    /// Data already interrupted the collector. Only retire the matching
    /// public export here, keeping the replay floor of the private driver.
    #[cfg(not(feature = "service"))]
    pub(super) fn release_mms_export(&mut self, owner: Binding) -> crate::Result<()> {
        if self.mms.confirmed.is_none_or(|proof| proof.owner != owner) {
            return Ok(());
        }
        let visible = self.mms.token.is_some();
        self.mms.clear();
        if visible && self.backend.line(Slot::One).owner == owner {
            self.announce_mms_withdrawal(owner)?;
        }
        Ok(())
    }

    /// Expiry removes the public context but preserves the owner's request.
    /// A later independent confirmation can reoffer the retained files. Loss of
    /// ownership, on the other hand, must retire the request itself.
    #[cfg(not(feature = "service"))]
    fn retire_mms(&mut self, expiry: Option<(u64, Registration<'static>)>) -> crate::Result<()> {
        let Some(proof) = self.mms.confirmed else {
            return Ok(());
        };
        let owner = proof.owner;
        let visible = self.mms.token.take().is_some();
        let rx = self.work.incoming.as_mut().ok_or("lost inbox")?;
        let actions = if let Some((now, registration)) = expiry {
            rx.mms_registration = Some(registration);
            rx.mms.check(owner, now, registration)
        } else {
            self.mms.clear();
            rx.mms_registration = None;
            rx.mms.interrupt(owner)
        };
        let _ = rx
            .mms
            .apply(&mut self.backend, &mut rx.inbox, actions)
            .map_err(|_| "MMS withdrawal")?;
        if !visible {
            return Ok(());
        }
        self.announce_mms_withdrawal(owner)
    }

    fn announce_mms_withdrawal(&mut self, owner: Binding) -> crate::Result<()> {
        let current = self.backend.line(Slot::One).owner;
        let connected = self.internet(owner).is_some();
        for message in self.mms.withdraw(owner, current, connected) {
            self.send(message)?;
        }
        Ok(())
    }

    /// Stage a new export only after revalidating the private MM owner, the
    /// selected writer, the card and the same confirmed link twice. No public
    /// method creates a request and no additional spool reader is opened.
    #[cfg(not(feature = "service"))]
    pub(super) fn mms_step(&mut self, source: &Source) -> crate::Result<()> {
        if !self.work.adapter_fixture() || self.mms.input.is_none() {
            return Ok(());
        }
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        let Some((proof, registration)) = self.witness(source, now) else {
            return self.withdraw_mms();
        };
        let rx = self.work.incoming.as_ref().ok_or("MMS requires archive")?;
        if rx.faulted() {
            return Err("MMS archive unavailable".into());
        }
        if let Some(old) = self.mms.confirmed {
            if old.owner != proof.owner
                || old.card != proof.card
                || old.run != proof.run
                || rx.mms.state().roaming() != Some(registration.registration_state == 5)
            {
                return self.withdraw_mms();
            }
            if !old.live(now) {
                self.retire_mms(Some((now, registration)))?;
                if proof == old {
                    return Ok(());
                }
            } else if old == proof && self.current_mms().is_some() {
                self.work.incoming.as_mut().ok_or("inbox")?.mms_registration = Some(registration);
                return Ok(());
            } else if proof.until_ns <= old.until_ns {
                self.mms.seen = self.mms.seen.max(proof.serial);
                return self.withdraw_mms();
            }
        }
        if !proof.live(now) || proof.serial <= self.mms.seen {
            return self.withdraw_mms();
        }
        let rx = self.work.incoming.as_ref().ok_or("inbox")?;
        let current = rx.mms.state().intent();
        // Only a new request needs a quiescent inventory. A driver refresh
        // during archive must still supply registration to the next poll.
        if current.is_none() && rx.inbox.busy() {
            return Ok(());
        }
        self.policy
            .ok_or("MMS selection")?
            .verify_writer(self.connection)?;
        let io = self.work.io().map_err(|_| "MMS transport")?;
        if io.ready().is_err() || io.confirm_line(proof.owner).is_err() {
            return self.withdraw_mms();
        }
        let now = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
        if !proof.live(now) || self.witness(source, now).map(|p| p.0) != Some(proof) {
            return self.withdraw_mms();
        }
        self.mms.seen = proof.serial;
        let intent = if let Some(i) = current {
            i
        } else {
            let serial = self.work.next_serial().map_err(|_| "MMS serial")?;
            let rx = self.work.incoming.as_mut().ok_or("inbox")?;
            let Ok(intent) = rx.mms.begin(
                &self.backend,
                &rx.inbox,
                serial,
                now,
                DriverRequest {
                    owner: proof.owner,
                    registration,
                    providers: Database::Missing,
                    apns: Database::Bytes(APNS),
                },
            ) else {
                // This proof was consumed above. A local refusal starts no
                // transport and must not tear down the other MM services.
                return Ok(());
            };
            intent
        };
        let rx = self.work.incoming.as_mut().ok_or("inbox")?;
        let event = Event::Confirm {
            registration,
            link: Box::new(Context {
                request: intent,
                slot: proof.owner.slot,
                cid: 4,
                interface: "mms0".into(),
                role: "mms".into(),
                confirmed: true,
                isolated_routes: true,
                apn: "mms.test".into(),
                expires_at_ns: proof.until_ns,
                v4: Some(Family {
                    address: format!("192.0.2.{}", proof.address),
                    prefix: 24,
                    ..Family::default()
                }),
                v6: None,
            }),
            internet: a22x_bearer_core::INTERFACE,
            ims: "ims0",
            path_in_use: self.mms.token.is_some(),
        };
        let (staged, rejected) = rx
            .mms
            .event(&mut self.backend, &mut rx.inbox, proof.owner, now, event)
            .map_err(|_| "MMS confirmation")?;
        if matches!(
            rejected,
            Some(Unavailable::StaleRequest | Unavailable::StaleConfirmation)
        ) {
            return Ok(());
        }
        if rejected.is_some() {
            return self.withdraw_mms();
        }
        match staged.actions.as_slice() {
            [Action::Refresh { owner }] if *owner == proof.owner && self.mms.token.is_some() => {}
            [Action::Export { owner, token }]
                if *owner == proof.owner && self.mms.token.is_none() =>
            {
                // Native MM dispatches from its own path table. Occupy the
                // unique slot before acknowledging this exact export token.
                let ready = rx.mms.state().staged(*token).is_some();
                if ready {
                    self.mms.token = Some(*token)
                }
                let at = a22x_n084_io::clock().map_err(|_| "clock")?.boot_ns;
                let (done, denied) = rx
                    .mms
                    .event(
                        &mut self.backend,
                        &mut rx.inbox,
                        proof.owner,
                        at,
                        Event::Exported {
                            registration,
                            token: *token,
                            success: ready,
                        },
                    )
                    .map_err(|_| "MMS export")?;
                if denied.is_some()
                    || !matches!(done.actions.as_slice(),[Action::Advertise{owner}] if *owner==proof.owner)
                {
                    // The controller already applied the refusal. Only the
                    // matching tentative export belongs to this callback.
                    if self.mms.token == Some(*token) {
                        self.mms.token = None;
                    }
                    return Ok(());
                }
            }
            _ => return Err("unexpected MMS transition".into()),
        };
        self.mms.confirmed = Some(proof);
        rx.mms_registration = Some(registration);
        if self.current_mms().is_none() {
            return self.withdraw_mms();
        }
        self.announce_mms()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incoming::mms_adapter::{pending, published};
    use dbus::arg::{Dict, Variant};

    fn properties(msg: &Message) -> Props {
        msg.read3::<String, Props, Vec<String>>().unwrap().1
    }

    fn paths(props: &Props) -> Vec<String> {
        props["Bearers"]
            .0
            .as_iter()
            .unwrap()
            .map(|path| path.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn staged_expired_and_replaced_links_never_own_a_public_path() {
        let (staged, _, _) = pending();
        let owner = staged.state().intent().unwrap().binding();
        assert!(active(staged.state(), owner, 12).is_none());
        let (controller, _) = published();
        let state = controller.state();
        let next = Binding {
            generation: owner.generation + 1,
            ..owner
        };
        assert!(active(state, next, 13).is_none());
        assert!(active(
            state,
            Binding {
                slot: Slot::Two,
                ..owner
            },
            13
        )
        .is_none());
        let live = active(state, owner, 19).unwrap();
        let fields = fields(live.bearer);
        assert_eq!(fields.len(), 13);
        assert_eq!(fields["Interface"].0.as_str(), Some("mms0"));
        let config = fields["Properties"]
            .0
            .as_any()
            .downcast_ref::<Props>()
            .unwrap();
        assert_eq!(config["apn-type"].0.as_u64(), Some(8));
        assert_eq!(config["apn"].0.as_str(), Some("mms.test"));
        assert!(active(state, owner, 20).is_none());
    }

    #[test]
    fn activation_refresh_and_withdrawal_publish_once_per_change() {
        use a22x_mms_service::{Action, Context, Event};
        let (mut controller, registration) = published();
        let owner = controller.state().intent().unwrap().binding();
        let first = active(controller.state(), owner, 13).unwrap();
        let key = first.key;
        let add = announcement(None, first).unwrap();
        assert_eq!(add.path().as_deref(), Some(&*modem(Slot::One)));
        let up = properties(&add);
        assert_eq!(paths(&up), [BEARER1, MMS_BEARER]);
        assert_eq!(up["MaxBearers"].0.as_u64(), Some(2));
        assert_eq!(up["MaxActiveBearers"].0.as_u64(), Some(2));
        assert!(announcement(Some(key), active(controller.state(), owner, 14).unwrap()).is_none());
        let changes = controller
            .observe(
                owner,
                15,
                Event::Confirm {
                    registration,
                    link: Box::new(Context {
                        request: key.request,
                        slot: Slot::One,
                        cid: 4,
                        interface: "mms0".into(),
                        role: "mms".into(),
                        confirmed: true,
                        isolated_routes: true,
                        apn: "mms.test".into(),
                        expires_at_ns: 26,
                        v4: Some(Family {
                            address: "192.0.2.42".into(),
                            prefix: 24,
                            ..Default::default()
                        }),
                        v6: None,
                    }),
                    internet: "data0",
                    ims: "ims0",
                    path_in_use: true,
                },
            )
            .unwrap();
        assert!(matches!(changes.as_slice(), [Action::Refresh { .. }]));
        let refreshed = active(controller.state(), owner, 20).unwrap();
        let mut publication = Publication {
            announced: Some(refreshed.key),
            ..Default::default()
        };
        let update = announcement(Some(key), refreshed).unwrap();
        assert_eq!(update.path().as_deref(), Some(MMS_BEARER));
        assert!(properties(&update).contains_key("Ip4Config"));
        assert!(matches!(
            controller.check(owner, 26, registration).as_slice(),
            [Action::Withdraw { .. }]
        ));
        assert!(active(controller.state(), owner, 26).is_none());
        let next = Binding {
            generation: 2,
            ..owner
        };
        assert!(publication.withdraw(next, next, true).is_empty());
        let retired = publication.withdraw(owner, owner, true);
        assert_eq!(retired.len(), 2);
        assert_eq!(retired[0].path().as_deref(), Some(MMS_BEARER));
        assert_eq!(properties(&retired[0])["Connected"].0.as_i64(), Some(0));
        let down = properties(&retired[1]);
        assert_eq!(paths(&down), [BEARER1]);
        assert_eq!(down["MaxBearers"].0.as_u64(), Some(1));
        assert_eq!(down["MaxActiveBearers"].0.as_u64(), Some(1));
        assert!(publication.withdraw(owner, owner, true).is_empty());
        assert!(paths(&listing(true, false)).is_empty());
    }

    #[test]
    fn a_recovered_radio_does_not_readvertise_a_withdrawn_confirmation() {
        let (controller, _) = published();
        let state = controller.state();
        let owner = state.intent().unwrap().binding();
        let key = active(state, owner, 13).unwrap().key;
        let mut publication = Publication {
            announced: Some(key),
            ..Default::default()
        };
        assert!(publication.fresh(key));
        let retired = publication.withdraw(owner, owner, false);
        assert_eq!(retired.len(), 2);
        assert!(paths(&properties(&retired[1])).is_empty());
        assert!(!publication.fresh(active(state, owner, 14).unwrap().key));
        assert!(publication.fresh(Export {
            deadline: key.deadline + 1,
            ..key
        }));
    }

    #[test]
    fn dedicated_apn_and_mms_role_cannot_activate_internet() {
        let (controller, _, _) = pending();
        let primary = modem(Slot::One);
        for (iface, member) in [(SIMPLE, "Connect"), (MODEM, "CreateBearer")] {
            let check = |entries: &[(&str, Value)], state: Option<&State>| {
                let values = entries
                    .iter()
                    .map(|(key, v)| (*key, Variant(v.0.box_clone())));
                let msg = Message::new_method_call(MM, primary.clone(), iface, member)
                    .unwrap()
                    .append1(Dict::new(values));
                Manager::guard_activation(&primary, iface, member, &msg, state)
            };
            let state = Some(controller.state());
            assert_eq!(
                check(&[("apn", value("MMS.Test".to_owned()))], state),
                Err(Error::Unsupported)
            );
            assert_eq!(
                check(&[("apn-type", value(9u32))], None),
                Err(Error::Unsupported)
            );
            assert_eq!(
                check(
                    &[
                        ("apn", value("mms.test".to_owned())),
                        ("apn", value("data.test".to_owned()))
                    ],
                    state
                ),
                Err(Error::InvalidArgs)
            );
            assert_eq!(
                check(&[("apn", value("data.test".to_owned()))], state),
                Ok(())
            );
        }
        for member in ["Connect", "Disconnect"] {
            let msg = Message::new_method_call(MM, MMS_BEARER, BEARER, member).unwrap();
            assert_eq!(
                Manager::guard_activation(MMS_BEARER, BEARER, member, &msg, None),
                Err(Error::Unsupported)
            );
        }
    }

    #[test]
    fn dedicated_path_requires_a_live_primary_context() {
        let primary = modem(Slot::One);
        assert_eq!(
            check_target(&primary, MMS_BEARER, || true),
            Err(Error::Unsupported)
        );
        assert_eq!(
            check_target(&primary, MMS_BEARER, || false),
            Err(Error::InvalidArgs)
        );
        assert_eq!(
            check_target(&modem(Slot::Two), MMS_BEARER, || panic!("foreign driver")),
            Err(Error::InvalidArgs)
        );
        for target in ["/", BEARER1] {
            assert!(check_target(&primary, target, || panic!("ordinary data")).is_ok());
        }
    }
}
