// SPDX-License-Identifier: MIT
use super::{need, Card, Clocks, Cut, Error, Receipt, Result, Slot};
const HEALTH: [&str; 5] = ["t_first", "blocked", "error", "stop", "finished"];
const HEAD: &str = "version run_ns control source head continuous";
const DUAL: &str = "version run_ns channel boundary card_event cs_event ps_event epoch events status cs ps cs_act ps_act gaps card_ns cs_ns ps_ns";
const HOME: &str = "version run_ns channel epoch card_event serial phase event";

fn decimal(s: &str) -> bool {
    (1..=20).contains(&s.len())
        && (!s.starts_with('0') || s == "0")
        && s.bytes().all(|b| b.is_ascii_digit())
}
fn positive(s: &str) -> Result<u64> {
    need(decimal(s))?;
    let n = s.parse::<u64>().map_err(|_| Error::Invalid)?;
    need(n != u64::MAX)?;
    Ok(n)
}
fn number(s: &str) -> bool {
    if let Some(hex) = s.strip_prefix("0x") {
        return (1..=8).contains(&hex.len())
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    }
    if let Some(n) = s.strip_prefix('-') {
        return n != "0" && n.len() <= 10 && decimal(n);
    }
    decimal(s)
}
fn health(raw: &[u8]) -> Result<u32> {
    need(
        !raw.is_empty()
            && raw.len() <= 8192
            && raw.ends_with(b"\n")
            && raw.iter().all(|b| matches!(*b, b' '..=b'~' | b'\n')),
    )?;
    let txt = std::str::from_utf8(raw).map_err(|_| Error::Invalid)?;
    let mut keys = std::collections::BTreeSet::new();
    let mut first = None;
    for pair in txt.split_ascii_whitespace() {
        let (key, value) = pair.split_once('=').ok_or(Error::Invalid)?;
        need(
            (1..=63).contains(&key.len())
                && key.as_bytes()[0].is_ascii_lowercase()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                && number(value)
                && keys.insert(key),
        )?;
        match key {
            "t_first" => first = Some(value.parse::<u32>().map_err(|_| Error::Invalid)?),
            "blocked" | "error" | "stop" | "finished" if value != "0" => {
                return Err(Error::Unavailable)
            }
            _ => (),
        }
    }
    need(HEALTH.into_iter().all(|k| keys.contains(k)))?;
    first.filter(|n| *n > 0).ok_or(Error::Unavailable)
}
fn line(raw: &[u8], max: usize) -> Result<&str> {
    need(raw.len() <= max && raw.is_ascii())?;
    std::str::from_utf8(raw)
        .map_err(|_| Error::Invalid)?
        .strip_suffix('\n')
        .ok_or(Error::Invalid)
}
fn two(raw: &[u8], max: usize) -> Result<[&str; 2]> {
    let (a, b) = line(raw, max)?.split_once('\n').ok_or(Error::Invalid)?;
    need(!b.contains('\n'))?;
    Ok([a, b])
}

// The row grammar allows -1. Keep absence separate from all unsigned
// values until the schema decides which fields may be absent.
fn parse_row<const N: usize>(text: &str, labels: &str) -> Result<[Option<u64>; N]> {
    let mut fields = [None; N];
    let mut words = text.split(' ');
    let mut names = labels.split(' ');
    for out in &mut fields {
        let (key, value) = words
            .next()
            .and_then(|v| v.split_once('='))
            .ok_or(Error::Invalid)?;
        need(Some(key) == names.next())?;
        *out = match (key, value) {
            ("status", "READY") => Some(2),
            ("status", "CARD_NOT_PRESENT") => Some(3),
            ("status", "PIN_REQUIRED") => Some(5),
            ("status", _) => return Err(Error::Invalid),
            (_, "-1") => None,
            _ => Some(positive(value)?),
        };
    }
    need(words.next().is_none() && names.next().is_none())?;
    need(matches!(fields.as_slice(), [Some(1), Some(1..), ..]))?;
    Ok(fields)
}

fn fields<const N: usize>(text: &str, labels: &str) -> Result<[u64; N]> {
    let row = parse_row::<N>(text, labels)?;
    for (name, value) in labels.split(' ').zip(row) {
        need(value.is_some() || matches!(name, "cs" | "ps" | "cs_act" | "ps_act"))?;
    }
    Ok(row.map(|v| v.unwrap_or(u64::MAX)))
}

