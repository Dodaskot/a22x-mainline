// SPDX-License-Identifier: MIT
//! Read-only profile selection for either modem, with independent bindings.
//! The caller owns the registered bus, event loop and generation changes.
#![forbid(unsafe_code)]

pub use a22x_nm_client::{
    policy::{nm::Modem, DEVICE_IDS, PORTS},
    Binding, Error, Operation, Slot, MATCH_RULES,
};
use a22x_profile_io::Read;
use a22x_profile_policy::{accepted_pinned, prefer_pinned, Context, DevicePolicy};
pub use a22x_profile_policy::{
    auto_pinned as auto, marked, Choice, Decision, Kind, Preference, Profile, Reject, Row,
};
use dbus::{blocking::Connection, Message};

fn policy(binding: Binding, modem: Modem<'_>, roaming: bool) -> Result<DevicePolicy<'_>, Error> {
    if !modem.matches_slot(binding.slot) {
        return Err(Error::InvalidArgs);
    }
    Ok(DevicePolicy {
        device: modem.device_id,
        home: modem.sim_operator,
        roaming,
    })
}

/// A preference for one observation. This does not authorize an activation.
pub fn prefer<'a>(
    rows: &[Row<'a>],
    binding: Binding,
    modem: Modem<'_>,
    roaming: Option<bool>,
    active: Option<&str>,
) -> Preference<'a> {
    prefer_pinned(
        rows,
        binding,
        Context {
            device: modem.device_id,
            sim: modem.sim_id,
            home: modem.sim_operator,
            port: PORTS[binding.slot as usize],
            network: modem.network,
            roaming,
            active,
        },
    )
}

/// Strict single-snapshot check. A live decision needs two complete snapshots.
pub fn accepted<'a>(
    rows: &[Row<'a>],
    binding: Binding,
    modem: Modem<'_>,
    roaming: bool,
) -> Option<Choice<&'a str>> {
    accepted_pinned(rows, binding, policy(binding, modem, roaming).ok()?)
}

struct Pending {
    op: Operation,
    read: Read,
}

#[derive(Default)]
struct Line {
    generation: u64,
    live: bool,
    serial: u64,
    pending: Option<Pending>,
}

/// One owner per registered connection. A borrowed connection keeps bus
/// identity stable even if another bus issues exactly the same unique names.
#[derive(Default)]
pub struct Settings<'bus> {
    bus: Option<&'bus Connection>,
    lines: [Line; 2],
}

