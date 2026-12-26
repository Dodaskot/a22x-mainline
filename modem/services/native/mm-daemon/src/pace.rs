// SPDX-License-Identifier: GPL-2.0-or-later
//! One line a minute while the service does not rest: how often the loop
//! woke, how many full turns it made, what came in and what kept it from
//! resting. Only interface and member names and the bus names of senders,
//! never arguments. Silent while the phone is idle.
use std::collections::HashMap;

/// The length of one report window.
const WINDOW_NS: u64 = 60_000_000_000;
/// A settled phone wakes about once a second and makes a complete turn
/// every ten seconds. Report a minute above two wakes a second or above one
/// turn every two seconds.
const BUSY_TURNS: u32 = 30;
const BUSY_LOOPS: u32 = 120;

#[derive(Default)]
pub(crate) struct Pace {
    since: u64,
    loops: u32,
    /// Wakes for a message and for an IMS descriptor; the rest are timers.
    by_message: u32,
    by_ims: u32,
    turns: u32,
    messages: HashMap<String, u32>,
    reasons: HashMap<&'static str, u32>,
}

impl Pace {
    pub(crate) fn woke(&mut self, message: bool, ims: bool) {
        self.loops = self.loops.saturating_add(1);
        self.by_message = self.by_message.saturating_add(u32::from(message));
        self.by_ims = self.by_ims.saturating_add(u32::from(ims && !message));
    }

    /// A full turn and the reason why the service could not rest.
    pub(crate) fn turn(&mut self, reason: &'static str) {
        self.turns = self.turns.saturating_add(1);
        *self.reasons.entry(reason).or_default() += 1;
    }

    pub(crate) fn message(&mut self, m: &dbus::Message) {
        if self.messages.len() >= 64 {
            return;
        }
        let kind = match m.msg_type() {
            dbus::MessageType::MethodCall => "call",
            dbus::MessageType::Signal => "signal",
            dbus::MessageType::MethodReturn => "reply",
            dbus::MessageType::Error => "error",
        };
        let key = format!(
            "{kind} {}.{} from {}",
            m.interface().as_deref().unwrap_or("-"),
            m.member().as_deref().unwrap_or("-"),
            m.sender().as_deref().unwrap_or("-"),
        );
        *self.messages.entry(key).or_default() += 1;
    }

    /// At the end of a window: the line to write, if the window was busy.
    pub(crate) fn report(&mut self, now: u64) -> Option<String> {
        if self.since == 0 {
            self.since = now;
            return None;
        }
        if now.saturating_sub(self.since) < WINDOW_NS {
            return None;
        }
        let busy = self.turns > BUSY_TURNS || self.loops > BUSY_LOOPS;
        let line = busy.then(|| {
            let top = |map: &HashMap<_, u32>| {
                let mut rows: Vec<_> = map.iter().map(|(k, n)| (*n, k)).collect();
                rows.sort_by_key(|row| std::cmp::Reverse(row.0));
                rows.iter()
                    .take(4)
                    .map(|(n, k)| format!("{k} x{n}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            format!(
                "busy minute: loops={} (timer {} message {} IMS {}) turns={} rest held by [{}] messages [{}]",
                self.loops,
                self.loops - self.by_message - self.by_ims,
                self.by_message,
                self.by_ims,
                self.turns,
                top(&self.reasons.iter().map(|(k, n)| (k.to_string(), *n)).collect()),
                top(&self.messages),
            )
        });
        *self = Self {
            since: now,
            ..Self::default()
        };
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000_000;

    #[test]
    fn an_idle_minute_is_silent_and_a_busy_one_names_its_causes() {
        let mut p = Pace::default();
        assert_eq!(p.report(S), None);
        // One wake a second and a turn every ten, as a settled phone.
        for i in 0..60 {
            p.woke(false, false);
            if i % 10 == 0 {
                p.turn("none");
            }
        }
        assert_eq!(p.report(30 * S), None);
        assert_eq!(p.report(61 * S), None);
        // Seven turns a second, held by profile work, and a client polling.
        let call = dbus::Message::new_method_call(
            "org.freedesktop.ModemManager1",
            "/org/freedesktop/ModemManager1",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
        )
        .unwrap();
        for i in 0..420 {
            p.woke(i % 2 == 0, i % 3 == 0);
            p.turn(if i % 3 == 0 {
                "IMS timer"
            } else {
                "profile work"
            });
            p.message(&call);
        }
        let line = p.report(122 * S).unwrap();
        assert!(
            line.starts_with("busy minute: loops=420 (timer 140 message 210 IMS 70) turns=420"),
            "{line}"
        );
        assert!(line.contains("profile work x280"), "{line}");
        assert!(line.contains("IMS timer x140"), "{line}");
        assert!(
            line.contains("call org.freedesktop.DBus.ObjectManager.GetManagedObjects from - x420"),
            "{line}"
        );
        // The next window starts empty.
        assert_eq!(p.report(183 * S), None);
    }
}
