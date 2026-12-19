// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_provider_native::*;
mod cases;
use cases::*;
use std::collections::VecDeque;
use std::time::Duration;
fn trace(group: &str, key: &str, v: impl std::fmt::Display) {
    println!("PROVIDER\t{group}\t{key}\t{v}")
}
fn report<T>(r: Result<T>) -> String {
    r.map_or_else(|e| e.reason().to_owned(), |_| "ok".into())
}

#[derive(Default)]
struct FakeUnits {
    replies: VecDeque<Output>,
    calls: Vec<(Vec<String>, Duration)>,
}
impl FakeUnits {
    fn push(&mut self, fields: &[&str], values: &[impl AsRef<str>]) {
        let text = fields
            .iter()
            .zip(values)
            .map(|(k, v)| format!("{k}={}\n", v.as_ref()))
            .collect::<String>();
        self.replies.push_back(Output {
            success: true,
            stdout: text.into_bytes(),
        });
    }
    fn single(text: &[u8], success: bool) -> Self {
        Self {
            replies: VecDeque::from([Output {
                stdout: text.into(),
                success,
            }]),
            calls: Vec::new(),
        }
    }
}
impl Units for FakeUnits {
    fn run(&mut self, q: Show<'_>) -> Result<Output> {
        let argv = q.argv();
        assert_eq!(&argv[..3], ["/usr/bin/systemctl", "show", "--no-pager"]);
        assert_eq!(&argv[3 + q.fields().len()..], q.names());
        self.calls.push((argv, q.timeout()));
        self.replies.pop_front().ok_or("unavailable".into())
    }
}
fn receipt(p: Provider, primary: bool, alias: bool, activation: bool) -> StockFiles {
    StockFiles {
        activation: activation.then_some(ALIAS),
        primary: mask(p.unit(), primary),
        alias: (p == Provider::Mm).then(|| Alias::Mask(mask(ALIAS, alias))),
    }
}
#[test]
fn providers() {
    for p in [Provider::Mm, Provider::Ofono] {
        for load in ["not-found", "masked", "loaded"] {
            for state in ["active", "inactive", "activating", "failed"] {
                for bits in 0..8 {
                    let result =
                        check_provider(p, load, state, bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
                    let reason = match (bits & 1, state, load, bits & 6) {
                        (1, _, _, _) => "occupied",
                        (_, "inactive", "masked" | "not-found", 0 | 4)
                        | (_, "inactive", "masked", 6) => "",
                        (_, "inactive", "masked" | "not-found", _) => "activatable",
                        _ => "competing",
                    };
                    assert_eq!(
                        result.as_ref().err().map(|e| e.reason().to_string()),
                        (!reason.is_empty()).then(|| format!("{reason}-{}", p.name()))
                    );
                    trace(
                        "provider",
                        &format!("{}-{load}-{state}-{bits}", p.name()),
                        report(result),
                    );
                }
            }
        }
    }
}
#[test]
fn records() {
    for (k, text, ok) in INPUTS {
        let mut u = FakeUnits::single(text.as_bytes(), ok);
        let r = unit_records(&mut u, &["first", "second"], &["Id", "DropInPaths"]);
        let result = match r {
            Ok(rows) => rows
                .iter()
                .flatten()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("|"),
            Err(e) => e.to_string(),
        };
        assert_eq!(
            result,
            match k {
                "order" | "linebreak" => "one||two|/file",
                "reversed" => "one|/p=q|two|/file",
                "same" => "one||one|",
                "spaces" => "one|  |two| ",
                "duplicate" | "invalid" | "missing" | "keyless" => "incomplete-unit",
                "merged" | "third" | "empty" | "nonzero" => "unknown-unit-first",
                _ => unreachable!(),
            }
        );
        trace("records", k, result);
        assert_eq!(
            u.calls[0].0[3..],
            ["--property=Id", "--property=DropInPaths", "first", "second"]
        );
        assert_eq!(u.calls[0].1, Duration::from_secs(7));
    }
    for (n, timeout) in [(1, 5), (2, 7), (12, 27), (13, 29), (14, 30), (20, 30)] {
        let mut u = FakeUnits::single(vec!["Id=x"; n].join("\n\n").as_bytes(), true);
        let r = unit_records(&mut u, &vec!["x"; n], &["Id"]).unwrap();
        assert_eq!(r.len(), n);
        assert_eq!(u.calls[0].1.as_secs(), timeout);
        trace("budget", &n.to_string(), u.calls[0].1.as_secs());
    }
    let mut u = FakeUnits::single(&[255], true);
    assert_eq!(
        unit_fields(&mut u, "first", &["Id"]).unwrap_err().reason(),
        "unavailable"
    );
    assert!(unit_fields(&mut u, "--option", &["Id"]).is_err());
    assert!(unit_fields(&mut u, "first", &["Id", "Id"]).is_err());
    assert!(unit_records(&mut u, &[], &["Id"]).is_err());
    assert_eq!(u.calls.len(), 1);
    let mut huge = FakeUnits::single(&vec![b'x'; (1 << 20) + 1], true);
    assert_eq!(
        unit_fields(&mut huge, "first", &["Id"])
            .unwrap_err()
            .reason(),
        "unavailable"
    );
}
#[test]
fn units_and_masks() {
    for p in [Provider::Mm, Provider::Ofono] {
        for primary in [false, true] {
            for alias in [false, true] {
                if p == Provider::Ofono && alias {
                    continue;
                }
                let active = p == Provider::Mm && primary;
                let mut stock = |provider| Ok(receipt(provider, primary, alias, active));
                let units = if p == Provider::Mm {
                    vec![MAIN, ALIAS]
                } else {
                    vec![ALT]
                };
                for mutation in 0..=units.len() * MASK_FAULTS.len() {
                    let mut u = FakeUnits::default();
                    for (i, &unit) in units.iter().enumerate() {
                        let mut fields = reply(unit, if i == 0 { primary } else { alias });
                        if mutation > 0 && (mutation - 1) / MASK_FAULTS.len() == i {
                            let (pos, v) = MASK_FAULTS[(mutation - 1) % MASK_FAULTS.len()];
                            fields[pos] = v.to_string();
                        }
                        u.push(&UNIT_FIELDS, &fields);
                    }
                    let actual = stock_units(&mut u, &mut stock, p);
                    assert_eq!(actual.is_ok(), mutation == 0);
                    if mutation == 0 {
                        assert_eq!(u.calls.len(), units.len());
                        assert_eq!(
                            actual.as_ref().unwrap(),
                            &(
                                active.then_some(ALIAS),
                                if primary { "masked" } else { "not-found" }
                            )
                        );
                    } else {
                        let i = (mutation - 1) / MASK_FAULTS.len();
                        assert_eq!(u.calls.len(), i + 1);
                        assert_eq!(
                            actual.as_ref().unwrap_err().reason(),
                            format!("competing-{}", units[i])
                        );
                    }
                    let status = actual.map_or_else(
                        |e| e.to_string(),
                        |(a, l)| format!("{}|{l}", a.unwrap_or("-")),
                    );
                    trace(
                        "stock",
                        &format!("{}-{primary}-{alias}-{mutation}", p.name()),
                        format!("{status}|{}", u.calls.len()),
                    );
                    for (i, (cmd, _)) in u.calls.iter().enumerate() {
                        assert_eq!(cmd.last().unwrap(), units[i]);
                    }
                }
            }
        }
    }
    let mut u = FakeUnits::default();
    let mut impossible = |provider| Ok(receipt(provider, false, false, true));
    assert!(stock_units(&mut u, &mut impossible, Provider::Mm).is_err());
    assert!(stock_units(&mut u, &mut impossible, Provider::Ofono).is_err());
    assert!(u.calls.is_empty());
}
#[test]
fn system_activation() {
    let (root, owner) = fixture("ok");
    for (daemon, manager) in [(0, 1), (1, 1), (231, 2), (232, 1), (231, 1)] {
        let mut u = FakeUnits::default();
        u.push(&BUS_FIELDS, &BUS_OK);
        u.push(&BUS_FIELDS, &BUS_OK);
        let r = system_bus_activation(&mut u, &root, owner, daemon, manager);
        assert_eq!(r.is_ok(), daemon == 231 && manager == 1);
        assert_eq!(
            u.calls.len(),
            match (daemon, manager) {
                (231, 1) => 2,
                (232, 1) => 1,
                _ => 0,
            }
        );
        trace(
            "pid",
            &format!("{daemon}-{manager}"),
            format!("{}|{}", report(r), u.calls.len()),
        );
    }
    for when in [0, 1] {
        for (i, &bad) in BAD_FIELDS.iter().enumerate() {
            let mut u = FakeUnits::default();
            for n in 0..=1 {
                let mut fields = BUS_OK;
                if when == n {
                    fields[i] = bad
                }
                u.push(&BUS_FIELDS, &fields);
            }
            let r = system_bus_activation(&mut u, &root, owner, 231, 1);
            assert_eq!(r.as_ref().unwrap_err().reason(), "unverified-system-bus");
            assert_eq!(u.calls.len(), when + 1);
            trace(
                "systemd",
                &format!("{when}-{i}"),
                format!("{}|{}", report(r), u.calls.len()),
            );
        }
    }
    for case in ARG_CASES {
        let (root, owner) = fixture(case);
        let mut u = FakeUnits::default();
        u.push(&BUS_FIELDS, &BUS_OK);
        u.push(&BUS_FIELDS, &BUS_OK);
        let r = system_bus_activation(&mut u, &root, owner, 231, 1);
        assert_eq!(r.is_ok(), matches!(case, "ok" | "minimal" | "reordered"));
        assert_eq!(u.calls.len(), if r.is_ok() { 2 } else { 1 });
        if let Err(e) = &r {
            assert_eq!(
                e.reason(),
                match case {
                    "aliased" => "aliased-file",
                    "untrusted" => "untrusted-file",
                    _ => "unverified-system-bus",
                }
            );
        }
        trace("process", case, format!("{}|{}", report(r), u.calls.len()));
        for (args, t) in u.calls {
            assert_eq!(args.last().unwrap(), DAEMON);
            assert_eq!(t, Duration::from_secs(5));
        }
    }
}
struct FakeBus {
    bits: u8,
    order: String,
}
impl Bus for FakeBus {
    fn list_activatable_names(&mut self) -> Result<Vec<String>> {
        self.order.push('L');
        let mut names = vec!["unrelated".to_owned()];
        if self.bits & 1 != 0 {
            names.push(MM.into())
        }
        if self.bits & 2 != 0 {
            names.push(OFONO.into())
        }
        Ok(names)
    }
    fn name_has_owner(&mut self, p: Provider) -> Result<bool> {
        self.order.push(if p == Provider::Mm { 'M' } else { 'O' });
        Ok(self.bits & if p == Provider::Mm { 4 } else { 8 } != 0)
    }
    fn pid_of(&mut self, name: &'static str) -> Result<u32> {
        if name == DBUS {
            self.order.push('D');
            Ok(231)
        } else {
            assert_eq!(name, SYSTEMD);
            self.order.push('S');
            Ok(1)
        }
    }
}
#[test]
fn names() {
    let (root, owner) = fixture("ok");
    for bits in 0..64 {
        let mut bus = FakeBus {
            bits,
            order: String::new(),
        };
        let mut units = FakeUnits::default();
        let enabled = bits & 16 != 0;
        let activation = bits & 32 != 0;
        let mut stock = |p| {
            Ok(receipt(
                p,
                p == Provider::Mm && activation,
                false,
                p == Provider::Mm && activation,
            ))
        };
        units.push(&UNIT_FIELDS, &reply(MAIN, activation));
        units.push(&UNIT_FIELDS, &reply(ALIAS, false));
        if activation {
            units.push(&BUS_FIELDS, &BUS_OK);
            units.push(&BUS_FIELDS, &BUS_OK);
        }
        units.push(&UNIT_FIELDS, &reply(ALT, false));
        let result = check_names(&mut bus, &mut units, &mut stock, &root, owner, enabled);
        let actual = report(result);
        let expected = if bits & 4 != 0 {
            format!("occupied-{MM}")
        } else if activation != (bits & 1 != 0) {
            format!("unexpected-activation-{MM}")
        } else if enabled && bits & 8 != 0 {
            format!("occupied-{OFONO}")
        } else if enabled && bits & 2 != 0 {
            format!("unexpected-activation-{OFONO}")
        } else {
            "ok".to_owned()
        };
        assert_eq!(actual, expected);
        let checked_mm = bits & 4 == 0 && activation == (bits & 1 != 0);
        let mut order = String::from("LM");
        let mut count = if bits & 4 == 0 { 2 } else { 0 };
        if checked_mm && activation {
            order.push_str("DS");
            count += 2;
        }
        if checked_mm && enabled {
            order.push('O');
            count += usize::from(bits & 8 == 0);
        }
        assert_eq!(bus.order, order);
        assert_eq!(units.calls.len(), count);
        trace(
            "names",
            &bits.to_string(),
            format!("{actual}|{}|{}", bus.order, units.calls.len()),
        );
        if !enabled {
            assert!(!bus.order.contains('O'))
        }
        if bits & 4 != 0 {
            assert!(units.calls.is_empty());
        }
    }
}

const RUN_MASK: &str = "/run/systemd/system/ModemManager.service";
const TWEAKS: &str = "/usr/lib/systemd/system/ModemManager.service.d/mobile-tweaks.conf";
fn mobian(alias: Alias, activation: bool) -> impl FnMut(Provider) -> Result<StockFiles> {
    move |p| {
        Ok(StockFiles {
            activation: activation.then_some(ALIAS),
            primary: if p == Provider::Mm {
                RUN_MASK.into()
            } else {
                String::new()
            },
            alias: (p == Provider::Mm).then(|| alias.clone()),
        })
    }
}
fn observed(main: [&str; 4], alias: [&str; 4]) -> FakeUnits {
    let mut u = FakeUnits::default();
    u.push(&UNIT_FIELDS, &main);
    u.push(&UNIT_FIELDS, &alias);
    u
}
#[test]
fn an_enabled_alias_follows_only_the_masked_manager() {
    let names = Alias::NamesManager(format!("/etc/systemd/system/{ALIAS}"));
    let main = ["masked", "inactive", RUN_MASK, ""];
    for activation in [false, true] {
        for load in ["error", "masked"] {
            let mut stock = mobian(names.clone(), activation);
            let mut u = observed(main, [load, "inactive", RUN_MASK, ""]);
            assert_eq!(
                stock_units(&mut u, &mut stock, Provider::Mm).unwrap(),
                (activation.then_some(ALIAS), "masked")
            );
            assert_eq!(u.calls.len(), 2);
        }
    }
    for alias in [
        ["loaded", "inactive", RUN_MASK, ""],
        ["not-found", "inactive", RUN_MASK, ""],
        ["error", "active", RUN_MASK, ""],
        [
            "error",
            "inactive",
            "/etc/systemd/system/ModemManager.service",
            "",
        ],
        [
            "error",
            "inactive",
            "/usr/lib/systemd/system/ModemManager.service",
            "",
        ],
        ["error", "inactive", "", ""],
        ["error", "inactive", RUN_MASK, "/override.conf"],
    ] {
        let mut stock = mobian(names.clone(), true);
        let mut u = observed(main, alias);
        assert_eq!(
            stock_units(&mut u, &mut stock, Provider::Mm)
                .unwrap_err()
                .reason(),
            format!("competing-{ALIAS}"),
            "{alias:?}"
        );
    }
    // The manager is not masked: nothing for the alias to follow.
    let mut stock = |p| {
        Ok(StockFiles {
            activation: None,
            primary: String::new(),
            alias: (p == Provider::Mm).then(|| names.clone()),
        })
    };
    let mut u = observed(
        ["not-found", "inactive", "", ""],
        ["error", "inactive", "", ""],
    );
    assert_eq!(
        stock_units(&mut u, &mut stock, Provider::Mm)
            .unwrap_err()
            .reason(),
        format!("stock-unit-{ALIAS}")
    );
    assert!(u.calls.is_empty());
}
#[test]
fn vendor_drop_ins_are_inert_only_on_a_masked_stock_unit() {
    let none = Alias::Mask(String::new());
    let absent = ["not-found", "inactive", "", ""];
    for paths in [
        TWEAKS,
        "/usr/lib/systemd/system/ModemManager.service.d/a.conf /etc/systemd/system/ModemManager.service.d/b.conf",
    ] {
        let mut stock = mobian(none.clone(), true);
        let mut u = observed(["masked", "inactive", RUN_MASK, paths], absent);
        assert!(stock_units(&mut u, &mut stock, Provider::Mm).is_ok(), "{paths}");
    }
    let mut stock = mobian(
        Alias::NamesManager(format!("/etc/systemd/system/{ALIAS}")),
        true,
    );
    let mut u = observed(
        ["masked", "inactive", RUN_MASK, TWEAKS],
        ["error", "inactive", RUN_MASK, TWEAKS],
    );
    assert!(stock_units(&mut u, &mut stock, Provider::Mm).is_ok());
    for paths in [
        "/override.conf",
        "/usr/lib/systemd/system/ofono.service.d/x.conf",
        "/usr/lib/systemd/system/ModemManager.service.d/x.txt",
        "/usr/lib/systemd/system/service.d/x.conf",
        "/tmp/ModemManager.service.d/x.conf",
        "/usr/lib/systemd/system/ModemManager.service.d/sub/x.conf",
    ] {
        let mut stock = mobian(none.clone(), true);
        let mut u = observed(["masked", "inactive", RUN_MASK, paths], absent);
        assert!(
            stock_units(&mut u, &mut stock, Provider::Mm).is_err(),
            "{paths}"
        );
    }
    // Not masked: the drop-in would belong to a startable unit.
    let mut stock = |p| Ok(receipt(p, false, false, false));
    let mut u = observed(["not-found", "inactive", "", TWEAKS], absent);
    assert!(stock_units(&mut u, &mut stock, Provider::Mm).is_err());
    let mut u = FakeUnits::default();
    u.push(
        &UNIT_FIELDS,
        &[
            "not-found",
            "inactive",
            "",
            "/usr/lib/systemd/system/ofono.service.d/x.conf",
        ],
    );
    assert!(stock_units(&mut u, &mut stock, Provider::Ofono).is_err());
    let mut stock = |p| Ok(receipt(p, true, false, false));
    let mut u = FakeUnits::default();
    u.push(
        &UNIT_FIELDS,
        &[
            "masked",
            "inactive",
            "/etc/systemd/system/ofono.service",
            "/usr/lib/systemd/system/ofono.service.d/x.conf",
        ],
    );
    assert!(stock_units(&mut u, &mut stock, Provider::Ofono).is_ok());
}
