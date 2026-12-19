//! Standalone, synthetic pair to the isolated host reference capture.
//! This executable needs only the already compiled Rust libraries.
#![forbid(unsafe_code)]
use a22x_sms_receipt::{
    owner::{self, Admission, Card, Controller, Kind, Owner, Store},
    sms_uint, Capture, Error, Lease, Origin, Receipt, Shared, Token, Transfer, Unit,
};
use a22x_telephony::registration::Snapshot;
use a22x_telephony::subscription::{Binding, Slot};
use std::fmt::Debug;

#[allow(dead_code)]
#[path = "../../../native/mm-core/src/events.rs"]
mod events;
mod owner_cases;

fn token() -> Token {
    Shared::new(())
}

fn representation(name: &str) -> String {
    let lease = Shared::new(Lease {
        channel: 195,
        run_ns: 41,
        epoch: 3,
        boundary: 6,
        first: 7,
    });
    let capture = Capture {
        source: token(),
        lease: lease.clone(),
        event: 7,
        revision: 1,
        rows: vec![],
    };
    let unit = Unit {
        token: token(),
        origin: Origin {
            lease: *lease,
            count: 1,
            owner_epoch: 5,
        },
        ticket: 83,
        packet: vec![1, 2, 3, 4],
    };
    let cut = Transfer {
        receipt: Shared::new(Receipt {
            capture: Shared::new(capture.clone()),
            leases: Shared::new([None, Some(lease)]),
            owner_epoch: 5,
            markers: [None, None],
            arrivals: vec![],
            decoded: Shared::new(vec![]),
            deliveries: Default::default(),
            mask: 2,
        }),
        units: vec![Shared::new(unit.clone())],
    };
    let (value, safe): (&dyn Debug, _) = match name {
        "_SmsCapture.__repr__" => (&capture, "<private capture>"),
        "_SmsUnit.__repr__" => (&unit, "<private incoming unit>"),
        "_SmsTransfer.__repr__" => (&cut, "<private incoming cut>"),
        _ => unreachable!(),
    };
    let answer = format!("{value:?}");
    // Never print a failing representation, even for these synthetic objects.
    assert!(answer == safe && format!("{value:#?}") == safe && format!("{value:.2?}") == safe);
    answer
}

fn card(kind: &str, bus: &Token) -> Card {
    Card {
        kind: match kind {
            "local" => Kind::Local,
            "settings" => Kind::Settings,
            "auto" => Kind::AutomaticCard,
            _ => Kind::Other,
        },
        bus: bus.clone(),
        contact: bus.clone(),
        closed: false,
        active_query: false,
        selection: Some([41, 3, 7]),
        ready: Some([41, 3, 7]),
        spent: false,
    }
}
fn selected(input: &str) -> bool {
    let (kind, case) = input.split_once(':').unwrap();
    let bus = token();
    let mut line = card(kind, &bus);
    let mut key = [41, 3, 7];
    let mut boundary = 6;
    if matches!(
        case,
        "spent" | "unspent" | "run" | "epoch" | "first" | "boundary"
    ) {
        key = [
            if case == "run" { 42 } else { 41 },
            if case == "epoch" { 5 } else { 4 },
            if case == "first" { 7 } else { 9 },
        ];
        boundary = if case == "boundary" { 8 } else { key[2] };
        line.spent = case != "unspent";
    }
    line.ready = Some(key);
    match case {
        "closed" => line.closed = true,
        "contact" => line.contact = token(),
        "ready" => line.ready = None,
        "malformed" => line.selection = None,
        "zero" => line.selection = Some([0, 3, 7]),
        "sentinel" => line.selection = Some([41, u64::MAX, 7]),
        _ => (),
    }
    owner::sms_selected(&line, key, boundary, &bus)
}

fn line(input: &str) -> bool {
    let bus = token();
    let daemon = token();
    let direct = card(
        if input == "auto-direct" {
            "auto"
        } else {
            input
        },
        &bus,
    );
    if matches!(input, "local" | "settings" | "auto-direct" | "other") {
        let choice = if input == "other" {
            Owner::Other
        } else {
            Owner::Direct(&direct)
        };
        return owner::sms_line(choice, &daemon, &bus, || unreachable!()).is_some();
    }
    let mut line = card("auto", &bus);
    let mut c = Controller {
        daemon: daemon.clone(),
        flight: false,
        awake: true,
        line_type: Kind::AutomaticCard,
        interrupted: false,
        dormant: false,
        has_objects: true,
        card: line.ready,
        probe: line.ready,
        candidate: line.ready,
        fence: Some([41, 3]),
    };
    match input {
        "daemon" => c.daemon = token(),
        "flight" => c.flight = true,
        "asleep" => c.awake = false,
        "line-class" => line.kind = Kind::Settings,
        "line-type" => c.line_type = Kind::Settings,
        "bus" => line.bus = token(),
        "contact" => line.contact = token(),
        "closed" => line.closed = true,
        "interrupted" => c.interrupted = true,
        "dormant" => c.dormant = true,
        "no-card" => c.card = None,
        "no-probe" => c.probe = None,
        "no-objects" => c.has_objects = false,
        "ready" => line.ready = None,
        "candidate" => c.candidate = None,
        "fence" => c.fence = None,
        "witness" => c.probe = Some([41, 3, 6]),
        _ => (),
    }
    let sample = |events| {
        Snapshot::parse(format!(
        "version=2 run_ns=41 channel=195 boundary=6 card_event=7 cs_event=0 ps_event=0 epoch=3 events={events} status=READY cs=-1 ps=-1 cs_act=-1 ps_act=-1\n"
    ).as_bytes()).unwrap()
    };
    owner::sms_line(Owner::Automatic(&c, &line), &daemon, &bus, || {
        sample(8).follows(sample(if input == "regression" { 9 } else { 7 }))
    })
    .is_some()
}

