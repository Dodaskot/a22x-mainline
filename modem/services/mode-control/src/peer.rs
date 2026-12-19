// SPDX-License-Identifier: GPL-2.0-or-later
//! Connected local datagrams only. There are no command paths, subscriber
//! arguments, sockets to discover, environment options, or fallback writers.
use crate::{packet, run, Port, Snapshot, Submit};
use a22x_n084_io::clock;
use std::{
    io,
    os::{fd::AsFd, unix::net::UnixDatagram},
    process::ExitCode,
    time::Duration,
};

struct Peer {
    socket: UnixDatagram,
    settling_nr: bool,
    validated: Vec<u8>,
}

impl Peer {
    fn request(&self, data: &[u8], until: u64) -> Option<Vec<u8>> {
        let started = clock().ok()?.boot_ns;
        if started >= until || self.socket.send(data).ok()? != data.len() {
            return None;
        }
        let budget = until.checked_sub(clock().ok()?.boot_ns)?.min(800_000_000);
        self.socket
            .set_read_timeout(Some(Duration::from_nanos(budget)))
            .ok()?;
        let mut buf = [0; packet::MAX_PACKET + 1];
        let count = self.socket.recv(&mut buf).ok()?;
        if count == 0 || count > packet::MAX_PACKET || clock().ok()?.boot_ns >= until {
            return None;
        }
        Some(buf[..count].to_vec())
    }
}

impl Port for Peer {
    fn read(&mut self, until: u64) -> Option<Snapshot> {
        // Budget a bounded passive wait for the data SIM's registration
        // transition. The existing per-proof freshness deadline still wins.
        let (budget, polls) = if self.settling_nr {
            (2_000_000_000, 112)
        } else {
            (400_000_000, 15)
        };
        let available = until.min(clock().ok()?.boot_ns.checked_add(budget)?);
        // Only a passive read can be temporarily unavailable. There is no
        // repeated action on EAGAIN from the command endpoint or lost input.
        for _ in 0..polls {
            let frame = self.request(b"cut\n", available)?;
            if frame == b"later\n" {
                self.delay(available)?;
            } else {
                let t = clock().ok()?;
                if t.boot_ns >= until {
                    return None;
                }
                let cut = packet::decode(&frame, t.boot_ns, t.monotonic_ns)?;
                self.validated = frame;
                return Some(cut);
            }
        }
        None
    }

    fn send(&mut self, intent: Submit, until: u64) -> Option<()> {
        let last = std::mem::take(&mut self.validated);
        let mut sent = self.request(packet::command(&intent, until).as_bytes(), until)?;
        if sent.starts_with(b"mode1 ") {
            // The dispatcher has retained one unsent GET under its original
            // deadline. A release only consumes that retained intent.
            let t = clock().ok()?;
            let grant = packet::release_get(&intent, &last, &sent, t.boot_ns, t.monotonic_ns)?;
            sent = self.request(grant.as_bytes(), until)?;
        }
        if sent != b"submitted\n" {
            return None;
        }
        self.settling_nr = intent.ordinal == 6 && intent.action == crate::Action::AllowNr;
        Some(())
    }

    fn delay(&mut self, until: u64) -> Option<()> {
        if clock().ok()?.boot_ns.checked_add(15_000_000)? >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(15));
        Some(())
    }
}

fn communicate() -> Option<()> {
    let input = io::stdin().as_fd().try_clone_to_owned().ok()?;
    let sock = UnixDatagram::from(input);
    sock.peer_addr().ok()?;
    sock.set_write_timeout(Some(Duration::from_millis(200)))
        .ok()?;
    let mut peer = Peer {
        socket: sock,
        settling_nr: false,
        validated: Vec::new(),
    };
    let deadline = clock().ok()?.boot_ns.checked_add(15_000_000_000)?;
    let result = run(&mut peer, deadline);
    let output = packet::terminal(result);
    let size = peer.socket.send(output.as_bytes()).ok()?;
    (size == output.len() && output.starts_with("verified ")).then_some(())
}

/// Run the single authorized owner channel inherited as the standard input.
pub fn serve() -> ExitCode {
    if communicate().is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
