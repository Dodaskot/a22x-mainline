//! No bus or device. Reuse typed fixtures already in the locked tree.
use super::*;
#[allow(dead_code)]
#[path = "../../../profile-primary/tests/common/mod.rs"]
mod policy;
#[path = "../../../mm-sim-state/tests/support/mod.rs"]
mod synthetic;
use synthetic::{clocks, Port, NOW, RUN, SECOND};

const B: Binding = Binding {
    slot: Slot::One,
    generation: 7,
};
const OTHER: Binding = Binding {
    slot: Slot::Two,
    generation: 5,
};
const KEY: Key = Key {
    owner: B,
    run_ns: RUN,
    card_event: 3,
};

fn new() -> (Primary, profile::Service, Port) {
    let mut p = Primary::default();
    p.bind(B, RUN, 3).unwrap();
    let mut service = profile::Service::new(true);
    let _ = service.bind(OTHER).unwrap();
    (p, service, Port::new(Slot::One))
}

fn view(s: &profile::Service) -> Sample<'_> {
    Sample {
        key: KEY,
        epoch: synthetic::EPOCH,
        radio: synthetic::ready(Slot::One).radio,
        exposed: true,
        idle: policy::active().idle,
        legacy: Some(primary::Legacy::parse(policy::STATE.as_bytes()).unwrap()),
        session: false,
        inputs: policy::POLICY,
        control: None,
        secondary: s,
    }
}
fn secondary() -> Snapshot {
    let current=profile::Observation::parse(b"version=2 run_ns=1000000 channel=195 boundary=2 card_event=3 cs_event=4 ps_event=5 epoch=1 events=5 status=READY cs=2 ps=2 cs_act=3 ps_act=3\n").unwrap();
    Snapshot {
        current,
        evidence: profile::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            query_idle: true,
            objects: true,
            idle: true,
            primary_query_done: true,
            wake_offset_ns: Some(SECOND as i64),
            quiet_since_monotonic_ns: Some(RUN),
            port_ready: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            registration_count: Some(1),
            lost: Some(0),
            crosscheck: Some(current),
            mms_idle: true,
            legacy: profile::Legacy {
                flags: Some(0),
                d_run: Some(RUN),
                e_run: Some(RUN),
                no_apn_override: true,
                data_enabled: true,
                ims_unregistered: true,
                no_initial_pending: true,
                allowed_modes: 0,
                attach_exists: Some(false),
                device_present: true,
            },
        },
    }
}

fn flags(values: &[bool]) -> String {
    values.iter().map(|b| if *b { '1' } else { '0' }).collect()
}
fn emit(group: &str, key: &str, trace: Vec<String>, details: Vec<String>) {
    println!(
        "R25\t{group}\t{key}\t{}\t{}",
        trace.join("|"),
        details.join("|")
    );
}

#[test]
fn verify_presence() {
    for mode in ["2", "6", "14", "30", "None", "invalid", "refused"] {
        let saved = if mode == "refused" {
            Some(14)
        } else {
            mode.parse::<u32>().ok()
        };
        for sequence in 0..32usize {
            let mut reader = sim::State::default();
            let mut present = false;
            let (mut trace, mut details) = (vec![], vec![]);
            for i in 0..5 {
                let on = sequence & (1 << i) != 0;
                let update = reader.set_present(on, saved).unwrap();
                present = update.transition.unwrap_or(present);
                assert_eq!(present, on);
                let restore = update
                    .restore_modes
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "-".into());
                let state = flags(&[
                    present,
                    update.transition.is_some(),
                    update.clear_data,
                    update.stop_services,
                ]);
                let calls = [
                    sim::CallAtWithdrawal::Volte {
                        hangup_pending: false,
                    },
                    sim::CallAtWithdrawal::Ended,
                ];
                let objects = sim::PresenceResources {
                    sim_linked: true,
                    sim_registered: update.stop_services,
                    modem_interfaces: 1,
                    registrations: 2,
                    secondary_data: true,
                    outbox: true,
                    multi_active_or_draining: true,
                    authority: true,
                    calls: &calls,
                };
                let mut actions = vec![];
                let (updates, result) = update.apply(objects, |effect| {
                    actions.push(effect_name(effect));
                    if matches!(effect, sim::PresenceEffect::RestoreModes(_)) && mode == "refused" {
                        Err(Error::Rejected)
                    } else {
                        Ok(())
                    }
                });
                result.unwrap();
                let events = actions.join(",");
                trace.push(format!("{state}:{restore}:{events}"));
                details.push(format!(
                    "state={state},restore={restore},withdrawals={},events={events},result=ok",
                    updates.len()
                ));
            }
            emit("presence", &format!("{mode}.{sequence}"), trace, details);
        }
    }
}

