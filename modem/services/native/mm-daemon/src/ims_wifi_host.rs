// SPDX-License-Identifier: GPL-2.0-or-later
//! The real surroundings of the Wi-Fi provider. Every socket is bound to
//! the index of the current uplink, and the modem is only reached through
//! the port of the line in question.
use super::{
    now, routes, rt,
    wifi::{known_home, Attempts, Cut, Names, Provider, Terms, World},
    Binding, Driver, Home, Serving, Slot, Turn,
};
use crate::wifi_sound::{Voice, SOCKET};
use a22x_carrier_profile::Profile;
use a22x_epdg_trust::Store;
use a22x_ims_access::{
    swu::{Outer, Trust},
    Clock, Entropy, Modem, Uplink as Sockets, Urandom,
};
use a22x_ims_line_native::access::Calls;
use a22x_radio_core::access::{LTE, NR};
use a22x_wifi_line::{
    cards::Choice,
    resolve::Lookup,
    uplink::{index, Host, Uplink},
};
use dbus::{blocking::Connection, Message};
use std::{
    cell::RefCell,
    io,
    net::IpAddr,
    num::{NonZeroU32, NonZeroU64},
    os::unix::fs::MetadataExt,
    path::Path,
    rc::Rc,
};

const SETTINGS: &str = "/etc/a22x";
/// The system's own issuers, and the ones which an owner has added.
const ISSUERS: &str = "/etc/ssl/certs/ca-certificates.crt";
const MORE: &str = "/etc/a22x/epdg-issuers.pem";

struct Bus<'a>(&'a Connection);

impl Host for Bus<'_> {
    fn send(&mut self, message: Message) -> Option<u32> {
        self.0.channel().send(message).ok()
    }
    fn index(&mut self, interface: &str) -> Option<NonZeroU32> {
        index(interface)
    }
}

struct Real<'a, 't>(&'a mut Turn<'t>);

impl Host for Real<'_, '_> {
    fn send(&mut self, message: Message) -> Option<u32> {
        Bus(self.0.bus).send(message)
    }
    fn index(&mut self, interface: &str) -> Option<NonZeroU32> {
        index(interface)
    }
}

impl World for Real<'_, '_> {
    fn modem(&mut self, owner: Binding, run: &mut dyn FnMut(&mut dyn Modem)) {
        run(&mut routes::provider::Port::new(self.0, owner));
    }
    fn names(&mut self, name: &str, up: &Uplink, now: u64) -> Box<dyn Names> {
        Box::new(Lookup::new(name, &up.link.servers, up.index, now))
    }
    fn outer(&mut self, index: NonZeroU32, gateway: IpAddr) -> io::Result<Box<dyn Outer>> {
        Ok(Box::new(Sockets::open(index, gateway)?))
    }
    fn entropy(&mut self) -> io::Result<Box<dyn Entropy>> {
        Ok(Box::new(Urandom::open()?))
    }
    fn trust(&mut self) -> io::Result<Rc<dyn Trust>> {
        let mut files = vec![Path::new(ISSUERS)];
        files.extend(Some(Path::new(MORE)).filter(|p| p.exists()));
        Ok(Rc::new(Store::open(&files)?))
    }
    fn terms(&mut self, owner: Binding, home: Home) -> Option<Terms> {
        let own = self.0.profiles[owner.slot as usize].as_ref();
        let own = own.filter(|(of, _)| *of == owner).map(|(_, p)| p);
        Terms::new(own.unwrap_or(&Profile::default()), home)
    }
}