pub(crate) struct Slice<'a> {
    pub state: &'a [u8],
    pub head: &'a [u8],
    pub dual: &'a [u8],
    pub home: &'a [u8],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_home_witness_validates_but_does_not_require_a_ready_second_card() {
        let pair = concat!(
            "version=1 run_ns=10 channel=193 boundary=2 card_event=3 cs_event=0 ps_event=4 epoch=1 events=4 status=READY cs=-1 ps=2 cs_act=-1 ps_act=33 gaps=0 card_ns=12 cs_ns=0 ps_ns=14\n",
            "version=1 run_ns=10 channel=195 boundary=2 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=CARD_NOT_PRESENT cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=11 cs_ns=0 ps_ns=0\n"
        );
        let observe = |rows: &str| primary_registration(rows.as_bytes(), 10, 15, 3, 33);
        let first = observe(pair).unwrap();
        let nr = pair.replace("ps_act=33", "ps_act=36");
        let sa = primary_registration(nr.as_bytes(), 10, 15, 3, 36).expect("PS NR");
        assert!(sa != first);
        assert!(primary_registration(nr.as_bytes(), 10, 15, 2, 36).is_err());
        assert!(primary_registration(pair.as_bytes(), 10, 15, 3, 36).is_err());
        assert!(observe(&nr).is_err());
        let roaming = pair.replace("ps=2", "ps=6");
        let serving =
            |rows: &str, state| primary_serving_registration(rows.as_bytes(), 10, 15, 3, 33, state);
        assert!(serving(pair, 2).unwrap() == first);
        assert!(serving(&roaming, 6).unwrap() != first);
        assert!(serving(pair, 6).is_err());
        assert!(serving(&roaming, 2).is_err());
        assert!(serving(&roaming, 5).is_err());
        assert!(observe(&roaming).is_err());
        assert!(ready_pair(pair.as_bytes(), 10, 15).is_err());
        assert!(primary_registration(pair.as_bytes(), 10, 15, 2, 33).is_err());
        assert!(primary_registration(pair.as_bytes(), 10, 15, 3, 1).is_err());
        assert!(observe(&pair.replace("CARD_NOT_PRESENT", "PIN_REQUIRED")).unwrap() == first);
        assert!(observe(&pair.replace("epoch=1", "epoch=2")).unwrap() != first);
        assert!(observe(&pair.replace("ps_ns=14", "ps_ns=15")).unwrap() != first);
        for (old, bad) in [
            ("channel=195", "channel=193"),
            ("card_ns=11", "card_ns=16"),
            ("epoch=1 events=2", "epoch=3 events=2"),
            ("gaps=0 card_ns=11", "gaps=1 card_ns=11"),
            ("gaps=0 card_ns=12", "gaps=1 card_ns=12"),
            ("ps_event=4", "ps_event=3"),
            ("ps=2", "ps=6"),
            ("ps_ns=14", "ps_ns=11"),
            ("ps_ns=14", "ps_ns=16"),
        ] {
            assert!(observe(&pair.replace(old, bad)).is_err());
        }
    }

    fn missing<const N: usize>(schema: &str) {
        for key in schema.split(' ') {
            let text = schema
                .split(' ')
                .map(|name| {
                    let value = if name == key {
                        "-1"
                    } else if name == "status" {
                        "READY"
                    } else {
                        "1"
                    };
                    format!("{name}={value}")
                })
                .collect::<Vec<_>>()
                .join(" ");
            let raw = parse_row::<N>(&text, schema);
            assert_eq!(
                raw.is_ok(),
                !matches!(key, "version" | "run_ns" | "status"),
                "{key}"
            );
            if let Ok(row) = raw {
                assert_eq!(row.iter().filter(|v| v.is_none()).count(), 1);
            }
            assert_eq!(
                fields::<N>(&text, schema).is_ok(),
                matches!(key, "cs" | "ps" | "cs_act" | "ps_act"),
                "{key}"
            );
        }
    }

    #[test]
    fn missing_is_lexical_and_never_promoted_to_a_counter() {
        missing::<6>(HEAD);
        missing::<18>(DUAL);
        missing::<8>(HOME);
    }

    #[test]
    fn a_refused_card_still_hears_cells_and_an_empty_slot_says_nothing() {
        let rows = |cs: i32, ps: i32| {
            let of = |v: i32, event| if v < 0 { 0 } else { event };
            let act = |v: i32| if v < 0 { -1 } else { 33 };
            let at = |v: i32, ns| if v < 0 { 0 } else { ns };
            format!(
                "version=1 run_ns=10 channel=193 boundary=2 card_event=3 cs_event={} ps_event={} epoch=1 events=5 status=READY cs={cs} ps={ps} cs_act={} ps_act={} gaps=0 card_ns=12 cs_ns={} ps_ns={}\n\
                 version=1 run_ns=10 channel=195 boundary=2 card_event=2 cs_event=0 ps_event=0 epoch=1 events=2 status=CARD_NOT_PRESENT cs=-1 ps=-1 cs_act=-1 ps_act=-1 gaps=0 card_ns=11 cs_ns=0 ps_ns=0\n",
                of(cs, 4), of(ps, 5), act(cs), act(ps), at(cs, 13), at(ps, 14)
            )
        };
        let one = |cs, ps| reach(rows(cs, ps).as_bytes(), 10, 15).unwrap();
        for (cs, ps, expected) in [
            (-1, -1, Reach::Unknown),
            (1, -1, Reach::Nothing),
            (1, 8, Reach::Nothing),
            (3, 1, Reach::Heard),
            (4, 4, Reach::Heard),
            (9, -1, Reach::Heard),
            (2, 4, Reach::Served),
            (4, 6, Reach::Served),
        ] {
            assert_eq!(one(cs, ps), [expected, Reach::Unknown], "{cs} {ps}");
        }
        assert!(reach(b"", 10, 15).is_err());
        assert!(reach(rows(3, 3).as_bytes(), 11, 15).is_err(), "another run");
    }

    #[test]
    fn canonical_decimals_single_separator_status_and_complete_schema() {
        let schema = "version run_ns status event";
        for (name, status) in [("READY", 2), ("CARD_NOT_PRESENT", 3), ("PIN_REQUIRED", 5)] {
            let line = format!("version=1 run_ns=8 status={name} event=18446744073709551614");
            assert_eq!(
                parse_row(&line, schema),
                Ok([Some(1), Some(8), Some(status), Some(u64::MAX - 1)])
            );
        }
        for tail in [
            "status=ready event=1",
            "status=2 event=1",
            "status=READY event=00",
            "status=READY event=+1",
            "status=READY event=-2",
            "status=READY event=18446744073709551615",
            "status=READY event=18446744073709551616",
            "status=READY event=1 ",
            "event=1 status=READY",
            "status=READY  event=1",
            "status=READY event=1 event=1",
            "status=READY",
            "status=READY event=1\n",
        ] {
            assert_eq!(
                parse_row::<4>(&format!("version=1 run_ns=8 {tail}"), schema),
                Err(Error::Invalid)
            );
        }
    }
}