#[test]
fn verify_tray() {
    const LABELS: [&str; 20] = [
        "ABSENT",
        "CARD_BLOCKED",
        "CARD_ERROR",
        "CARD_NOT_PRESENT",
        "INIT_COMPLETE",
        "INSIDE_PF_ERROR",
        "LOCKED",
        "LOCK_FD",
        "LOCK_PC",
        "LOCK_PN",
        "LOCK_PP",
        "LOCK_PU",
        "LOCK_SC",
        "NO_REPORT",
        "PB_INIT_COMPLETE",
        "PIN_REQUIRED",
        "PUK_REQUIRED",
        "READY",
        "SIM_LOCK_REQUIRED",
        "UNKNOWN",
    ];
    for a in LABELS {
        for b in LABELS {
            let mut s = sim::State::default();
            let _ = synthetic::start(&mut s, Slot::One);
            let mut event = 3;
            let (mut trace, mut details) = (vec![], vec![]);
            for (i, label) in [a, b].into_iter().enumerate() {
                let status = sim::primary_status(label);
                let prior = s.line(Slot::One).unwrap();
                event += u32::from(prior.status != status);
                let input = synthetic::input(sim::Witness::Primary(event), status);
                let u = s
                    .sync_primary_sim(synthetic::EPOCH, NOW + (i as u64) * SECOND, input)
                    .unwrap();
                let mut changes = u.changes;
                let mut actions = vec![];
                if u.cleanup.forget_network {
                    actions.push("forget");
                }
                if u.cleanup.withdraw_internet {
                    actions.push("withdraw");
                }
                if let Some(owner) = u.export_sim {
                    actions.push("export");
                    changes.extend(s.confirm_export(owner, true).unwrap().changes);
                }
                let linked = s.line(Slot::One).unwrap().sim_exposed;
                let mut active = false;
                let mut link = false;
                for change in changes {
                    match change {
                        sim::Change::Active(v) => {
                            assert_eq!(v, linked);
                            assert!(!link);
                            active = true;
                            actions.push("active");
                        }
                        sim::Change::Link(v) => {
                            assert_eq!(v, linked);
                            assert!(active);
                            link = true;
                            actions.push("link");
                        }
                        sim::Change::Identity(_) => actions.push("identity"),
                        _ => {}
                    }
                }
                if u.unexport_sim.is_some() {
                    assert!(link && !linked);
                    actions.push("unexport")
                }
                trace.push(format!(
                    "{}:{}",
                    flags(&[
                        u.inserted,
                        linked,
                        u.cleanup.forget_network,
                        u.cleanup.withdraw_internet,
                        u.export_sim.is_some(),
                        u.unexport_sim.is_some(),
                        active,
                        link
                    ]),
                    s.removed_ms().unwrap_or(0)
                ));
                details.push(format!("actions={},inserted={},exposed={},reset_services={},withdraw_generation={},removed={:?},result=ok",
                    actions.join(","),u.inserted,linked,u.cleanup.reset_centre_ussi_volte,u.need_withdraw.is_some(),s.removed_ms()));
            }
            // The same combined observation can be checked against the
            // standalone method and the caller that also forgets the route.
            emit(
                "tray_owner",
                &format!("{a}.{b}"),
                trace.clone(),
                details.clone(),
            );
            emit("tray", &format!("{a}.{b}"), trace, details);
        }
    }
    let mut s = sim::State::default();
    let _ = synthetic::start(&mut s, Slot::One);
    let (mut trace, mut details) = (vec![], vec![]);
    for (event, status, success) in [
        (4, sim::Status::Absent, true),
        (5, sim::Status::Ready, false),
        (5, sim::Status::Ready, true),
    ] {
        let u = s
            .sync_primary_sim(
                synthetic::EPOCH,
                NOW,
                synthetic::input(sim::Witness::Primary(event), status),
            )
            .unwrap();
        let mut sent = false;
        if let Some(ticket) = u.export_ticket {
            let _ = s
                .publish_sim(ticket, sim::Publication::Vacant(Slot::One), || {
                    sent = true;
                    if success {
                        Outcome::Confirmed
                    } else {
                        Outcome::Rejected
                    }
                })
                .unwrap();
        }
        assert_eq!(sent, u.export_sim.is_some());
        let linked = s.line(Slot::One).unwrap().sim_exposed;
        trace.push(flags(&[u.inserted, linked, u.export_sim.is_some()]));
        details.push(format!(
            "inserted={},exposed={},export_requested={},event={event},result=ok",
            u.inserted,
            linked,
            u.export_sim.is_some()
        ));
    }
    emit("reexport", "same_witness", trace, details);
}

