// SPDX-License-Identifier: GPL-2.0-or-later
//! Public, anonymous state only. The caller projects the appropriate sample
//! before calling these functions. No provider, device or clock is opened.
use crate::Slot;

/// One lane's observation, never a registration grant or a retained sample.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PacketLte {
    slot: Slot,
    attached: bool,
}

impl PacketLte {
    /// None represents a missing or unreadable public sample.
    pub fn observe(slot: Slot, public_state: Option<&str>) -> Self {
        Self {
            slot,
            attached: public_state.is_some_and(|s| packet_lte(slot, s)),
        }
    }

    pub fn slot(self) -> Slot {
        self.slot
    }

    pub fn on_lte(self) -> bool {
        self.attached
    }
}

// The primary reader tests int(registered) & 8, not equality with 8.
// Keep only the low nibble, including signed and grouped decimal input.
fn registered(value: &str) -> bool {
    let magnitude = value.strip_prefix(['+', '-']).unwrap_or(value);
    let mut low = 0u8;
    let mut digits = 0usize;
    let mut after_digit = false;
    for byte in magnitude.bytes() {
        match byte {
            b'0'..=b'9' if digits < 4300 => {
                low = (low * 10 + (byte - b'0')) & 15;
                digits += 1;
                after_digit = true;
            }
            b'_' if after_digit => after_digit = false,
            _ => return false,
        }
    }
    if value.starts_with('-') {
        low = low.wrapping_neg();
    }
    after_digit && low & 8 != 0
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
        .filter(|s| !s.is_empty())
}