fn domain(bound: u64, card: u64, total: u64, run: u64, status: u64, d: [u64; 4]) -> Result<()> {
    let [idx, code, act, stamp] = d;
    if idx == 0 {
        need(code == u64::MAX && act == u64::MAX && stamp == 0)
    } else {
        need(
            status == 2
                && bound < idx
                && idx <= total
                && idx != card
                && code < 256
                && act < 256
                && stamp >= run,
        )
    }
}

struct Dual {
    card: Card,
    events: u64,
    cs: u64,
    cs_act: u64,
    cs_event: u64,
    ps: u64,
    ps_act: u64,
    ps_event: u64,
    cs_ns: u64,
    ps_ns: u64,
}

fn dual(raw: &[u8], run: u64, mono_ns: u64) -> Result<[Dual; 2]> {
    let [one, two] = two(raw, 1600)?;
    let row = |text: &str, channel: u64| -> Result<Dual> {
        let [_, r, ch, bound, card, cs_i, ps_i, epoch, total, status, cs, ps, cs_a, ps_a, gaps, card_ns, cs_ns, ps_ns] =
            fields(text, DUAL)?;
        need(r == run && ch == channel)?;
        need(
            epoch > 0
                && epoch <= bound
                && bound <= card
                && card <= total
                && gaps == 0
                && card_ns >= run
                && card_ns <= mono_ns
                && (status == 2 || card == bound),
        )?;
        domain(bound, card, total, run, status, [cs_i, cs, cs_a, cs_ns])?;
        domain(bound, card, total, run, status, [ps_i, ps, ps_a, ps_ns])?;
        need(ps_i == 0 || ps_i != cs_i)?;
        Ok(Dual {
            card: Card {
                epoch,
                boundary: bound,
                card_event: card,
                card_ns,
                status: status as u8,
            },
            events: total,
            cs,
            cs_act: cs_a,
            cs_event: cs_i,
            ps,
            ps_act: ps_a,
            ps_event: ps_i,
            cs_ns,
            ps_ns,
        })
    };
    Ok([row(one, 193)?, row(two, 195)?])
}