fn identity_view<'a>(s: &'a profile::Service, mode: &str, step: usize) -> Sample<'a> {
    let mut v = view(s);
    v.exposed = mode != "hidden";
    v.idle.no_ussd = !(mode == "busy" || mode == "drain_busy" && step != 0);
    v.idle.owns_bus_name = mode != "owner_lost";
    v.idle.radio_on = mode != "off";
    v.idle.mms_idle = mode != "service_busy";
    if mode == "unregistered" {
        v.radio.packet = 1;
    }
    v
}

#[test]
fn verify_identity() {
    for mode in [
        "normal",
        "wait",
        "drain_busy",
        "busy",
        "unregistered",
        "off",
        "owner_lost",
        "service_busy",
        "hidden",
        "stale",
        "gap",
        "other",
        "empty",
        "wrong_card",
        "unavailable",
        "rejected",
        "timeout",
        "retry_boundary",
        "withdraw",
        "read_error",
    ] {
        let (mut p, s, mut port) = new();
        let mut times = vec![NOW];
        if !matches!(
            mode,
            "busy"
                | "unregistered"
                | "off"
                | "owner_lost"
                | "service_busy"
                | "hidden"
                | "unavailable"
                | "rejected"
        ) {
            times.push(
                NOW + match mode {
                    "retry_boundary" => 30 * SECOND,
                    "timeout" => 4_500_000_000,
                    _ => SECOND,
                },
            );
        }
        if matches!(
            mode,
            "normal" | "wait" | "drain_busy" | "withdraw" | "read_error"
        ) {
            times.push(NOW + 2 * SECOND);
        }
        let (mut trace, mut details) = (vec![], vec![]);
        for (i, t) in times.into_iter().enumerate() {
            port.t = t;
            port.answer = (i > 0
                && !(i == 1 && matches!(mode, "wait" | "timeout" | "retry_boundary")))
            .then_some(Slot::One);
            port.gap = i > 0 && mode == "gap";
            port.current = i == 0 || mode != "stale";
            port.wrong_card = i > 0 && mode == "wrong_card";
            port.unavailable = mode == "unavailable" || i > 0 && mode == "empty";
            if mode == "other" {
                port.channel = Slot::Two;
            }
            let mut actions = vec![];
            let mut events = vec![];
            if i == 2 && matches!(mode, "withdraw" | "read_error") {
                p.interrupt(B).unwrap();
                events.push("interrupt".to_owned());
            } else {
                for _ in 0..2 {
                    let result = p.plan(identity_view(&s, mode, i), clocks(t));
                    let ticket = match result {
                        Err(e) => {
                            events.push(format!("plan={e:?}"));
                            break;
                        }
                        Ok(None) => {
                            events.push("idle".to_owned());
                            break;
                        }
                        Ok(Some(ticket)) => ticket,
                    };
                    assert_eq!(ticket.owner(), B);
                    let Step::Home(inner) = ticket.step else {
                        panic!()
                    };
                    let inspect = inner.effect() == sim::Effect::Inspect;
                    if inspect {
                        actions.push("inspect");
                    }
                    if inner.effect() == sim::Effect::Drain {
                        actions.push("drain");
                    }
                    let result = p.finish(
                        ticket,
                        clocks(t),
                        identity_view(&s, mode, i),
                        &mut port,
                        |effect| {
                            assert!(matches!(effect, Effect::Output(Output::HomeBegin(_))));
                            actions.push("begin");
                            if mode == "rejected" {
                                Outcome::Rejected
                            } else {
                                Outcome::Confirmed
                            }
                        },
                    );
                    events.push(format!("{:?}={result:?}", inner.effect()));
                    if !inspect || result.is_err() {
                        break;
                    }
                }
            }
            let v = p.reader.line(Slot::One);
            let received = v.is_some_and(|v| v.identity.received);
            let home = v.and_then(|v| v.identity.home);
            let home = home.as_ref().map_or("-", |h| h.as_str());
            trace.push(format!(
                "{}:{}:{home}",
                actions.join(","),
                flags(&[p.reading(), received, p.uncertain()])
            ));
            details.push(format!("at={t},events={},reading={},received={received},home={home},uncertain={},apn={},primary_query_done={}",
                events.join(","),p.reading(),p.uncertain(),p.apn(B).is_some(),p.project(secondary()).evidence.primary_query_done));
        }
        emit("identity", mode, trace, details);
    }
}

