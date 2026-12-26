// SPDX-License-Identifier: GPL-2.0-or-later
//! The first Internet definition can precede both IP configuration and
//! NetworkManager's first Connect. A hint is never permission to reopen it.
use super::{bearer, files, primary_connectivity, Binding, Controller, Slot, Work};
use crate::source::Source;

fn initial(v: files::Snapshot) -> bool {
    v.selected == Some(Slot::One)
        && v.explicit == Some(Slot::One)
        && v.radio_on
        && v.mobile_enabled
        && v.session.is_none()
        && v.lane
            == Some(files::Lane {
                slot: Slot::One,
                phase: 0,
                want: 0,
                step: 0,
                fail: 0,
                switches: 0,
            })
}

/// Settled by the user or the settings: no hint for SIM1 will follow.
#[cfg(feature = "service")]
fn unwanted(v: files::Snapshot) -> bool {
    v.selected == Some(Slot::Two)
        || v.selected.is_some() && v.explicit != Some(Slot::One)
        || !v.radio_on
        || !v.mobile_enabled
}

/// Only this kind of profile can be offered, see `offer_pair`.
#[cfg(feature = "service")]
fn offerable(apn: Option<&(u8, String, String, String)>) -> bool {
    apn.is_some_and(|(kind, _, user, password)| {
        *kind == 6 && user.is_empty() && password.is_empty()
    })
}

fn offer(raw: &str, run_ns: u64, apn: &files::Apn<'_>) -> Option<String> {
    let token = raw.strip_prefix("first ")?.strip_suffix('\n')?;
    offer_pair(token, run_ns, apn)
}

fn offer_pair(token: &str, run_ns: u64, apn: &files::Apn<'_>) -> Option<String> {
    let mut parts = token.split('/');
    let mut fields = [0u64; 6];
    for field in &mut fields {
        let s = parts.next()?;
        if s.starts_with('0') || !s.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        *field = s.parse().ok()?;
    }
    let [run, owner, e1, c1, e2, c2] = fields;
    if parts.next().is_some()
        || fields.contains(&u64::MAX)
        || run != run_ns
        || owner >= u64::from(u32::MAX)
        || e1 > c1
        || e2 > c2
    {
        return None;
    }
    // Same label and credential restrictions as on return from SIM2.
    files::ReturnProfile::from_selection(apn)?;
    let (kind, name, auth) = apn.fields();
    if kind != "ipv4v6" || auth.is_some() {
        return None;
    }
    Some(format!("0 {kind} {name} {token}"))
}

// A close of an established named primary session has a distinct, single-use
// ticket. Never infer one from a missing address, an ACK, or a startup hint.
fn resume_lane(v: files::Snapshot) -> Option<u32> {
    let mut lane = v.lane?;
    let switches = u32::try_from(lane.switches).ok()?;
    lane.switches = 0;
    (switches != u32::MAX
        && v.owner.is_none()
        && v.status.pdn == Some(0)
        && initial(files::Snapshot {
            lane: Some(lane),
            ..v
        }))
    .then_some(switches)
}

fn ticket(raw: &str, switches: u32) -> Option<(&str, u32)> {
    let token = raw.strip_prefix("resume ")?.strip_suffix('\n')?;
    let (pair, suffix) = token.split_once('@')?;
    let id = suffix.split_once('/')?.0.parse::<u32>().ok()?;
    (id != 0 && id != u32::MAX && switches != u32::MAX && suffix == format!("{id}/{switches}"))
        .then_some((pair, id))
}

fn resume_offer(raw: &str, run: u64, switches: u32, apn: &files::Apn<'_>) -> Option<(u32, String)> {
    let (pair, id) = ticket(raw, switches)?;
    let line = offer_pair(pair, run, apn)?;
    Some((id, format!("{line}@{id}/{switches}")))
}

fn configured_hint(
    owner: Binding,
    run: u64,
    now: u64,
    sample: files::Snapshot,
    view: a22x_data_service::mm::View,
) -> Option<&'static str> {
    if primary_connectivity(owner, now, sample, view) != Some((true, false))
        || view.state != 11
        || !sample.radio_on
        || sample.explicit != Some(Slot::One)
        || sample.selected != sample.explicit
        || sample.owner != sample.selected
        || sample.status.stamps_ms[0] != Some(run / 1_000_000)
        || !matches!(sample.status.registered, Some(8 | 12))
        || sample.status.pdn != Some(5)
        || sample.status.faults != [Some(0); 4]
        || sample.lane
            != Some(files::Lane {
                slot: Slot::One,
                phase: 5,
                want: 0,
                step: 0,
                fail: 0,
                switches: 0,
            })
    {
        return None;
    }
    let session = sample.session?;
    let config = view.config;
    if bearer::bearer_config(session, sample.dns64, config.family?).ok()? != config {
        return None;
    }
    Some(
        if session.family() == Some(bearer::Family::Ipv6) && config.ipv6?.dns == [None; 2] {
            "SIM1 first internet profile unused, IPv6-only bearer has no MM DNS, reachability unknown"
        } else {
            "SIM1 first internet profile unused, bearer configured, reachability unknown"
        },
    )
}