pub fn packet_lte(slot: Slot, sample: &str) -> bool {
    let mut state = "";
    let mut access = "";
    match slot {
        Slot::One => {
            // The first matching line is final, even if malformed. A second
            // field with the same name replaces the previous value.
            let Some(line) = sample
                .split(['\r', '\n'])
                .find(|s| s.starts_with("registered="))
            else {
                return false;
            };
            for word in words(line) {
                let Some((key, value)) = word.split_once('=') else {
                    return false;
                };
                match key {
                    "registered" => state = value,
                    "act" => access = value,
                    _ => {}
                }
            }
            access == "33" && registered(state)
        }
        Slot::Two => {
            // The secondary sample is read as ASCII and has its own PS
            // state. Neither the primary nor CS access proves packet LTE.
            if !sample.is_ascii() {
                return false;
            }
            let mut ready = false;
            for (key, value) in words(sample).filter_map(|s| s.split_once('=')) {
                match key {
                    "status" => ready = value == "READY",
                    "ps" => state = value,
                    "ps_act" => access = value,
                    _ => {}
                }
            }
            ready && matches!(state, "2" | "6") && access == "33"
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EquipmentError {
    Unavailable,
    Card,
    BadGeneration,
    Unstable,
}

/// Anonymous counters only. A generation requires all stability predicates.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RadioGeneration {
    events: u32,
    first: u32,
    configured: u32,
    up: u32,
}

impl RadioGeneration {
    pub fn counters(self) -> (u32, u32, u32, u32) {
        (self.events, self.first, self.configured, self.up)
    }
}

fn counter(text: &str) -> Option<u32> {
    if !(1..=10).contains(&text.len()) || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn card_events(status: &str) -> Option<u32> {
    let mut first = status
        .split(['\r', '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e'])
        .filter(|s| s.starts_with("SIM1 "));
    let (events, tail) = first
        .next()?
        .strip_prefix("SIM1 READY events=")?
        .split_once(" latest=")?;
    let (latest, query) = tail.split_once(" query=")?;
    if first.next().is_some()
        || !status.is_ascii()
        || events.starts_with('0')
        || !matches!(latest, "READY" | "INIT_COMPLETE" | "PB_INIT_COMPLETE")
        || query.is_empty()
        || !query.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
    {
        return None;
    }
    counter(events)
}

/// Both lanes use the same primary equipment generation. The second sample
/// is requested only if the card status is eligible. Supply public fields only.
pub fn equipment_radio<'a>(
    card_status: Option<&str>,
    state: impl FnOnce() -> Option<&'a str>,
) -> Result<RadioGeneration, EquipmentError> {
    use EquipmentError::*;
    let events = card_events(card_status.ok_or(Unavailable)?).ok_or(Card)?;
    let sample = state().ok_or(Unavailable)?;
    if !sample.is_ascii() {
        return Err(BadGeneration);
    }
    const KEYS: [&str; 11] = [
        "blocked",
        "stop",
        "finished",
        "error",
        "registered",
        "act",
        "state",
        "pdn",
        "t_first",
        "t_cfg",
        "t_up",
    ];
    let mut values = [None; KEYS.len()];
    for word in words(sample) {
        let (key, value) = word.split_once('=').unwrap_or((word, ""));
        if let Some(i) = KEYS.iter().position(|k| *k == key) {
            if values[i]
                .replace(counter(value).ok_or(BadGeneration)?)
                .is_some()
            {
                return Err(BadGeneration);
            }
        }
    }
    let [Some(0), Some(0), Some(0), Some(0), Some(8 | 12), Some(33), Some(2 | 6), Some(5), Some(first), Some(configured), Some(up)] =
        values
    else {
        return Err(Unstable);
    };
    if first == 0 || configured == 0 || configured > up {
        return Err(Unstable);
    }
    Ok(RadioGeneration {
        events,
        first,
        configured,
        up,
    })
}

/// The owner compares with its prior observation. No identifier or payload
/// crosses this interface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Terminal {
    pub unchanged: bool,
    pub phase: u32,
    pub empty: bool,
}

/// An injected observation sequence. The owner schedules the interval and
/// supplies only public observations for this one window.
pub trait QuietSource {
    fn radio(&mut self) -> Result<RadioGeneration, EquipmentError>;
    fn boot_ns(&mut self) -> u64;
    fn mono_ns(&mut self) -> u64;
    fn terminal(&mut self) -> Result<Terminal, EquipmentError>;
}

/// One observation interval. Consumed on completion, including failure.
#[must_use]
pub struct QuietWindow {
    radio: RadioGeneration,
    boot: u64,
    mono: u64,
}

/// None is the original ineligible (False) first sample. No wait is due.
pub fn equipment_quiet(source: &mut impl QuietSource) -> Option<QuietWindow> {
    let radio = source.radio().ok()?;
    Some(QuietWindow {
        radio,
        boot: source.boot_ns(),
        mono: source.mono_ns(),
    })
}

impl QuietWindow {
    pub const WAIT_NS: u64 = 5_125_000_000;

    /// After WAIT_NS, check both independent clocks before sampling again.
    /// Ok(None) is an inconclusive observation. Second-read errors propagate.
    /// Even a stable generation does not authorize or replay any operation.
    pub fn finish(
        self,
        source: &mut impl QuietSource,
    ) -> Result<Option<RadioGeneration>, EquipmentError> {
        let elapsed = source.mono_ns().checked_sub(self.mono);
        let awake = source.boot_ns().checked_sub(self.boot);
        let (Some(elapsed), Some(awake)) = (elapsed, awake) else {
            return Ok(None);
        };
        let range = 5_000_000_001..6_000_000_000;
        if !range.contains(&elapsed)
            || !range.contains(&awake)
            || elapsed.abs_diff(awake) >= 100_000_000
            || self.radio != source.radio()?
        {
            return Ok(None);
        }
        let terminal = source.terminal()?;
        Ok((terminal.unchanged && terminal.phase == 4 && terminal.empty).then_some(self.radio))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EquipmentError::*;

    #[test]
    fn public_registration_is_lane_specific_and_absence_is_not_lte() {
        for slot in [Slot::One, Slot::Two] {
            let missing = PacketLte::observe(slot, None);
            assert_eq!(missing.slot(), slot);
            assert!(!missing.on_lte());
        }
        for status in ["READY", "ABSENT", "bad"] {
            for state in 0..16 {
                for access in [33, 1, 0, 35] {
                    let one = format!("registered={state} act={access}");
                    let two = format!("status={status} ps={state} ps_act={access}");
                    let primary = PacketLte::observe(Slot::One, Some(&one));
                    let secondary = PacketLte::observe(Slot::Two, Some(&two));
                    assert_eq!(primary.on_lte(), state & 8 != 0 && access == 33);
                    assert_eq!(
                        secondary.on_lte(),
                        status == "READY" && matches!(state, 2 | 6) && access == 33
                    );
                    assert!(!packet_lte(Slot::One, &two));
                    assert!(!packet_lte(Slot::Two, &one));
                }
            }
        }
    }

    #[test]
    fn primary_first_matching_line_last_field_and_decimal_bit_mask() {
        for (sample, expected) in [
            (" registered=8 act=33", false),
            ("registered=8 act=33 bad\nregistered=8 act=33", false),
            ("registered=8\nregistered=8 act=33", false),
            ("noise\rregistered=4 act=0 act=33 registered=8\r", true),
            ("registered=8 act=33 registered=4", false),
            ("registered=12 act=033", false),
            ("registered=+0_8 act=33", true),
            ("registered=-1 act=33", true),
            ("registered=-9 act=33", false),
            ("registered=4294967304 act=33", true),
            ("registered=0008\x0bact=33", true),
            ("registered=__8 act=33", false),
            ("registered=8_ act=33", false),
            ("registered=8__8 act=33", false),
            ("registered=+ act=33", false),
            ("registered=0x8 act=33", false),
        ] {
            assert_eq!(packet_lte(Slot::One, sample), expected);
        }
        for (n, expected) in [(4299, true), (4300, false)] {
            let sample = format!("registered={}8 act=33", "0".repeat(n));
            assert_eq!(packet_lte(Slot::One, &sample), expected);
        }
    }

    #[test]
    fn secondary_requires_ready_and_packet_access_from_one_ascii_sample() {
        for (sample, expected) in [
            ("ignored status=READY\nps=2 ps_act=33", true),
            ("status=READY ps=6 ps_act=0 ps_act=33", true),
            ("status=READY ps=6 ps_act=33 ps=1", false),
            ("status=READY ps=2 ps_act=33 status=ABSENT", false),
            ("status=READY ps=2 act=33", false),
            ("status=READY ps=02 ps_act=33", false),
            ("status=READY ps=2 ps_act=33 é", false),
        ] {
            assert_eq!(packet_lte(Slot::Two, sample), expected);
        }
    }

    const CARD: &str = "SIM1 READY events=7 latest=INIT_COMPLETE query=NO_CHANGE";
    const STATE: &str = "blocked=0 stop=0 finished=0 error=0 registered=8 act=33 state=2 pdn=5 t_first=3 t_cfg=4 t_up=5";

    fn radio() -> Result<RadioGeneration, EquipmentError> {
        equipment_radio(Some(CARD), || Some(STATE))
    }

    #[test]
    fn exactly_one_primary_ready_event_precedes_state() {
        assert_eq!(equipment_radio(None, || panic!()), Err(Unavailable));
        assert_eq!(equipment_radio(Some(CARD), || None), Err(Unavailable));
        for bad in [
            CARD.replace("SIM1", "SIM2"),
            format!("{CARD}\n{CARD}"),
            CARD.replace("READY ", "READY  "),
            CARD.replace("=7", "=0"),
            CARD.replace("=7", "=07"),
            CARD.replace("=7", "=4294967296"),
            CARD.replace("INIT_COMPLETE", "INIT"),
            CARD.replace("NO_CHANGE", ""),
            CARD.replace("NO_CHANGE", "OK1"),
            format!("{CARD} "),
        ] {
            assert_eq!(equipment_radio(Some(&bad), || panic!()), Err(Card));
        }
        for latest in ["READY", "INIT_COMPLETE", "PB_INIT_COMPLETE"] {
            let valid =
                format!("SIM2 ABSENT\nSIM1 READY events=4294967295 latest={latest} query=_\r\n");
            let generation = equipment_radio(Some(&valid), || Some(STATE)).unwrap();
            assert_eq!(generation.counters(), (u32::MAX, 3, 4, 5));
        }
    }

    #[test]
    fn whole_generation_is_unique_bounded_and_stable() {
        for field in STATE.split_whitespace() {
            let (key, _) = field.split_once('=').unwrap();
            for (replacement, error) in [
                ("".to_owned(), Unstable),
                (format!("{field} {field}"), BadGeneration),
                (key.to_owned(), BadGeneration),
                (format!("{key}=+1"), BadGeneration),
                (format!("{key}=4294967296"), BadGeneration),
                (format!("{key}=00000000000"), BadGeneration),
            ] {
                let state = STATE.replace(field, &replacement);
                assert_eq!(equipment_radio(Some(CARD), || Some(&state)), Err(error));
            }
        }
        for (key, replacement) in [
            ("blocked=0", "blocked=1"),
            ("stop=0", "stop=1"),
            ("finished=0", "finished=1"),
            ("error=0", "error=1"),
            ("registered=8", "registered=9"),
            ("act=33", "act=32"),
            ("state=2", "state=3"),
            ("pdn=5", "pdn=6"),
            ("t_first=3", "t_first=0"),
            ("t_cfg=4", "t_cfg=0"),
            ("t_up=5", "t_up=3"),
        ] {
            let state = STATE.replace(key, replacement);
            assert_eq!(equipment_radio(Some(CARD), || Some(&state)), Err(Unstable));
        }
        let state = STATE
            .replace("registered=8", "registered=12")
            .replace("state=2", "state=6")
            .replace("t_first=3", "t_first=4294967295")
            .replace("t_cfg=4", "t_cfg=00005");
        assert_eq!(
            equipment_radio(Some(CARD), || Some(&state))
                .unwrap()
                .counters(),
            (7, u32::MAX, 5, 5)
        );
    }

    struct Samples {
        order: String,
        boot: u64,
        mono: u64,
        generation: Result<RadioGeneration, EquipmentError>,
        terminal: Result<Terminal, EquipmentError>,
    }

    impl Samples {
        fn new() -> Self {
            Self {
                order: String::new(),
                boot: 400,
                mono: 200,
                generation: radio(),
                terminal: Ok(Terminal {
                    unchanged: true,
                    phase: 4,
                    empty: true,
                }),
            }
        }

        fn begin(&mut self) -> QuietWindow {
            let window = equipment_quiet(self).unwrap();
            assert_eq!(self.order, "rbm");
            self.boot += QuietWindow::WAIT_NS;
            self.mono += QuietWindow::WAIT_NS;
            window
        }
    }

    impl QuietSource for Samples {
        fn radio(&mut self) -> Result<RadioGeneration, EquipmentError> {
            self.order.push('r');
            self.generation
        }
        fn boot_ns(&mut self) -> u64 {
            self.order.push('b');
            self.boot
        }
        fn mono_ns(&mut self) -> u64 {
            self.order.push('m');
            self.mono
        }
        fn terminal(&mut self) -> Result<Terminal, EquipmentError> {
            self.order.push('t');
            self.terminal
        }
    }

    #[test]
    fn quiet_compares_both_clocks_before_observing_the_terminal() {
        assert_eq!(QuietWindow::WAIT_NS, 5_125_000_000);
        for (elapsed, awake, valid) in [
            (5_000_000_000, 5_000_000_001, false),
            (5_000_000_001, 5_000_000_000, false),
            (5_000_000_001, 5_000_000_001, true),
            (5_999_999_999, 5_999_999_999, true),
            (6_000_000_000, 5_999_999_999, false),
            (5_999_999_999, 6_000_000_000, false),
            (5_125_000_000, 5_225_000_000, false),
            (5_225_000_000, 5_125_000_000, false),
            (5_125_000_000, 5_224_999_999, true),
            (5_125_000_000, 8_000_000_000, false),
        ] {
            let mut s = Samples::new();
            let window = s.begin();
            s.mono = 200 + elapsed;
            s.boot = 400 + awake;
            assert_eq!(window.finish(&mut s), Ok(valid.then(|| radio().unwrap())));
            assert_eq!(s.order, if valid { "rbmmbrt" } else { "rbmmb" });
        }
        let mut s = Samples::new();
        let window = s.begin();
        s.boot = 0;
        assert_eq!(window.finish(&mut s), Ok(None));
        assert_eq!(s.order, "rbmmb");
    }

    #[test]
    fn quiet_distinguishes_first_failure_from_later_failure_and_change() {
        for error in [Card, Unavailable, BadGeneration, Unstable] {
            let mut s = Samples::new();
            s.generation = Err(error);
            assert!(equipment_quiet(&mut s).is_none());
            assert_eq!(s.order, "r");
            let mut s = Samples::new();
            let window = s.begin();
            s.generation = Err(error);
            assert_eq!(window.finish(&mut s), Err(error));
            assert_eq!(s.order, "rbmmbr");
        }
        let mut s = Samples::new();
        let window = s.begin();
        s.generation = equipment_radio(Some(CARD), || Some("t_up=9"));
        assert_eq!(window.finish(&mut s), Err(Unstable));
        let mut s = Samples::new();
        let window = s.begin();
        let changed = STATE.replace("t_up=5", "t_up=9");
        s.generation = equipment_radio(Some(CARD), || Some(&changed));
        assert_eq!(window.finish(&mut s), Ok(None));
        assert_eq!(s.order, "rbmmbr");
        for (unchanged, phase, empty) in [(false, 4, true), (true, 3, true), (true, 4, false)] {
            let mut s = Samples::new();
            let window = s.begin();
            s.terminal = Ok(Terminal {
                unchanged,
                phase,
                empty,
            });
            assert_eq!(window.finish(&mut s), Ok(None));
            assert_eq!(s.order, "rbmmbrt");
        }
        let mut s = Samples::new();
        let window = s.begin();
        s.terminal = Err(Unavailable);
        assert_eq!(window.finish(&mut s), Err(Unavailable));
    }
}