#[test]
fn verify_lifecycle() {
    for label in ["CARD_NOT_PRESENT", "CARD_ERROR", "ABSENT"] {
        for off in [false, true] {
            for fail in [false, true] {
                let mut s = sim::State::default();
                let first = synthetic::start(&mut s, Slot::One);
                let mut src = Port::new(Slot::One);
                let _ = synthetic::begin(&mut s, first, &mut src);
                src.t += 100_000_000;
                src.answer = Some(Slot::One);
                let drain = synthetic::next(&mut s, first, src.t).unwrap();
                let resolved = src
                    .step(&mut s, first, drain, sim::Delivery::NotAttempted, true)
                    .unwrap();
                assert!(resolved.new.unwrap().identity.received);
                let (mut trace, mut details) = (vec![], vec![]);
                for (i, (event, name)) in [(4, label), (4, label), (5, "PIN_REQUIRED")]
                    .into_iter()
                    .enumerate()
                {
                    let now = NOW + (i as u64 + 1) * SECOND;
                    let update = s
                        .sync_primary_sim(
                            synthetic::EPOCH,
                            now,
                            synthetic::input(
                                sim::Witness::Primary(event),
                                sim::primary_status(name),
                            ),
                        )
                        .unwrap();
                    if let Some(ticket) = update.export_ticket {
                        let _ = s
                            .publish_sim(ticket, sim::Publication::Vacant(Slot::One), || {
                                Outcome::Confirmed
                            })
                            .unwrap();
                    }
                    let v = s.line(Slot::One).unwrap();
                    let reset = s.reselect(v.owner, off, now).unwrap();
                    if let Some(ticket) = reset {
                        assert_eq!(
                            s.authorize(ticket, synthetic::guard(v)).unwrap(),
                            sim::Effect::RadioReselect
                        );
                        s.complete(
                            ticket,
                            if fail {
                                Outcome::Rejected
                            } else {
                                Outcome::Confirmed
                            },
                            now,
                        )
                        .unwrap();
                    }
                    let cleanup = update.cleanup;
                    let delay = s.deadline_ns();
                    assert!(cleanup.clear_initial && cleanup.clear_profile_and_alerts == (i == 0));
                    assert_eq!(cleanup.cb_after_boottime_ns, (i == 0).then_some(now));
                    assert!(!v.identity.received && v.identity.home.is_none());
                    trace.push(flags(&[
                        cleanup.forget_network,
                        cleanup.withdraw_internet,
                        cleanup.reset_centre_ussi_volte,
                        reset.is_some(),
                        delay == Some(now + 3 * SECOND),
                        v.identity.received,
                        v.identity.home.is_some(),
                    ]));
                    details.push(format!("state={name},forget={},withdraw={},reset={},inserted={},reselect={},deadline={delay:?},cb_after={:?},initial={},clear_alerts={},generation={}",
                        cleanup.forget_network,cleanup.withdraw_internet,cleanup.reset_centre_ussi_volte,update.inserted,reset.is_some(),cleanup.cb_after_boottime_ns,cleanup.clear_initial,cleanup.clear_profile_and_alerts,v.owner.generation));
                }
                emit(
                    "lifecycle",
                    &format!("{label}.{}.{}", u8::from(off), u8::from(fail)),
                    trace,
                    details,
                );
            }
        }
    }
}