impl Controller {
    /// Whether the module waits for a profile in vain. An observation or a
    /// home network which is still missing is no answer.
    #[cfg(feature = "service")]
    pub(crate) fn first_unwanted(&mut self, owner: Option<Binding>) -> bool {
        self.sample.is_some_and(unwanted)
            || owner
                .and_then(|b| self.primary_access(b))
                .is_some_and(|access| !offerable(access.apn.as_ref()))
    }

    pub(crate) fn resume_candidate(&self) -> Option<u32> {
        if self.resample || !self.idle_except(None) {
            return None;
        }
        resume_lane(self.sample?)
    }

    pub(crate) fn resume_internet(
        &mut self,
        owners: [Binding; 2],
        source: &Source,
        work: &mut Work,
        raw: &str,
        tried: Option<(u64, u32)>,
    ) -> Option<((u64, u32), String)> {
        let switches = self.resume_candidate()?;
        let (_, id) = ticket(raw, switches)?;
        let key = (source.epoch()?, id);
        if tried == Some(key)
            || owners[0].slot != Slot::One
            || owners[1].slot != Slot::Two
            || owners.iter().any(|b| b.generation == 0)
            || self.bindings != owners.map(Some)
        {
            return None;
        }
        self.read_primary_template(owners[0], source, work, None, |template, apn| {
            if template.revision != 0 || !template.control.network_default() {
                return None;
            }
            let (fresh, line) = resume_offer(raw, template.run_ns, switches, apn)?;
            ((template.run_ns, fresh) == key).then_some((key, line))
        })
    }

