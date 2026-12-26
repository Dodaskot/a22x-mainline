// SPDX-License-Identifier: GPL-2.0-or-later
//! The SIM which the user has chosen for mobile data is kept in the profiles
//! of NetworkManager: the preferred one has the lower route metric. When the
//! card of that choice is in the other slot now, the preference moves to the
//! profile of that slot, with the switch for mobile data, as the Settings
//! would write it. The data service sees the change and does the rest.
//!
//! NetworkManager answers in its own time. A thread waits for it.
use a22x_network_core::{profile_slot, Slot};
use dbus::{
    arg::{prop_cast, PropMap, RefArg, Variant},
    blocking::Connection,
};
use std::{collections::HashMap, sync::mpsc, time::Duration};

const NM: &str = "org.freedesktop.NetworkManager";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings";
const SETTINGS: &str = "org.freedesktop.NetworkManager.Settings";
const PROFILE: &str = "org.freedesktop.NetworkManager.Settings.Connection";
const LIMIT: Duration = Duration::from_secs(5);
const TO_DISK: u32 = 1;
/// Its answer for a profile without any secret.
const NO_SECRETS: &str = "org.freedesktop.NetworkManager.AgentManager.NoSecrets";
/// The two values which the Settings write, see `network_core::nm`.
const PREFERRED: i64 = 1040;
const STANDBY: i64 = 1050;

/// The Settings give the name servers of the chosen SIM the same preference.
fn dns_priority(metric: i64) -> i32 {
    if metric == PREFERRED {
        115
    } else {
        120
    }
}

type Profile = HashMap<String, PropMap>;
type Checked<T> = Result<T, &'static str>;

/// A change which is on its way.
pub(crate) struct Move {
    pub(crate) to: Slot,
    done: mpsc::Receiver<Checked<bool>>,
}

impl Move {
    pub(crate) fn begin(to: Slot) -> std::io::Result<Self> {
        let (tell, done) = mpsc::channel();
        std::thread::Builder::new()
            .name("data-choice".into())
            .spawn(move || {
                let moved = Connection::new_system()
                    .map_err(|_| "no bus")
                    .and_then(|bus| prefer(&bus, to));
                let _ = tell.send(moved);
            })?;
        Ok(Self { to, done })
    }

    /// None while it goes on. Whether something was changed.
    pub(crate) fn poll(&self) -> Option<Checked<bool>> {
        match self.done.try_recv() {
            Ok(end) => Some(end),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("the thread has ended")),
        }
    }
}

fn text<'a>(section: Option<&'a PropMap>, key: &str) -> &'a str {
    section
        .and_then(|s| s.get(key)?.0.as_str())
        .unwrap_or_default()
}

/// The slot of a mobile connection.
fn slot(profile: &Profile) -> Option<Slot> {
    let (con, gsm) = (profile.get("connection"), profile.get("gsm"));
    if text(con, "type") != "gsm" || gsm.is_none() {
        return None;
    }
    let names = (text(gsm, "device-id"), text(con, "interface-name"));
    profile_slot(names.0, names.1, text(gsm, "sim-id"))
}

fn metric(profile: &Profile, family: &str) -> Option<i64> {
    profile.get(family)?.get("route-metric")?.0.as_i64()
}

fn preferred(profile: &Profile) -> bool {
    ["ipv4", "ipv6"]
        .iter()
        .any(|family| metric(profile, family) == Some(PREFERRED))
}

/// Without a word about it a profile is in use.
fn in_use(profile: &Profile) -> bool {
    let con = profile.get("connection");
    con.and_then(|c| prop_cast::<bool>(c, "autoconnect").copied())
        .unwrap_or(true)
}

fn set(profile: &mut Profile, value: i64) {
    for family in ["ipv4", "ipv6"] {
        let Some(section) = profile.get_mut(family) else {
            continue;
        };
        if !matches!(text(Some(section), "method"), "disabled" | "ignore") {
            section.insert("route-metric".into(), Variant(Box::new(value)));
            let dns = dns_priority(value);
            section.insert("dns-priority".into(), Variant(Box::new(dns)));
        }
    }
}

/// The whole profile, with what NetworkManager leaves out of GetSettings. An
/// update without its secrets would delete them.
fn whole(bus: &Connection, path: &str) -> Checked<Profile> {
    let proxy = bus.with_proxy(NM, path, LIMIT);
    let (mut profile,): (Profile,) = proxy
        .method_call(PROFILE, "GetSettings", ())
        .map_err(|_| "a profile cannot be read")?;
    let (secrets,): (Profile,) =
        proxy
            .method_call(PROFILE, "GetSecrets", ("gsm",))
            .or_else(|e| match e.name() {
                // It gives every secret which it keeps itself. An agent keeps
                // its own ones, and an update does not touch those.
                Some(NO_SECRETS) => Ok((Profile::new(),)),
                _ => Err("the secrets of a profile cannot be read"),
            })?;
    for (section, values) in secrets {
        profile.entry(section).or_default().extend(values);
    }
    Ok(profile)
}

fn write(bus: &Connection, path: &str, profile: Profile) -> Checked<()> {
    bus.with_proxy(NM, path, LIMIT)
        .method_call(PROFILE, "Update2", (profile, TO_DISK, PropMap::new()))
        .map(|(_,): (PropMap,)| ())
        .map_err(|_| "a profile cannot be written")
}

/// False: the preference is there already.
fn prefer(bus: &Connection, to: Slot) -> Checked<bool> {
    let (mut paths,): (Vec<dbus::Path<'static>>,) = bus
        .with_proxy(NM, PATH, LIMIT)
        .method_call(SETTINGS, "ListConnections", ())
        .map_err(|_| "NetworkManager does not answer")?;
    paths.sort_unstable();
    let (mut old, mut own) = (Vec::new(), Vec::new());
    for path in paths {
        let (profile,): (Profile,) = bus
            .with_proxy(NM, &path, LIMIT)
            .method_call(PROFILE, "GetSettings", ())
            .map_err(|_| "a profile cannot be read")?;
        match slot(&profile) {
            Some(slot) if slot == to => own.push((path, preferred(&profile), in_use(&profile))),
            Some(_) if preferred(&profile) => old.push((path, in_use(&profile))),
            _ => (),
        }
    }
    if old.is_empty() && own.iter().any(|p| p.1) {
        return Ok(false);
    }
    // The one which was preferred there before, else one in use.
    own.sort_by_key(|(_, preferred, used)| (!preferred, !used));
    let (path, _, _) = own.first().ok_or("the slot has no profile")?;
    let on = old.is_empty() || old.iter().any(|(_, used)| *used);
    let mut profile = whole(bus, path)?;
    set(&mut profile, PREFERRED);
    let con = profile.entry("connection".into()).or_default();
    con.insert("autoconnect".into(), Variant(Box::new(on)));
    write(bus, path, profile)?;
    for (path, _) in &old {
        let done = whole(bus, path).and_then(|mut profile| {
            set(&mut profile, STANDBY);
            write(bus, path, profile)
        });
        if let Err(why) = done {
            // Two preferred profiles name no SIM. Back to the one before.
            if let Ok(mut profile) = whole(bus, own[0].0.as_ref()) {
                set(&mut profile, STANDBY);
                let _ = write(bus, own[0].0.as_ref(), profile);
            }
            return Err(why);
        }
    }
    Ok(true)
}

#[cfg(test)]
#[path = "nm_choice_tests.rs"]
mod tests;