impl Driver {
    /// After both cellular clients. An error of this part ends only this
    /// part, and the next turn starts it again without any path.
    pub(super) fn wifi_turn(&mut self, t: &mut Turn<'_>) {
        let Ok(at) = rt::clock() else { return };
        let clock = Clock {
            boot_ns: at.boot_ns,
            mono_ns: at.monotonic_ns,
        };
        let mut cuts = [None, None];
        for slot in Slot::ALL {
            let i = slot as usize;
            let view = t.b.line(slot);
            let Ok(process) = t.work.ims_process_for(slot) else {
                return;
            };
            let client = &self.lines[i];
            // This cut is about the cell. A client over Wi-Fi is not there.
            let cell = client.air.is_none();
            let wishes = t.policy.profile.ims_line_preferences(slot).ok();
            let flight = wishes.is_some_and(|p| p.radio_blocked);
            let barred = wishes.is_some_and(|p| !p.switch_on);
            cuts[i] = t.cards[i].filter(|b| view.owner == *b).map(|owner| Cut {
                view,
                home: {
                    let profile = t.profiles[i].as_ref();
                    let told = profile.is_some_and(|(of, _)| *of == owner);
                    let card = || t.data.card_home(owner);
                    known_home(&mut self.homes[i], owner, t.home(owner), card).filter(|_| told)
                },
                process: process.filter(|_| cell),
                running: client
                    .running
                    .as_ref()
                    .filter(|r| cell && !r.released)
                    .map(|r| (r.selection.owner, r.worker)),
                idle: !cell || client.idle(),
                flight,
                barred,
                packet: t.lines[i].is_some_and(|r| r.access & (LTE | NR) != 0),
                waits: client.waits().filter(|_| cell),
            });
        }
        for (client, slot) in self.lines.iter_mut().zip(Slot::ALL) {
            let Ok(process) = t.work.ims_process_for(slot) else {
                return;
            };
            client.report(process);
            let holds = |p: &Provider| p.holds(slot);
            client.elsewhere = self.wifi.as_ref().is_some_and(holds);
            client.yields = self.wifi.as_ref().is_some_and(|p| p.yields(slot));
            client.hurry = self.wifi.as_ref().is_some_and(|p| p.waits(slot));
        }
        let calls = if t.work.ims_voice_pending(t.b) {
            Calls::Busy
        } else {
            Calls::Idle
        };
        let run = NonZeroU64::new(at.boot_ns).unwrap_or(NonZeroU64::MIN);
        // The owner of this directory is the effective user.
        let Ok(uid) = std::fs::metadata("/proc/self").map(|m| m.uid()) else {
            return;
        };
        let provider = self
            .wifi
            .get_or_insert_with(|| Provider::new(SETTINGS.into(), uid, run, Attempts::Asked));
        if self.voice.is_none() && !std::mem::replace(&mut self.voice_tried, true) {
            match Voice::open(Path::new(SOCKET)) {
                Ok(voice) => self.voice = Some(Rc::new(RefCell::new(voice))),
                Err(e) => eprintln!("a22x-modemd: no sound for wifi calls ({:?})", e.kind()),
            }
        }
        if let Some(voice) = &self.voice {
            let known = |uid| t.policy.profile.client(uid).is_ok();
            voice.borrow_mut().poll(known);
        }
        let told = Slot::ALL.map(|s| provider.told(s));
        if let Err(error) = provider.turn(clock, &cuts, calls, &mut Real(t)) {
            eprintln!("a22x-modemd: wifi calling restarts after {error:?}");
            provider.stop(at.boot_ns);
            self.wifi = None;
            self.awake.0.turn(at.boot_ns, [None; 2], &mut self.awake.1);
            return;
        }
        if let Some(voice) = &self.voice {
            provider.play(&mut voice.borrow_mut());
        }
        for (client, slot) in self.lines.iter_mut().zip(Slot::ALL) {
            if let Some(offer) = provider.offer(slot) {
                client.air = Some(Serving {
                    home: offer.home,
                    air: offer.air,
                    net: Some(offer.net),
                    node: offer.node,
                });
                client.next_sample = 0;
            }
            let again = client.idle();
            if let Some(way) = client.air.as_mut().filter(|w| again && w.net.is_none()) {
                way.net = provider.net(slot);
            }
        }
        let standing = provider.awake();
        self.awake.0.turn(at.boot_ns, standing, &mut self.awake.1);
        let lines = Slot::ALL.map(|slot| {
            let owner = self.lines[slot as usize].air.as_ref()?.air.borrow().owner();
            provider.registered(slot).then_some(owner)
        });
        if let (Some(audio), Some(voice)) = (&mut t.work.audio, &self.voice) {
            audio.over_wifi(voice, lines);
        }
        for (slot, old) in Slot::ALL.into_iter().zip(told) {
            let new = provider.told(slot);
            if new != old {
                eprintln!("a22x-modemd: wifi{} {new}", slot.number());
            }
        }
    }