    /// Losing a startup hint is not loss of the PDN. Report only what the
    /// same, still connected bearer publishes. This never grants a retry.
    pub(crate) fn first_hint_note(
        &self,
        owners: [Binding; 2],
        run: u64,
        now: u64,
    ) -> Option<&'static str> {
        if self.resample || self.bindings != owners.map(Some) {
            return None;
        }
        let sample = self.sample?;
        let view = self.service.projection(owners[0]).ok()?;
        configured_hint(owners[0], run, now, sample, view)
    }

    pub(crate) fn first_internet(
        &mut self,
        owner: Binding,
        source: &Source,
        work: &mut Work,
        token: &str,
    ) -> Option<String> {
        if owner.slot != Slot::One || owner.generation == 0 || !initial(self.sample?) {
            return None;
        }
        self.read_primary_template(owner, source, work, None, |template, apn| {
            if template.revision != 0 || !template.control.network_default() {
                return None;
            }
            offer(token, template.run_ns, apn)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const READY: &str = "first 10/3/2/5/6/8\n";

    #[cfg(feature = "service")]
    #[test]
    fn a_hold_is_only_given_up_for_a_settled_reason() {
        let good = files::Snapshot {
            selected: Some(Slot::One),
            explicit: Some(Slot::One),
            radio_on: true,
            mobile_enabled: true,
            ..Default::default()
        };
        assert!(!unwanted(good));
        for i in 0..4 {
            let mut v = good;
            match i {
                0 => (v.selected, v.explicit) = (Some(Slot::Two), Some(Slot::Two)),
                1 => v.explicit = None,
                2 => v.radio_on = false,
                _ => v.mobile_enabled = false,
            }
            assert!(unwanted(v), "{i}");
        }
        // The choice is not known yet.
        assert!(!unwanted(files::Snapshot {
            selected: None,
            explicit: None,
            ..good
        }));
        let apn = |kind, user: &str| (kind, "mobile.example".into(), user.into(), String::new());
        assert!(offerable(Some(&apn(6, ""))));
        assert!(!offerable(None));
        assert!(!offerable(Some(&apn(2, ""))));
        assert!(!offerable(Some(&apn(6, "u"))));
    }

    #[test]
    fn resume_requires_exact_close_and_owner() {
        let apn = files::Apn::new(6, "mobile.example", "", "").unwrap();
        let valid = "resume 10/3/2/5/6/8@4/2\n";
        assert_eq!(
            resume_offer(valid, 10, 2, &apn),
            Some((4, "0 ipv4v6 mobile.example 10/3/2/5/6/8@4/2".into()))
        );
        assert!(resume_offer(valid, 11, 2, &apn).is_none());
        assert!(resume_offer(valid, 10, 1, &apn).is_none());
        assert!(resume_offer(READY, 10, 2, &apn).is_none());
        assert!(offer(valid, 10, &apn).is_none());
        for bad in [
            "0/2",
            "04/2",
            "4/02",
            "4/+2",
            "+4/2",
            "4/2\n",
            "4/2/3",
            "4/2@4/2",
            "4294967295/2",
            "4294967296/2",
            "4",
            "/2",
            "",
            "4/2\0",
        ] {
            assert!(resume_offer(&format!("resume 10/3/2/5/6/8@{bad}\n"), 10, 2, &apn).is_none());
        }
        for bad in [
            "10/0/2/5/6/8",
            "10/3/2/5/9/8",
            "10/3/2/5/6/8/1",
            "10/3/2/5/6",
        ] {
            assert!(resume_offer(&format!("resume {bad}@4/2\n"), 10, 2, &apn).is_none());
        }
        for (kind, user) in [(2, ""), (5, ""), (6, "u")] {
            if let Ok(other) = files::Apn::new(kind, "mobile.example", user, "") {
                assert!(resume_offer(valid, 10, 2, &other).is_none());
            }
        }
        assert!(resume_offer("resume 10/3/2/5/6/8@1/0\n", 10, 0, &apn).is_some());
        assert!(ticket("resume 10/3/2/5/6/8@1/4294967295\n", u32::MAX).is_none());
    }

    #[test]
    fn resume_requires_idle_explicit_primary_with_no_current_bearer() {
        let v = files::Snapshot {
            selected: Some(Slot::One),
            explicit: Some(Slot::One),
            radio_on: true,
            mobile_enabled: true,
            status: files::Status {
                pdn: Some(0),
                ..Default::default()
            },
            lane: Some(files::Lane {
                slot: Slot::One,
                phase: 0,
                want: 0,
                step: 0,
                fail: 0,
                switches: 2,
            }),
            ..Default::default()
        };
        assert_eq!(resume_lane(v), Some(2));
        assert!(!initial(v));
        for n in 0..16 {
            let mut s = v;
            match n {
                0 => s.selected = Some(Slot::Two),
                1 => s.explicit = None,
                2 => s.mobile_enabled = false,
                3 => s.radio_on = false,
                4 => s.lane = None,
                5 => s.lane.as_mut().unwrap().slot = Slot::Two,
                6 => s.lane.as_mut().unwrap().phase = 5,
                7 => s.lane.as_mut().unwrap().want = 2,
                8 => s.lane.as_mut().unwrap().step = 1,
                9 => s.lane.as_mut().unwrap().fail = 1,
                10 => s.lane.as_mut().unwrap().switches = u32::MAX.into(),
                11 => s.lane.as_mut().unwrap().switches = u64::MAX,
                12 => s.status.pdn = None,
                13 => s.status.pdn = Some(5),
                14 => s.owner = Some(Slot::One),
                _ => s.session = files::Session::parse("test 2001:db8::1").ok(),
            }
            assert_eq!(resume_lane(s), None, "case {n}");
        }
    }

    #[test]
    fn first_hint_describes_only_the_fresh_connected_configuration() {
        let owner = Binding {
            slot: Slot::One,
            generation: 3,
        };
        let run = 10_000_000;
        for (alias, dns, missing) in [
            ("test 2001:db8::1", "", true),
            ("test 2001:db8::1", "2001:db8::53\n", false),
            ("test 2001:db8::1 v4=192.0.2.1 dns4=192.0.2.53", "", false),
            ("test :: v4=192.0.2.1", "", false),
        ] {
            let session = files::Session::parse(alias).unwrap();
            let dns64 = files::Dns64::parse(dns.as_bytes());
            let mut s = files::Snapshot {
                selected: Some(Slot::One),
                explicit: Some(Slot::One),
                owner: Some(Slot::One),
                lane: Some(files::Lane {
                    slot: Slot::One,
                    phase: 5,
                    want: 0,
                    step: 0,
                    fail: 0,
                    switches: 0,
                }),
                radio_on: true,
                mobile_enabled: true,
                status: files::Status {
                    stamps_ms: [Some(10); 5],
                    pdn: Some(5),
                    faults: [Some(0); 4],
                    registered: Some(12),
                    state: Some(2),
                },
                session: Some(session),
                dns64,
                now_ns: 24_000_000_000,
                ..Default::default()
            };
            let mut view = a22x_data_service::mm::View {
                binding: owner,
                visible: true,
                state: 11,
                max_bearers: 1,
                max_active_bearers: 1,
                supported_ip_families: 7,
                sim_identifier: "",
                config: bearer::bearer_config(session, dns64, session.family().unwrap()).unwrap(),
            };
            let note = configured_hint(owner, run, s.now_ns, s, view).unwrap();
            assert_eq!(note.contains("IPv6-only bearer has no MM DNS"), missing);
            assert!(note.contains("reachability unknown"));
            for defect in 0..15 {
                let (mut owner, mut t, mut v) = (owner, s, view);
                match defect {
                    0 => owner.generation += 1,
                    1 => t.now_ns -= super::super::SAMPLE,
                    2 => t.explicit = None,
                    3 => t.lane.as_mut().unwrap().switches = 1,
                    4 => t.mobile_enabled = false,
                    5 => t.status.stamps_ms[0] = Some(9),
                    6 => t.status.faults[1] = Some(1),
                    7 => t.status.pdn = Some(4),
                    8 => t.session = None,
                    9 => v.visible = false,
                    10 => v.state = 8,
                    11 => v.config = Default::default(),
                    12 => t.owner = Some(Slot::Two),
                    13 => t.status.registered = Some(4),
                    _ => t.radio_on = false,
                }
                assert_eq!(
                    configured_hint(owner, run, s.now_ns, t, v),
                    None,
                    "defect {defect}"
                );
            }
            if missing {
                s.dns64 = files::Dns64::parse(b"2001:db8::53\n");
                assert!(configured_hint(owner, run, s.now_ns, s, view).is_none());
                view.config =
                    bearer::bearer_config(session, s.dns64, session.family().unwrap()).unwrap();
                assert!(!configured_hint(owner, run, s.now_ns, s, view)
                    .unwrap()
                    .contains("no MM DNS"));
            }
        }
    }

    #[test]
    fn only_a_current_pair_and_a_named_dual_stack_internet_profile_can_prime() {
        let apn = files::Apn::new(6, "mobile.example", "", "").unwrap();
        assert_eq!(
            offer(READY, 10, &apn).as_deref(),
            Some("0 ipv4v6 mobile.example 10/3/2/5/6/8")
        );
        assert!(offer(READY, 11, &apn).is_none());
        for raw in [
            "waiting\n",
            "closed\n",
            "first 10/3/2/5/6/8",
            "first 10/3/2/5/6/8/1\n",
            "first 10/03/2/5/6/8\n",
            "first 10/3/2/5/6/0\n",
            "first 10/3/6/5/6/8\n",
            "first 10/3/2/5/9/8\n",
            "first 10/3/2/5/6/+8\n",
            "first 10/3/2/5/6/8\n\n",
            "first 10/4294967295/2/5/6/8\n",
            "first 10/3/2/5/6/18446744073709551615\n",
        ] {
            assert!(offer(raw, 10, &apn).is_none());
        }
        for (kind, name, user, pass) in [
            (2, "mobile.example", "", ""),
            (5, "mobile.example", "", ""),
            (6, "mobile.example", "u", ""),
            (6, "mobile.example", "", "p"),
            (6, "-net", "", ""),
            (6, "mobile..example", "", ""),
        ] {
            if let Ok(other) = files::Apn::new(kind, name, user, pass) {
                assert!(offer(READY, 10, &other).is_none());
            }
        }
    }

    #[test]
    fn no_reopen_or_switch_from_a_startup_hint() {
        let mut v = files::Snapshot {
            selected: Some(Slot::One),
            explicit: Some(Slot::One),
            radio_on: true,
            mobile_enabled: true,
            lane: Some(files::Lane {
                slot: Slot::One,
                phase: 0,
                want: 0,
                step: 0,
                fail: 0,
                switches: 0,
            }),
            ..Default::default()
        };
        assert!(initial(v));
        for n in 0..11 {
            let mut s = v;
            match n {
                0 => s.selected = Some(Slot::Two),
                1 => s.explicit = None,
                2 => s.mobile_enabled = false,
                3 => s.radio_on = false,
                4 => s.lane = None,
                5 => s.lane.as_mut().unwrap().slot = Slot::Two,
                6 => s.lane.as_mut().unwrap().phase = 1,
                7 => s.lane.as_mut().unwrap().want = 2,
                8 => s.lane.as_mut().unwrap().step = 1,
                9 => s.lane.as_mut().unwrap().fail = 1,
                _ => s.lane.as_mut().unwrap().switches = 1,
            }
            assert!(!initial(s));
        }
        v.lane.as_mut().unwrap().phase = 5;
        assert!(!initial(v));
    }
}