fn local_clock(t: u64, delta: u64) -> Clocks {
    Clocks {
        monotonic_ns: t,
        boottime_ns: t + delta,
    }
}

fn passive_sample(run: u64, epoch: u64, status: &str) -> Snapshot {
    let raw=format!("version=2 run_ns={run} channel=195 boundary={epoch} card_event={epoch} cs_event=0 ps_event=0 epoch={epoch} events={epoch} status={status} cs=-1 ps=-1 cs_act=-1 ps_act=-1\n");
    let current = profile::Observation::parse(raw.as_bytes()).unwrap();
    Snapshot {
        current,
        evidence: profile::Evidence {
            current_line: true,
            no_flight: true,
            same_bus_owned: true,
            awake: true,
            objects: true,
            idle: true,
            port_ready: true,
            query_idle: true,
            observed_generation: Some(1),
            line_generation: Some(1),
            crosscheck: Some(current),
            ..Default::default()
        },
    }
}

fn automatic(group: &str, key: &str, t: u64, delta: u64, mask: u8, mode: &str) {
    use primary::secondary::{Initial, Poll};
    let mut p = Primary::default();
    let mut s = profile::Service::new(true);
    let _ = s.bind(OTHER).unwrap();
    let mut sample = passive_sample(
        SECOND,
        1,
        if mode.starts_with("unlock") {
            "PIN_REQUIRED"
        } else {
            "READY"
        },
    );
    let seed = p
        .advance_secondary(&mut s, OTHER, local_clock(SECOND, 0), sample)
        .unwrap();
    assert_eq!(seed.plan.poll, Poll::Wait);
    assert_eq!(p.secondary_deadline_ns(), Some(3 * SECOND));
    let mut actions = vec![];
    if group == "sequence" {
        let first = p
            .secondary
            .advance(
                &mut s,
                OTHER,
                local_clock(3 * SECOND, 0),
                sample,
                |poll, mut line| {
                    assert_eq!(poll, Poll::Passive);
                    line.last = Some(sample.current);
                    line.spent = mode.starts_with("unlock");
                    line.contact = mode == "contact";
                    Some((line, sample))
                },
            )
            .unwrap();
        assert!(first.plan.create.is_some() && p.secondary_line().is_some());
        if matches!(mode, "unlock" | "unlock_stale" | "replacement") {
            sample = passive_sample(SECOND, 2, "READY");
        }
        if mode == "regress" {
            sample = passive_sample(SECOND - 1, 1, "READY");
        }
    }
    let owner = if mode == "unlock" {
        // The local callback survives only one edge. The old profile may not.
        let b = Binding {
            generation: OTHER.generation + 1,
            ..OTHER
        };
        let _ = s.bind(b).unwrap();
        b
    } else {
        OTHER
    };
    let prior = p.secondary_line();
    let e = &mut sample.evidence;
    e.idle = mask & 1 == 0 && mode != "contact";
    e.port_ready = mask & 2 == 0;
    e.objects = mask & 4 == 0;
    e.no_flight = mask & 8 == 0;
    e.awake = mask & 16 == 0;
    e.same_bus_owned = !matches!(mode, "owner" | "no_bus" | "wrong_bus");
    e.current_line = mode != "line_bus";
    if mode == "gen" {
        e.observed_generation = None;
    }
    if mode == "missing" {
        e.crosscheck = None;
    }
    let mut now = local_clock(t, delta);
    if mode.starts_with("defer") {
        let scheduled = p.secondary.deferred(&mut s, OTHER, now).unwrap();
        assert_eq!(scheduled.plan.poll, Poll::Wait);
        assert_eq!(p.secondary_deadline_ns(), Some(t + 24_000_000));
        actions.push("defer");
        now = local_clock(t + 24_000_000, delta);
    }
    let out = match mode {
        "defer_twice" => p.secondary.deferred(&mut s, OTHER, now).unwrap(),
        "lost" | "objects" | "stale_after" | "dormant" | "dormant_old" => p
            .secondary
            .advance(&mut s, OTHER, now, sample, |poll, mut line| {
                assert_eq!(poll, Poll::Settings);
                let mut fresh = sample;
                line.last = Some(sample.current);
                match mode {
                    "lost" => line.last = None,
                    "objects" => fresh.evidence.objects = false,
                    "stale_after" => line.last = Some(passive_sample(SECOND, 2, "READY").current),
                    _ => {
                        let at = if mode == "dormant" {
                            now
                        } else {
                            local_clock(t - 8 * SECOND, 0)
                        };
                        line.dormant = Initial {
                            op: 1,
                            enabled: Some(0),
                            unfenced: true,
                            domains_current: true,
                            cs: Some((1, 255)),
                            ps: Some((1, 255)),
                            mode: Some(0),
                            open: true,
                            query_idle: true,
                        }
                        .dormant(sample.current, at);
                        assert!(line.dormant.is_some());
                    }
                }
                Some((line, fresh))
            })
            .unwrap(),
        _ => p.advance_secondary(&mut s, owner, now, sample).unwrap(),
    };
    let after = p.secondary_line();
    if out.plan.detach {
        actions.push("detach");
        if prior.is_some() && after.is_none() {
            actions.push("withdraw");
        }
    } else if out.plan.interrupt_registration {
        actions.push("interrupt");
    }
    if out.plan.create.is_some() {
        actions.push("create");
    }
    match out.plan.poll {
        Poll::Wait => {}
        Poll::Passive => actions.push("passive"),
        Poll::Settings => actions.push("settings"),
    }
    if out.after.detach {
        actions.push("detach");
        if after.is_none() {
            actions.push("withdraw");
        }
    }
    if out.after.assess_dormant {
        actions.push("assess");
    }
    if out.after.track.is_some() {
        actions.push("track");
    }
    assert!(out.profile.ticket == s.pending());
    let state = format!(
        "{}:{}:ok",
        actions.join(","),
        flags(&[
            after.is_some(),
            after.is_some_and(|l| l.closed),
            after.is_some_and(|l| l.dormant.is_some())
        ])
    );
    let quiet = out
        .after
        .track
        .and_then(|v| v.evidence.quiet_since_monotonic_ns);
    let wake = out.after.track.and_then(|v| v.evidence.wake_offset_ns);
    let detail=format!("actions={},deadline={:?},at={},detach_before={},detach_after={},preserve={},poll={:?},track={},quiet={quiet:?},wake={wake:?},spent={},service={},gate={:?}",
        actions.join(","),p.secondary_deadline_ns(),now.monotonic_ns,out.plan.detach,out.after.detach,out.plan.preserve_unlock,
        out.plan.poll,out.after.track.is_some(),after.is_some_and(|l|l.spent),s.binding().is_some(),s.gate());
    emit(group, key, vec![state], vec![detail]);
}

