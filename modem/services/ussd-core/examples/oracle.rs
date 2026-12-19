//! Test-only synthetic corpus adapter. It neither opens any transport nor
//! implements a daemon command channel. Excluded from the MM service.
#![forbid(unsafe_code)]
use a22x_ussd_core::{
    codec::{self, Kind},
    *,
};
use std::io::{self, Read, Write};

const MS: u64 = 1_000_000;

fn dispatch(
    state: &mut State,
    owner: Binding,
    serial: u64,
    now: u64,
    req: Request<'_>,
) -> Result<Update, Error> {
    if !matches!(req, Request::Cancel) {
        state.boundary(owner, state.cursor().unwrap_or(0), (now / MS) as u32)?;
    }
    let intent = state.prepare(owner, serial, now, req)?;
    if !matches!(intent.action, Action::Cs(_)) {
        return Err(Error::Protocol);
    }
    state.check_dispatch(owner, serial, now)?;
    state.observe(
        owner,
        now,
        Event::Dispatch {
            serial,
            outcome: Outcome::Confirmed,
        },
    )
}

fn record(output: &mut Vec<u8>, bytes: &[u8]) -> Result<(), Error> {
    let length = u16::try_from(bytes.len()).map_err(|_| Error::TooMany)?;
    output.extend(length.to_le_bytes());
    output.extend(bytes);
    Ok(())
}

fn session(op: u8, slot: u8, data: &[u8]) -> Result<Vec<u8>, Error> {
    let owner = Binding {
        slot: Slot::try_from(slot)?,
        generation: 1,
    };
    let mut state = State::default();
    state.bind(owner)?;
    if op == 6 || op >= 10 {
        state.availability(
            owner,
            Availability {
                registered: true,
                worker_available: true,
                connected: true,
                act: Some(33),
                ..Default::default()
            },
        )?;
        let _ready = state.observe(
            owner,
            0,
            Event::Ussi(UssiEvent::Ready {
                cookie: 1,
                mode: Mode::Online,
            }),
        )?;
    }
    let _start = dispatch(&mut state, owner, 1, 0, Request::Initiate("*00#"))?;
    let row = |sequence, stamp_ms, kind| Event::Sec {
        sequence,
        stamp_ms,
        kind,
    };
    let update = match op {
        4 => state.observe(owner, MS, row(1, 1, Sec::Indication(data)))?,
        5 => state.observe(owner, MS, row(1, 1, Sec::Verdict(data)))?,
        6 => {
            let &[order, seq, lo, hi, now_lo, now_hi] = data else {
                return Err(Error::Protocol);
            };
            const REFUSED: Sec<'static> = Sec::Verdict(&[12, 8, 1, 36, 129]);
            const UNSUPPORTED: Sec<'static> = Sec::Indication(&[5, 15, 0]);
            let (first, second) = match order {
                0 => (REFUSED, UNSUPPORTED),
                1 => (UNSUPPORTED, REFUSED),
                2 => (REFUSED, REFUSED),
                3 => (UNSUPPORTED, UNSUPPORTED),
                _ => return Err(Error::InvalidArgs),
            };
            let _first = state.observe(owner, 10 * MS, row(1, 10, first))?;
            let stamp = u32::from(u16::from_le_bytes([lo, hi]));
            let now = u64::from(u16::from_le_bytes([now_lo, now_hi])) * MS;
            if now >= 1510 * MS {
                state.observe(owner, now, Event::Tick)?
            } else {
                state.observe(owner, now, row(u32::from(seq), stamp, second))?
            }
        }
        7 => {
            let _menu = state.observe(owner, MS, row(1, 1, Sec::Indication(&[2, 0x44, 1, 88])))?;
            let _respond = dispatch(&mut state, owner, 2, MS, Request::Respond("1"))?;
            state.observe(owner, 2 * MS, row(2, 2, Sec::Indication(data)))?
        }
        8 => dispatch(&mut state, owner, 2, MS, Request::Cancel)?,
        9 => state.observe(owner, WAIT_NS + MS, Event::Tick)?,
        10 | 11 => {
            let _first = state.observe(owner, MS, row(1, 1, Sec::Verdict(&[12, 8, 1, 36, 129])))?;
            let _last = state.observe(owner, 2 * MS, row(2, 2, Sec::Indication(&[5, 15, 0])))?;
            state.ussi_token(owner, 2)?;
            let start = state.prepare(owner, 2, 3 * MS, Request::Initiate("*00#"))?;
            if !matches!(
                start.action,
                Action::Ussi(UssiCommand::Start {
                    cookie: 1,
                    token: 2,
                    deadline_ms: 30003,
                    ..
                })
            ) {
                return Err(Error::Protocol);
            }
            state.check_dispatch(owner, 2, 3 * MS)?;
            let _sent = state.observe(
                owner,
                3 * MS,
                Event::Dispatch {
                    serial: 2,
                    outcome: Outcome::Confirmed,
                },
            )?;
            if op == 11 {
                let _menu = state.observe(
                    owner,
                    4 * MS,
                    Event::Ussi(UssiEvent::Need {
                        token: 2,
                        text: "Menu".into(),
                    }),
                )?;
                let answer = state.prepare(owner, 3, 5 * MS, Request::Respond("Так"))?;
                if !matches!(
                    answer.action,
                    Action::Ussi(UssiCommand::Reply {
                        cookie: 1,
                        token: 2,
                        deadline_ms: 30005,
                        ..
                    })
                ) {
                    return Err(Error::Protocol);
                }
                state.check_dispatch(owner, 3, 5 * MS)?;
                let _sent = state.observe(
                    owner,
                    5 * MS,
                    Event::Dispatch {
                        serial: 3,
                        outcome: Outcome::Confirmed,
                    },
                )?;
            }
            let (&code, payload) = data.split_first().ok_or(Error::InvalidArgs)?;
            let text = std::str::from_utf8(payload)
                .map_err(|_| Error::InvalidArgs)?
                .to_owned();
            let token = 2;
            let event = match code {
                0 => UssiEvent::Need { token, text },
                1 => UssiEvent::Result { token, text },
                2 => UssiEvent::Invalid { token },
                3..=13 => UssiEvent::Error {
                    token,
                    reason: [
                        Reason::Busy,
                        Reason::Cancelled,
                        Reason::Expired,
                        Reason::Protocol,
                        Reason::Failed,
                        Reason::Unsupported,
                        Reason::Lost,
                        Reason::Network(1),
                        Reason::Network(2),
                        Reason::Network(3),
                        Reason::Network(4),
                    ][usize::from(code - 3)],
                },
                _ => return Err(Error::InvalidArgs),
            };
            state.observe(owner, 6 * MS, Event::Ussi(event))?
        }
        _ => return Err(Error::InvalidArgs),
    };
    let props = state.properties(owner.slot);
    let mut bytes = vec![props.state.mm() as u8, u8::from(state.ussi_selected())];
    record(&mut bytes, props.network_request.as_bytes())?;
    record(&mut bytes, props.network_notification.as_bytes())?;
    if op >= 10 {
        bytes.push(u8::from(update.cleanup.is_some()));
    }
    match update.completed {
        None => bytes.push(b'P'),
        Some(reply) => match reply.result {
            Ok(text) => {
                bytes.push(b'O');
                bytes.extend(text.bytes());
            }
            Err(reason) => {
                bytes.push(b'E');
                bytes.extend(reason.message().bytes());
            }
        },
    }
    Ok(bytes)
}