struct Fixture<'a> {
    case: &'a str,
    calls: String,
}
impl Store for Fixture<'_> {
    fn begin(&mut self) -> Result<(), Error> {
        self.calls.push('B');
        (self.case != "begin-error").then_some(()).ok_or(Error)
    }
    fn attach_secondary_only(&mut self) -> Result<bool, Error> {
        self.calls.push('A');
        if self.case == "attach-error" {
            return Err(Error);
        }
        Ok(!matches!(self.case, "attach-false" | "foreign"))
    }
    fn refresh_running(&mut self) -> Result<bool, Error> {
        self.calls.push('R');
        if self.case == "refresh-error" {
            return Err(Error);
        }
        Ok(self.case != "stopped")
    }
    fn owns_inbox(&self) -> bool {
        matches!(self.case, "stopped" | "refresh-error" | "attach-error")
    }
    fn close(&mut self) {
        self.calls.push('C');
    }
    fn shutdown(&mut self) {
        self.calls.push('S');
    }
}

fn attach(input: &str) -> String {
    let bus = token();
    let mut line = card(
        match input {
            "auto" | "local" => input,
            _ => "settings",
        },
        &bus,
    );
    line.active_query = input == "query";
    let admission = Admission {
        per_sim: input == "per-sim",
        has_inbox: input == "busy",
        pair_required: input == "pair",
        has_generation: input == "generation",
        owns_name: input != "no-name",
        bus_open: !matches!(input, "no-bus" | "bus-closed"),
    };
    let mut store = Fixture {
        case: input,
        calls: String::new(),
    };
    let complete = !matches!(input, "missing-begin" | "missing-shutdown");
    let accepted = owner::attach_secondary_store(
        &admission,
        (input != "no-line").then_some(&line),
        complete.then_some(&mut store),
    );
    format!("{}:{}", u8::from(accepted), store.calls)
}

fn floor(case: &str) -> String {
    let (lane, cursor, raw) = owner_cases::floor_input(case);
    let owner = Binding {
        slot: Slot::ALL[lane],
        generation: 1,
    };
    let other = Binding {
        slot: Slot::ALL[1 - lane],
        generation: 1,
    };
    let mut cursors = a22x_sms_core::Cursors::default();
    cursors.bind(other, 39);
    if let Some(value) = cursor {
        cursors.bind(owner, value);
    }
    let mut reads = 0;
    let result = a22x_sms_core::sms_floor(cursors.cursor(owner), |seen| {
        assert_eq!(Some(seen), cursor);
        reads += 1;
        let mut rows = [events::Row::default(); events::MAX_ROWS];
        let count = events::select(raw, 0, events::Kind::Calls, true, &mut rows)
            .map_err(|_| a22x_telephony::Error::Protocol)?;
        Ok(rows[..count].last().map_or(0, |row| row.sequence))
    });
    assert_eq!(cursors.cursor(owner), cursor);
    assert_eq!(cursors.cursor(other), Some(39));
    assert_eq!(reads, usize::from(cursor.is_some()));
    cursors.interrupt(owner);
    assert!(!cursors.advance(owner, u32::MAX));
    let current = Binding {
        generation: 2,
        ..owner
    };
    cursors.bind(current, 0);
    cursors.interrupt(owner);
    assert!(!cursors.advance(owner, u32::MAX));
    assert!(cursors.advance(current, 2));
    assert!(!cursors.advance(current, 2) && !cursors.advance(current, 1));
    assert_eq!(cursors.cursor(current), Some(2));
    assert_eq!(cursors.cursor(other), Some(39));
    format!(
        "{}:{reads}",
        result.map_or_else(|_| "error".into(), |n| n.to_string())
    )
}

fn main() {
    owner_cases::cases(|name, input| {
        let answer = match name {
            "_sms_uint" => {
                let (value, low) = input.split_once(':').unwrap();
                sms_uint(value.parse().unwrap(), low.parse().unwrap())
            }
            "_sms_settings" => owner::sms_settings(card(input, &token()).kind),
            "_sms_selected" => selected(input),
            "_sms_line" => line(input),
            "Modemd.attach_secondary_store" => return attach(input),
            "Modemd.sms_floor" => return floor(input),
            _ => return representation(name),
        };
        u8::from(answer).to_string()
    });
}