#[test]
fn verify_automatic() {
    for t in [3 * SECOND - 1, 3 * SECOND, 17 * SECOND - 1, 17 * SECOND] {
        for delta in [0, 99_999_999, 100_000_000] {
            for mask in 0..32 {
                automatic(
                    "advance",
                    &format!("{t}.{delta}.{mask}"),
                    t,
                    delta,
                    mask,
                    "matrix",
                );
            }
        }
    }
    for mode in [
        "ready",
        "owner",
        "no_bus",
        "wrong_bus",
        "missing",
        "gen",
        "objects",
        "lost",
        "stale_after",
        "contact",
        "line_bus",
        "unlock",
        "unlock_stale",
        "replacement",
        "regress",
        "receivers",
        "defer",
        "defer_twice",
        "dormant",
        "dormant_old",
    ] {
        automatic("sequence", mode, 17 * SECOND, 0, 0, mode);
    }
}

fn effect_name(effect: sim::PresenceEffect) -> String {
    use sim::PresenceEffect::*;
    match effect {
        ResetMms => "mms",
        ForgetNetwork => "forget",
        WithdrawInternet => "withdraw",
        WithdrawSecondary => "secondary",
        ClearAlias => "alias",
        RestoreModes(mask) => return format!("mode:{mask}"),
        ExportSim => "export:s:i.Sim",
        ExportBearer => "export:b:i.Bearer",
        ExportModem(0) => "export:m:m",
        SetVisible(true) => "up",
        SetVisible(false) => "down",
        InterfacesAdded => "InterfacesAdded",
        AbortOutbox => "outbox:Aborted",
        ClearCircuitState => "clear-cs",
        DropMulti => "drop",
        FinishMulti => "multi-finish",
        ClearVolte(0) => "clear-volte",
        HangupVolte(0) => "hangup",
        Terminate { index, reason } => {
            return format!("terminate:{}:7:{reason}", ["live", "done", "other"][index])
        }
        RefreshAudio => "audio",
        WithdrawAuthority(slot) => return format!("authority:{}", slot as usize),
        InterfacesRemoved => "InterfacesRemoved",
        UnexportSim => "unexport:s:i.Sim",
        Unregister(0) => "unexport:b:i.Bearer",
        Unregister(1) => "unexport:m:m",
        other => panic!("unexpected object {other:?}"),
    }
    .into()
}

