use super::*;
use rt::Error;

const ONE: Binding = Binding {
    slot: Slot::One,
    generation: 8,
};
const NS: u64 = 1_000_000_000;
const ALIAS: &[u8] = b"fe80::a 2001:db8::1 ::\n";
const LOCAL: &str = "fe80000000000000000000000000000a 03 40 20 80 a22x1\n";
const GLOBAL: &str = "20010db800000000000000000000000a 03 40 00 00 a22x1\n";

fn sample(alias: &[u8], rows: &str) -> Link {
    Link::fixture(Slot::One, b"3\n", alias, rows.as_bytes()).unwrap()
}

fn uncalled() -> std::result::Result<u8, Fail> {
    panic!("profile check must be withheld")
}

#[test]
fn no_cached_address_or_admission_from_a_global_row() {
    let mut m = Monitor::default();
    let both = format!("{LOCAL}{GLOBAL}");
    let good = sample(ALIAS, &both);
    assert_eq!(m.observe(ONE, 0, Some(&good), || Ok(1)), Ok(Some(1)));
    let renumbered = sample(ALIAS, &both.replace("20010db8", "20010db9"));
    assert!(m.header == volte_address(&renumbered));
    assert_eq!(m.observe(ONE, 1, None, uncalled), Ok(None));
    let foreign = Link::fixture(
        Slot::Two,
        b"3\n",
        ALIAS,
        both.replace("a22x1", "a22x2").as_bytes(),
    )
    .unwrap();
    assert!(foreign.session().is_some());
    for bad in [
        foreign,
        sample(ALIAS, LOCAL),
        sample(ALIAS, GLOBAL),
        sample(ALIAS, &both.replace("00 00 a22x1", "00 40 a22x1")),
        sample(ALIAS, &both.replace("00 00 a22x1", "00 80 a22x1")),
        sample(ALIAS, &both.replace("a 03 40 00", "b 03 40 00")),
    ] {
        assert_eq!(m.observe(ONE, 2, Some(&bad), uncalled), Ok(None));
    }
    assert!(matches!(
        Link::fixture(Slot::One, b"4\n", ALIAS, both.as_bytes()),
        Err(Error::Stale)
    ));
    assert_eq!(m.observe(ONE, 3, Some(&good), || Ok(2)), Ok(Some(2)));
}

#[test]
fn only_fresh_identity_bypasses_setup_delay_and_never_reconciliation() {
    let mut m = Monitor::default();
    let rows = format!("{LOCAL}{GLOBAL}");
    let first = sample(ALIAS, &rows);
    let proxy = sample(b"fe80::a 2001:db8::2 ::\n", &rows);
    let mut replaced = first.clone();
    replaced.dir.1 += 1;
    let miss = || Err::<u8, _>(Fail::Policy);
    assert_eq!(m.observe(ONE, 0, Some(&first), miss), Ok(None));
    assert_eq!(m.observe(ONE, 1, None, uncalled), Ok(None));
    assert_eq!(m.observe(ONE, 2, Some(&first), uncalled), Ok(None));
    let renumbered = sample(ALIAS, &rows.replace("20010db8", "20010db9"));
    assert_eq!(m.observe(ONE, 2, Some(&renumbered), uncalled), Ok(None));
    assert_eq!(m.observe(ONE, 3, Some(&replaced), || Ok(1)), Ok(Some(1)));
    assert_eq!(m.observe(ONE, 4, Some(&replaced), miss), Ok(None));
    assert_eq!(m.observe(ONE, 5, Some(&proxy), || Ok(2)), Ok(Some(2)));
    let mark = || Err::<u8, _>(Fail::Reconcile);
    assert_eq!(m.observe(ONE, 6, Some(&proxy), mark), Ok(None));
    let next = Binding {
        generation: 9,
        ..ONE
    };
    assert_eq!(
        m.observe(next, 60 * NS + 5, Some(&first), uncalled),
        Ok(None)
    );
    let after = 60 * NS + 6;
    assert_eq!(
        m.observe(ONE, after, Some(&proxy), uncalled),
        Err(Error::Stale)
    );
    assert_eq!(
        m.observe(next, after, Some(&first), || Err::<u8, _>(Fail::Conflict)),
        Ok(None)
    );
    assert_eq!(
        m.observe(next, after + 1, Some(&first), || Ok(3)),
        Ok(Some(3))
    );
}