/// Opaque evidence for display only. Its equality binds the precise
/// primary card epoch and registration, without exporting either counter.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PrimaryRegistration {
    run: u64,
    card: Card,
    domain: u8,
    code: u8,
    act: u8,
    event: u64,
    stamp: u64,
}

/// Confirm the primary HOME registration seen independently in state.
/// Check both complete dual_v1 records, but a locked or absent peer
/// cannot prove or disprove the primary network. No policy grant.
pub fn primary_registration(
    raw: &[u8],
    run: u64,
    mono_ns: u64,
    domain: u8,
    act: u8,
) -> Result<PrimaryRegistration> {
    primary_serving_registration(raw, run, mono_ns, domain, act, 2)
}

/// Display only. The independently observed state must agree with the
/// newest domain, including the distinction between HOME and roaming.
pub fn primary_serving_registration(
    raw: &[u8],
    run: u64,
    mono_ns: u64,
    domain: u8,
    act: u8,
    state: u8,
) -> Result<PrimaryRegistration> {
    need(matches!(state, 2 | 6))?;
    let rows = dual(raw, run, mono_ns)?;
    need(
        mono_ns != u64::MAX
            && rows
                .iter()
                .all(|r| r.cs_ns <= mono_ns && r.ps_ns <= mono_ns),
    )?;
    let row = &rows[0];
    let [cs, ps] = row.domains();
    let ([event, code, access, stamp], [other, peer, _, peer_ns]) = match domain {
        2 => (cs, ps),
        3 => (ps, cs),
        _ => return Err(Error::Invalid),
    };
    need(
        row.card.status == 2
            && code == u64::from(state)
            && (!matches!(peer, 2 | 6) || peer == code)
            // ACT 36 is standalone NR only in the packet domain. This
            // witness is for the serving operator display, not card access.
            && (matches!(act, 1 | 2 | 3 | 33) || (domain == 3 && act == 36))
            && access == u64::from(act)
            && event > row.card.card_event.max(other)
            && stamp >= row.card.card_ns.max(peer_ns),
    )?;
    Ok(PrimaryRegistration {
        run,
        card: row.card,
        domain,
        code: state,
        act,
        event,
        stamp,
    })
}

/// What the radio of a card has around it, from the newest report of either
/// domain. The numbers are those of the modem. The stock phone offers a call
/// for help in every state but the first two, also in a refused network.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    /// No report yet, or no card: the module keeps none for an empty slot.
    #[default]
    Unknown,
    /// No cell at all.
    Nothing,
    /// Cells, but none of them serves this card.
    Heard,
    Served,
}

impl Reach {
    fn of(event: u64, code: u64) -> Self {
        match code {
            _ if event == 0 => Self::Unknown,
            0 | 1 | 8 => Self::Nothing,
            2 | 6 => Self::Served,
            _ => Self::Heard,
        }
    }
}

pub fn reach(raw: &[u8], run_ns: u64, mono_ns: u64) -> Result<[Reach; 2]> {
    let of = |row: &Dual| {
        let all = row.domains().map(|[event, code, ..]| Reach::of(event, code));
        [Reach::Served, Reach::Heard, Reach::Nothing]
            .into_iter()
            .find(|r| all.contains(r))
            .unwrap_or(Reach::Unknown)
    };
    let rows = dual(raw, run_ns, mono_ns)?;
    Ok([of(&rows[0]), of(&rows[1])])
}

/// Validate a complete dual_v1 record for this run at CLOCK_MONOTONIC.
/// Both cards must be READY without gaps. Registration may be absent while
/// changing modes. The caller verifies continuity between observations.
fn ready(raw: &[u8], run_ns: u64, mono_ns: u64) -> Result<[Dual; 2]> {
    let rows = dual(raw, run_ns, mono_ns)?;
    for row in &rows {
        need(row.card.status == 2 && row.cs_ns <= mono_ns && row.ps_ns <= mono_ns)?;
    }
    Ok(rows)
}