    /// The end of the service: nobody can call over Wi-Fi any more.
    pub(super) fn asleep(&mut self) {
        let now = now().unwrap_or(0);
        self.awake.0.turn(now, [None; 2], &mut self.awake.1);
    }

    /// How long the service was busy without looking at its packets.
    pub(in crate::service) fn turned(&self, ns: u64) {
        if let Some(voice) = &self.voice {
            voice.borrow_mut().turned(ns);
        }
    }

    /// Between two turns: only the packets of the tunnels. False without one.
    pub(in crate::service) fn carry(&mut self) -> bool {
        let (Some(provider), Ok(at)) = (&mut self.wifi, now()) else {
            return false;
        };
        let used = Slot::ALL.into_iter().any(|s| provider.call(s));
        if used {
            provider.carry(at);
        }
        used
    }

    /// True if the message was an answer for this part.
    pub(in crate::service) fn wifi_reply(&mut self, bus: &Connection, message: &Message) -> bool {
        let (Some(provider), Ok(at)) = (&mut self.wifi, now()) else {
            return false;
        };
        provider.reply(message, at, &mut Bus(bus))
    }

    pub(in crate::service) fn wifi_choice(
        &self,
        owner: Binding,
    ) -> Option<(Choice, String, &'static str)> {
        let provider = self.wifi.as_ref()?;
        let (choice, state) = provider.choice(owner)?;
        Some((choice, state.label(), provider.proof(owner.slot)))
    }

    /// Whether the registration and a call of this line go over Wi-Fi.
    /// The first: somebody in the session can carry the sound of a call.
    pub(in crate::service) fn wifi_over(&self, slot: Slot) -> (bool, bool, bool) {
        let voice = self.voice.as_ref().is_some_and(|v| v.borrow().ready());
        let over = |p: &Provider| (voice, p.registered(slot), p.call(slot));
        self.wifi.as_ref().map_or((voice, false, false), over)
    }

    /// When this line tries again by itself, how the present call goes, and
    /// the strength of the Wi-Fi in percent.
    pub(in crate::service) fn wifi_more(
        &self,
        slot: Slot,
    ) -> (Option<u64>, Option<crate::wifi_sound::Health>, Option<u8>) {
        let health = self.voice.as_ref().and_then(|v| v.borrow().health());
        let provider = self.wifi.as_ref();
        (
            provider.and_then(|p| p.next_try(slot)),
            health,
            provider.and_then(Provider::strength),
        )
    }

    /// Whether the card may use Wi-Fi calling while it is roaming.
    pub(in crate::service) fn wifi_roaming(&self, owner: Binding) -> bool {
        self.wifi.as_ref().is_some_and(|p| p.roaming(owner))
    }

    pub(in crate::service) fn choose_wifi_roaming(&mut self, owner: Binding, on: bool) -> bool {
        self.wifi
            .as_mut()
            .is_some_and(|p| p.choose_roaming(owner, on))
    }

    /// Whether Wi-Fi comes before VoLTE for the card.
    pub(in crate::service) fn wifi_first(&self, owner: Binding) -> bool {
        self.wifi.as_ref().is_some_and(|p| p.first(owner))
    }

    pub(in crate::service) fn choose_wifi_first(&mut self, owner: Binding, on: bool) -> bool {
        self.wifi
            .as_mut()
            .is_some_and(|p| p.choose_first(owner, on))
    }

    pub(in crate::service) fn choose_wifi(&mut self, owner: Binding, choice: Choice) -> bool {
        self.wifi.as_mut().is_some_and(|p| p.choose(owner, choice))
    }
}