impl<'bus> Settings<'bus> {
    /// A newer generation withdraws the old pending read for this slot.
    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        let line = &mut self.lines[binding.slot as usize];
        if binding.generation <= line.generation {
            return Err(Error::Stale);
        }
        *line = Line {
            generation: binding.generation,
            live: true,
            ..Line::default()
        };
        Ok(())
    }

    /// Retire this generation. Late replies cannot complete a later operation.
    pub fn interrupt(&mut self, binding: Binding) {
        let line = &mut self.lines[binding.slot as usize];
        if line.generation == binding.generation {
            line.pending = None;
            line.live = false;
        }
    }

    /// Cancel only the exact pending operation, leaving its binding usable.
    pub fn cancel(&mut self, op: Operation) {
        let line = &mut self.lines[op.binding.slot as usize];
        if line.pending.as_ref().is_some_and(|p| p.op == op) {
            line.pending = None;
        }
    }

    /// Use a fresh increasing serial within each binding. No request is sent
    /// until step. A read cannot replace another pending read on the same slot.
    pub fn start(
        &mut self,
        op: Operation,
        now_ns: u64,
        modem: Modem<'_>,
        roaming: bool,
    ) -> Result<(), Error> {
        let line = &mut self.lines[op.binding.slot as usize];
        if !line.live || op.binding.generation != line.generation {
            return Err(Error::Stale);
        }
        if line.pending.is_some() {
            return Err(Error::InProgress);
        }
        if op.serial == 0 {
            return Err(Error::InvalidArgs);
        }
        if op.serial <= line.serial {
            return Err(Error::Stale);
        }
        let ctx = policy(op.binding, modem, roaming)?;
        let read = Read::new_pinned(op, now_ns, ctx)?;
        line.serial = op.serial;
        line.pending = Some(Pending { op, read });
        Ok(())
    }

    pub fn deadline_ns(&self) -> Option<u64> {
        self.lines
            .iter()
            .filter_map(|line| line.pending.as_ref()?.read.deadline_ns())
            .min()
    }

    fn drive(
        &mut self,
        mut advance: impl FnMut(&mut Pending) -> Option<Decision>,
    ) -> Vec<Decision> {
        let mut done = Vec::new();
        for line in &mut self.lines {
            let Some(pending) = &mut line.pending else {
                continue;
            };
            if let Some(decision) = advance(pending) {
                done.push(decision);
                line.pending = None;
            }
        }
        done
    }

    fn bus_changed(&mut self) -> Vec<Decision> {
        self.drive(|pending| {
            Some(Decision {
                op: pending.op,
                result: Err(Error::Stale),
            })
        })
    }

    /// Queue at most one call per slot. The owner flushes the channel.
    #[must_use]
    pub fn step(&mut self, conn: &'bus Connection, now_ns: u64) -> Vec<Decision> {
        if !std::ptr::eq(*self.bus.get_or_insert(conn), conn) {
            return self.bus_changed();
        }
        self.drive(|pending| pending.read.step(conn, now_ns))
    }

    /// Forward messages in arrival order, including owner and settings signals.
    #[must_use]
    pub fn dispatch(&mut self, conn: &Connection, now_ns: u64, message: &Message) -> Vec<Decision> {
        if self.bus.is_some_and(|bus| !std::ptr::eq(bus, conn)) {
            return self.bus_changed();
        }
        // A connection's address alone cannot attest its registered name.
        // Recheck both before accepting any reply, just as on step().
        self.drive(|pending| pending.read.dispatch_on(conn, now_ns, message))
    }

    /// Expiry is inclusive. Completed and cancelled reads yield no more events.
    #[must_use]
    pub fn expire(&mut self, now_ns: u64) -> Vec<Decision> {
        self.drive(|pending| pending.read.expire(now_ns))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use a22x_profile_policy::{Connection as ProfileConnection, Gsm, Ip, CALL_NS};

    fn modem(slot: Slot) -> Modem<'static> {
        Modem {
            device_id: DEVICE_IDS[slot as usize],
            sim_id: "",
            sim_operator: ["00101", "001010"][slot as usize],
            network: ["001010", "00101"][slot as usize],
        }
    }

    #[test]
    fn a_visited_network_and_a_peer_home_cannot_replace_the_selected_home() {
        let rows = Slot::ALL.map(|slot| {
            let m = modem(slot);
            let ip = Ip {
                method: "auto",
                never_default: false,
            };
            Row {
                path: [
                    "/org/freedesktop/NetworkManager/Settings/1",
                    "/org/freedesktop/NetworkManager/Settings/2",
                ][slot as usize],
                profile: Profile {
                    connection: ProfileConnection {
                        kind: Some("gsm"),
                        interface_name: PORTS[slot as usize],
                        ..Default::default()
                    },
                    gsm: Gsm {
                        device_id: m.device_id,
                        sim_operator_id: m.sim_operator,
                        auto_config: true,
                        ..Default::default()
                    },
                    ipv4: ip,
                    ipv6: ip,
                    ..Default::default()
                },
            }
        });
        for slot in Slot::ALL {
            let owner = Binding {
                slot,
                generation: 1,
            };
            let m = modem(slot);
            let selected = rows[slot as usize];
            for entries in [&rows[..], std::slice::from_ref(&selected)] {
                assert_eq!(
                    accepted(entries, owner, m, true).unwrap().path,
                    selected.path
                );
                for code in ["", m.network] {
                    let changed = Modem {
                        sim_operator: code,
                        ..m
                    };
                    assert!(accepted(entries, owner, changed, true).is_none());
                }
            }
        }
    }

    #[test]
    fn losing_one_slot_does_not_cancel_or_reassign_the_other_home_read() {
        for absent in Slot::ALL {
            let mut s = Settings::default();
            let operations = Slot::ALL.map(|slot| Operation {
                binding: Binding {
                    slot,
                    generation: 1,
                },
                serial: 1,
            });
            for op in operations {
                s.bind(op.binding).unwrap();
                s.start(op, 0, modem(op.binding.slot), true).unwrap();
            }
            let old = operations[absent as usize];
            let peer = operations[1 - absent as usize];
            s.interrupt(old.binding);
            let replacement = Binding {
                slot: absent,
                generation: 2,
            };
            s.bind(replacement).unwrap();
            let mut no_home = modem(absent);
            no_home.sim_operator = "";
            let next = Operation {
                binding: replacement,
                serial: 1,
            };
            assert_eq!(s.start(next, 1, no_home, false), Err(Error::InvalidArgs));
            s.start(next, 1, modem(absent), true).unwrap();
            s.interrupt(old.binding);
            let done = s.expire(CALL_NS);
            assert_eq!(done.len(), 1);
            assert_eq!(done[0].op, peer);
            assert_eq!(s.deadline_ns(), Some(CALL_NS + 1));
            s.cancel(next);
            assert!(s.expire(u64::MAX).is_empty());
        }
    }
}