/// Return only validated, ready card identities.
pub fn ready_pair(raw: &[u8], run_ns: u64, mono_ns: u64) -> Result<[Card; 2]> {
    Ok(ready(raw, run_ns, mono_ns)?.map(|r| r.card))
}

impl Dual {
    fn domains(&self) -> [[u64; 4]; 2] {
        [
            [self.cs_event, self.cs, self.cs_act, self.cs_ns],
            [self.ps_event, self.ps, self.ps_act, self.ps_ns],
        ]
    }

    fn follows(&self, before: &Self) -> Result<()> {
        need(self.card == before.card && self.events >= before.events)?;
        let last = before.card.card_ns.max(before.cs_ns).max(before.ps_ns);
        let mut cleared = false;
        for (old, new) in before.domains().into_iter().zip(self.domains()) {
            if old[0] == new[0] {
                need(old == new)?;
            } else if new[0] == 0 {
                cleared = true;
            } else {
                need(new[0] > before.events && new[3] >= last)?;
            }
        }
        if cleared {
            // A clear consumes its own event and removes both domains.
            // Any visible domain must have been reported again afterwards.
            let first = before.events.checked_add(1).ok_or(Error::Invalid)?;
            need(first <= self.events)?;
            for [index, ..] in self.domains() {
                need(index == 0 || index > first)?;
            }
        }
        Ok(())
    }
}

/// Two observations on one run with no card change or gap. Only independent
/// registration updates may differ. The dispatcher supplies both raw rows.
pub fn ready_pair_follows(before: &[u8], after: &[u8], run_ns: u64, mono_ns: u64) -> Result<()> {
    let a = ready(before, run_ns, mono_ns)?;
    let b = ready(after, run_ns, mono_ns)?;
    for (old, new) in a.iter().zip(&b) {
        new.follows(old)?;
    }
    Ok(())
}

pub(crate) fn parse(a: Slice<'_>, second_health: &[u8], lane: Slot, now: Clocks) -> Result<Cut> {
    let [_, run, control, source, head, continuous] = fields(line(a.head, 128)?, HEAD)?;
    let ms = health(a.state)?;
    need(ms == health(second_health)? && ms == ((run / 1_000_000) as u32))?;
    need(
        source > 0
            && source <= now.boottime_ns
            && continuous == 1
            && control > 0
            && control < u32::MAX as u64
            && head < u32::MAX as u64,
    )?;
    let rows = dual(a.dual, run, now.monotonic_ns)?;
    let receipts_raw = two(a.home, 512)?;
    let mut receipts = [Receipt {
        serial: 0,
        phase: 0,
        event: 0,
    }; 2];
    let mut chosen = None;
    for i in 0..2 {
        let row = &rows[i];
        let [_, yr, ych, ye, yc, serial, phase, event] = fields(receipts_raw[i], HOME)?;
        // The module names the card of a slot only while it is ready. For an
        // empty first slot both numbers are zero, and SIM2 needs none of it.
        let own = lane.number() as usize == i + 1;
        let unnamed = !own && row.card.status != 2 && (ye, yc) == (0, 0);
        need(
            yr == run
                && ych == 193 + 2 * i as u64
                && (unnamed || row.card.epoch == ye && row.card.card_event == yc),
        )?;
        need(
            matches!(phase, 0 | 2 | 3 | 4)
                && (serial == 0) == (phase == 0)
                && (phase == 3) == (event > 0)
                && event <= head,
        )?;
        if own {
            need(
                row.card.status == 2
                    && row.ps_event > row.card.card_event
                    && row.ps_ns >= row.card.card_ns
                    && if matches!(row.ps, 2 | 6) {
                        matches!(row.ps_act, 1 | 2 | 3 | 33)
                            && (!matches!(row.cs, 2 | 6) || row.cs == row.ps)
                    } else {
                        // The request only reads the card. A circuit
                        // registration is enough to know that it is in use.
                        row.ps < 6 && matches!(row.cs, 2 | 6)
                    },
            )?;
            chosen = Some((row.ps as u8, row.ps_event));
        }
        receipts[i] = Receipt {
            serial,
            phase: phase as u8,
            event: event as u32,
        };
    }
    let (ps, ps_event) = chosen.ok_or(Error::Unavailable)?;
    Ok(Cut {
        run,
        source,
        control: control as u32,
        head: head as u32,
        cards: rows.map(|row| row.card),
        receipts,
        ps,
        ps_event,
    })
}
