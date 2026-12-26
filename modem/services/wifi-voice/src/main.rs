// SPDX-License-Identifier: GPL-2.0-or-later
//! usage: a22x-wifi-voice SOCKET
//!
//! Connects to the modem service, says which codecs this session has, and
//! then carries the sound of every call which the service names.
use a22x_ims_rtp::{
    amr::Codec,
    stream::{Settings, Way},
};
use a22x_wifi_voice::{
    call::{Call, Parts},
    codec::{kits, Kit},
    link::{connect, parse, receive, say, Order},
    ring::{self, Ring},
    route::{Router, Session, PACE},
    sound::{Desk, Server},
};
use std::{
    io::{self, ErrorKind},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::net::UnixDatagram,
    },
    process::ExitCode,
    sync::{mpsc::channel, Arc},
    time::Duration,
};

const HEALTH_MS: i32 = 1000;

fn begin(
    kits: &[Kit],
    settings: Settings,
    way: Way,
    sockets: Vec<UnixDatagram>,
    desk: &Arc<Desk>,
) -> Result<Call, &'static str> {
    let kit = kits.iter().find(|k| k.codec == settings.format.codec);
    let kit = kit.ok_or("codec")?.clone();
    let [media, reports] = <[UnixDatagram; 2]>::try_from(sockets).map_err(|_| "sockets")?;
    let parts = Parts {
        desk: desk.clone(),
        kit,
        media,
        reports,
    };
    Call::start(settings, way, parts).map_err(|_| "start")
}

fn serve(service: OwnedFd, kits: &[Kit]) -> io::Result<()> {
    let service = Arc::new(service);
    let sounds = Server::open().ok_or(ErrorKind::NotFound)?;
    let desk = Arc::new(Desk::new(Box::new(sounds)));
    // A change of the devices takes its time, and the call goes on.
    let (route, targets) = channel();
    let line = service.clone();
    let say_route = move |number: u64, word: &str| {
        // Without the service there is no call either.
        let _ = say(&line, &format!("route {number} {word}"));
    };
    let router = Router::new(Session, desk.clone(), say_route, PACE);
    std::thread::Builder::new()
        .name("route".into())
        .spawn(move || router.run(&targets))?;
    let service = &*service;
    let names: Vec<&str> = kits
        .iter()
        .map(|k| match k.codec {
            Codec::Wide => "amrwb",
            Codec::Narrow => "amr",
        })
        .collect();
    say(service, &format!("ready 1 codecs={}", names.join(",")))?;
    let mut call: Option<Call> = None;
    let mut ring: Option<Ring> = None;
    loop {
        let mut wait = libc::pollfd {
            fd: service.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let time = if call.is_some() { HEALTH_MS } else { -1 };
        // SAFETY: one valid entry.
        let ready = unsafe { libc::poll(&mut wait, 1, time) };
        if ready == 0 {
            if let Some(h) = call.as_ref().map(Call::health) {
                let c = h.counts;
                let text = format!(
                    "health played={} lost={} late={} silence={} dead={} bye={} deaf={}",
                    c.played,
                    c.lost,
                    c.late,
                    h.silence.0,
                    h.silence.1,
                    u8::from(h.farewell),
                    u8::from(h.deaf),
                );
                say(service, &text)?;
            }
            continue;
        }
        let (line, sockets) = match receive(service) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            other => other?,
        };
        if line.is_empty() {
            return Ok(());
        }
        let Some(order) = parse(&line) else {
            // Both sides come from one package. Do not guess.
            return Err(ErrorKind::InvalidData.into());
        };
        match order {
            Order::Start(settings, way) => {
                // The old one frees the microphone first.
                drop((ring.take(), call.take()));
                match begin(kits, *settings, way, sockets, &desk) {
                    Ok(new) => {
                        call = Some(new);
                        say(service, "started")?;
                    }
                    Err(why) => say(service, &format!("failed {why}"))?,
                }
            }
            Order::Stop => {
                drop((ring.take(), call.take()));
                say(service, "stopped")?;
            }
            // Without a call it has just ended here.
            Order::Way(way) => {
                call.iter().for_each(|c| c.turn(way));
            }
            Order::Mute(muted) => {
                call.iter().for_each(|c| c.mute(muted));
            }
            // The network's own tone comes with the media.
            Order::Ring(on) => {
                ring = (on && call.is_none())
                    .then(|| Ring::start(desk.speaker(ring::RATE)?))
                    .flatten();
            }
            Order::Route(target) => {
                let _ = route.send(target);
            }
            Order::Key(key) => {
                if call.as_ref().is_some_and(|c| !c.press(key)) {
                    say(service, "failed key")?;
                }
            }
        }
    }
}

/// The modem service may start later than the session, or without this part.
fn wait<T>(mut connect: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match connect() {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {
                std::thread::sleep(Duration::from_secs(3));
            }
            other => return other,
        }
    }
}

fn main() -> ExitCode {
    let mut words = std::env::args_os().skip(1);
    let (Some(path), None) = (words.next(), words.next()) else {
        eprintln!("usage: a22x-wifi-voice SOCKET");
        return ExitCode::from(2);
    };
    // The session chooses the devices of a phone call by this role.
    std::env::set_var("PULSE_PROP", "media.role=phone");
    let result = wait(|| connect(path.as_ref())).and_then(|service| serve(service, &kits()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("a22x-wifi-voice: {e}");
            ExitCode::FAILURE
        }
    }
}