#[test]
fn verify_presence_edges() {
    use sim::{CallAtWithdrawal as Call, PresenceResources};
    for mask in 0..256 {
        let mut s = sim::State::default();
        let _ = s.set_present(true, None).unwrap();
        let calls = [
            if mask & 64 == 0 {
                Call::Active
            } else {
                Call::Volte {
                    hangup_pending: mask & 128 != 0,
                }
            },
            Call::Ended,
            Call::Active,
        ];
        let resources = PresenceResources {
            sim_linked: true,
            sim_registered: mask & 4 != 0,
            modem_interfaces: 1,
            registrations: 2,
            secondary_data: mask & 1 != 0,
            outbox: mask & 8 != 0,
            multi_active_or_draining: mask & 48 != 0,
            authority: mask & 2 != 0,
            calls: &calls,
        };
        let mut log = vec![];
        let (_, result) = s.set_present(false, None).unwrap().apply(resources, |e| {
            log.push(effect_name(e));
            Ok(())
        });
        result.unwrap();
        let actions = log.join(",");
        emit(
            "presence_down",
            &mask.to_string(),
            vec![format!("{actions}:ok")],
            vec![format!("actions={actions},result=ok")],
        );
    }
    for linked in [false, true] {
        for fault in ["None", "s", "b", "m"] {
            let mut s = sim::State::default();
            let resources = PresenceResources {
                sim_linked: linked,
                modem_interfaces: 1,
                ..Default::default()
            };
            let mut log = vec![];
            let (_, result) = s
                .set_present(true, Some(30))
                .unwrap()
                .apply(resources, |e| {
                    let name = effect_name(e);
                    let refused = name.split(':').nth(1) == Some(fault);
                    log.push(name);
                    if refused {
                        Err(Error::Rejected)
                    } else {
                        Ok(())
                    }
                });
            assert_eq!(log.iter().any(|e| e == "up"), result.is_ok());
            let actions = log.join(",");
            let status = if result.is_ok() { "ok" } else { "failed" };
            emit(
                "presence_up",
                &format!("{}.{fault}", u8::from(linked)),
                vec![format!("{actions}:{status}")],
                vec![format!("actions={actions},result={result:?}")],
            );
        }
    }
}