fn compare() -> Result<(), ()> {
    let mut input = io::stdin().lock();
    let mut output = io::BufWriter::new(io::stdout().lock());
    let mut data = [0u8; 1024];
    let mut header = [0u8; 4];
    while input.read(&mut header[..1]).map_err(|_| ())? != 0 {
        input.read_exact(&mut header[1..]).map_err(|_| ())?;
        let [op, param, low, high] = header;
        let length = usize::from(u16::from_le_bytes([low, high]));
        let payload = data.get_mut(..length).ok_or(())?;
        input.read_exact(payload).map_err(|_| ())?;
        let result = match op {
            0 => codec::text(param, payload).map(String::into_bytes),
            1..=3 => {
                let kind = match op {
                    1 => Kind::Initiate,
                    2 => Kind::Respond,
                    _ => Kind::Cancel,
                };
                codec::frame(kind, std::str::from_utf8(payload).map_err(|_| ())?)
                    .map(|frame| frame.to_vec())
            }
            4..=11 => session(op, param, payload),
            _ => return Err(()),
        };
        match result {
            Ok(bytes) => {
                output
                    .write_all(&u16::try_from(bytes.len()).map_err(|_| ())?.to_le_bytes())
                    .map_err(|_| ())?;
                output.write_all(&bytes).map_err(|_| ())?;
            }
            Err(Error::InvalidArgs) if op <= 3 => {
                output.write_all(&u16::MAX.to_le_bytes()).map_err(|_| ())?
            }
            Err(_) => return Err(()),
        }
    }
    output.flush().map_err(|_| ())
}

fn bench() -> Result<(), ()> {
    let mut state = State::default();
    let owner = Binding {
        slot: Slot::One,
        generation: 1,
    };
    state.bind(owner).map_err(|_| ())?;
    let mut checksum = 0u64;
    let iterations = 100_000u32;
    for sequence in 1..=iterations {
        let now = u64::from(sequence) * MS;
        let _start = dispatch(
            &mut state,
            owner,
            u64::from(sequence),
            now,
            Request::Initiate(std::hint::black_box("*00#")),
        )
        .map_err(|_| ())?;
        let kind = Sec::Indication(std::hint::black_box(&[1, 15, 3, 65, 66, 67]));
        let update = state
            .observe(
                owner,
                now,
                Event::Sec {
                    sequence,
                    stamp_ms: sequence,
                    kind,
                },
            )
            .map_err(|_| ())?;
        checksum += update.completed.ok_or(())?.result.map_err(|_| ())?.len() as u64;
    }
    println!(
        "iterations={iterations} checksum={checksum} state_bytes={}",
        std::mem::size_of::<State>()
    );
    Ok(())
}

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        Some("--compare-v1") => compare(),
        Some("--bench") => bench(),
        _ => Err(()),
    };
    if result.is_err() {
        std::process::exit(2);
    }
}
