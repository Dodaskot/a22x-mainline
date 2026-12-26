// SPDX-License-Identifier: GPL-2.0-or-later
//! Bounded transport for the sole MM owner. All file descriptors and policy
//! decisions belong to that owner. This crate never opens an endpoint.
mod apn;
mod clock;
mod command;
mod descriptor;
mod snapshot;

pub use a22x_telephony::{
    backend::Outcome,
    subscription::{Binding, Slot},
    Error,
};
pub use apn::{apn_idle, ApnSet, AuthorizedApnSet, APN_LIMIT};
pub use clock::{clock, Clock};
pub use command::{observable_apn, Command, Control, HelpService, Networks, Power, Service, SIM_READ};
pub use snapshot::{read_source, FileName, Source};

/// Whether a command has the only form in which this crate writes it. The
/// same check runs again at every submission.
pub fn well_formed(slot: Slot, command: Command<'_>) -> bool {
    Frame::encode(slot, command).is_ok()
}

use command::Frame;
use descriptor::Lease;
use std::{
    fs::File,
    time::{Duration, Instant},
};

/// One earlier command leaves the calls node within one writer turn.
const CALLS_PATIENCE_NS: u64 = 250_000_000;
const SECONDARY_WINDOW_NS: u64 = 480_000_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delivery {
    /// Full write and successful close. The engine still needs a modem verdict.
    Written,
    /// The write was entered. No automatic replay is permitted.
    Unknown,
}

#[derive(Default)]
struct Line {
    generation: u64,
    live: bool,
}

/// One MM ownership period, one writer for both slots. MM must journal each
/// admitted attempt before dispatch and must never reconstruct an unsent job
/// from an unresolved journal record when a new owner takes over.
pub struct Io {
    lease: Lease,
    first: Option<File>,
    home_lease: Option<File>,
    lines: [Line; 2],
    last_serial: u64,
    last_boot_ns: u64,
    last_secondary_issued: u64,
    barrier: Option<(Binding, u64)>,
    apn_read: Option<Binding>,
}

impl Io {
    /// Take ownership of a dedicated regular lock file and the first command
    /// descriptor. Keep the lock across both SIM generations and interruptions.
    pub fn new(lock: File, mut command: File) -> Result<Self, Error> {
        let lease = Lease::new(lock, &mut command)?;
        Ok(Self {
            lease,
            first: Some(command),
            home_lease: None,
            lines: Default::default(),
            last_serial: 0,
            last_boot_ns: 0,
            last_secondary_issued: 0,
            barrier: None,
            apn_read: None,
        })
    }

    /// Release the held home_request_v1 descriptor once the kernel HOME
    /// transaction has been observed or abandoned.
    pub fn release_home(&mut self) {
        if let Some(file) = self.home_lease.take() {
            let _ = descriptor::close_once(file);
        }
    }

    pub fn bind(&mut self, binding: Binding) -> Result<(), Error> {
        let line = &mut self.lines[binding.slot as usize];
        if binding.generation == 0
            || binding.generation < line.generation
            || (!line.live && binding.generation == line.generation)
        {
            return Err(Error::Stale);
        }
        if binding.generation != line.generation {
            self.apn_read = None;
        }
        line.generation = binding.generation;
        line.live = true;
        Ok(())
    }

    fn require(&self, binding: Binding) -> Result<(), Error> {
        let line = &self.lines[binding.slot as usize];
        if !line.live || binding.generation != line.generation {
            return Err(Error::Stale);
        }
        Ok(())
    }

    pub fn interrupt(&mut self, binding: Binding) -> Result<(), Error> {
        self.require(binding)?;
        self.release_home();
        self.apn_read = None;
        self.lines[binding.slot as usize].live = false;
        Ok(())
    }

    pub fn read(
        &mut self,
        binding: Binding,
        class: Source,
        file: File,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        self.require(binding)?;
        if class == Source::Sim2 && binding.slot != Slot::Two {
            return Err(Error::InvalidArgs);
        }
        read_source(class, file, buf)
    }

    fn admit(
        &self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        deadline_ns: u64,
    ) -> Result<(), Error> {
        self.require(binding)?;
        if self.barrier.is_some() {
            return Err(Error::InProgress);
        }
        if serial <= self.last_serial {
            return Err(Error::Stale);
        }
        if now_ns < self.last_boot_ns {
            return Err(Error::Protocol);
        }
        if now_ns >= deadline_ns {
            return Err(Error::Timeout);
        }
        Ok(())
    }

    fn dispatch(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        bytes: &[u8],
        write: impl FnOnce(&[u8]) -> std::io::Result<usize>,
    ) -> Delivery {
        self.apn_read = None;
        self.last_serial = serial;
        self.last_boot_ns = now_ns;
        self.barrier = Some((binding, serial));
        let res = write(bytes);
        if matches!(res, Ok(size) if size == bytes.len()) {
            self.barrier = None;
            Delivery::Written
        } else {
            #[cfg(not(test))]
            eprintln!(
                "a22x-n084-io: write_once failed serial={serial} expected={} res={res:?}",
                bytes.len()
            );
            Delivery::Unknown
        }
    }

    /// The calls, HOME and SIM2 settings handlers return these codes only
    /// before they publish anything, so the request is certainly not sent.
    /// Every other failure, including EIO, stays uncertain. A busy writer is
    /// asked again with the same bytes until `patience` ends.
    fn deliver(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        bytes: &[u8],
        file: File,
        patience: Duration,
    ) -> Result<(Delivery, Option<File>), Error> {
        let started = Instant::now();
        loop {
            let written = descriptor::write_keep(&file, bytes);
            let code = written.as_ref().err().and_then(|e| e.raw_os_error());
            let busy = matches!(code, Some(libc::EBUSY | libc::EAGAIN | libc::ESTALE));
            if busy && started.elapsed() < patience {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if busy
                || matches!(
                    code,
                    Some(libc::EALREADY | libc::EINVAL | libc::EFAULT | libc::ETIMEDOUT)
                )
            {
                self.apn_read = None;
                self.last_serial = serial;
                self.last_boot_ns = now_ns;
                #[cfg(not(test))]
                eprintln!("a22x-n084-io: not sent serial={serial} code={code:?}");
                let _ = descriptor::close_once(file);
                return Err(Error::InProgress);
            }
            let sent = self.dispatch(binding, serial, now_ns, bytes, |_| written);
            return Ok((sent, Some(file)));
        }
    }

    /// A request which belongs to the card or the radio and not to one
    /// subscription. A locked card has no subscription yet. The same lease,
    /// node identity, uncertainty barrier and refusal rules apply.
    pub fn control(&mut self, mut file: File, request: Control<'_>) -> Result<Delivery, Error> {
        if self.barrier.is_some() {
            return Err(Error::InProgress);
        }
        let frame = Frame::control(request)?;
        self.lease.validate(&mut file, false)?;
        let started = Instant::now();
        loop {
            let written = descriptor::write_keep(&file, frame.bytes());
            let code = written.as_ref().err().and_then(|e| e.raw_os_error());
            let busy = matches!(code, Some(libc::EBUSY | libc::EAGAIN));
            if busy && started.elapsed() < Duration::from_nanos(CALLS_PATIENCE_NS) {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            let closed = descriptor::close_once(file).is_ok();
            return match (written, code) {
                (Ok(size), _) if size == frame.bytes().len() && closed => Ok(Delivery::Written),
                (_, Some(libc::EBUSY | libc::EAGAIN | libc::EINVAL | libc::EFAULT)) => {
                    Err(Error::InProgress)
                }
                _ => Ok(Delivery::Unknown),
            };
        }
    }

    /// Close errors after a complete write leave the delivery uncertain.
    fn deliver_once(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        bytes: &[u8],
        file: File,
        patience: Duration,
    ) -> Result<Delivery, Error> {
        let (sent, file) = self.deliver(binding, serial, now_ns, bytes, file, patience)?;
        if file.is_some_and(|f| descriptor::close_once(f).is_err()) {
            self.barrier = Some((binding, serial));
            return Ok(Delivery::Unknown);
        }
        Ok(sent)
    }

    /// Use the initial command descriptor exactly once. Serial is MM's
    /// strictly increasing I/O attempt sequence, not a D-Bus or ticket serial.
    pub fn submit(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        deadline_ns: u64,
        op: Command<'_>,
    ) -> Result<Delivery, Error> {
        self.admit(binding, serial, now_ns, deadline_ns)?;
        let profile = op.profile_on_calls();
        let frame = Frame::encode(binding.slot, op)?;
        let mut file = self.first.take().ok_or(Error::WrongState)?;
        self.lease.validate(&mut file, profile)?;
        let patience =
            Duration::from_nanos(CALLS_PATIENCE_NS.min(deadline_ns.saturating_sub(now_ns)));
        self.deliver_once(binding, serial, now_ns, frame.bytes(), file, patience)
    }

    /// Supply a fresh handle to the pinned calls inode, or to the separate
    /// home_request_v1 (HomeBegin) or sim2_settings_v1 (SecondaryQuery) node.
    /// All share admission, the serial floor and the uncertain-delivery barrier.
    pub fn submit_on(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        deadline_ns: u64,
        mut file: File,
        op: Command<'_>,
    ) -> Result<Delivery, Error> {
        self.admit(binding, serial, now_ns, deadline_ns)?;
        if let Command::HomeBegin(packet) = op {
            command::validate_home(binding.slot, now_ns, packet)?;
            self.lease.home_target(&mut file)?;
            self.release_home();
            // The kernel spends this descriptor on the first write.
            let (delivery, file) =
                self.deliver(binding, serial, now_ns, packet, file, Duration::ZERO)?;
            let Some(file) = file else {
                return Ok(delivery);
            };
            if delivery == Delivery::Written {
                // Keep home_request_v1 open until settled: kernel d17_lookup_release
                // cancels an unclaimed request immediately on close().
                self.home_lease = Some(file);
            } else {
                let _ = descriptor::close_once(file);
            }
            return Ok(delivery);
        }
        if let Command::SecondaryQuery(packet) = op {
            let issued = command::validate_secondary(binding.slot, now_ns, packet)?;
            if issued <= self.last_secondary_issued {
                return Err(Error::Stale);
            }
            self.lease.secondary_target(&mut file)?;
            self.last_secondary_issued = issued;
            // The kernel itself refuses the packet 500 ms after its issue.
            let patience = Duration::from_nanos(
                SECONDARY_WINDOW_NS.saturating_sub(now_ns.saturating_sub(issued)),
            );
            return self.deliver_once(binding, serial, now_ns, packet, file, patience);
        }
        let profile = op.profile_on_calls();
        let frame = Frame::encode(binding.slot, op)?;
        self.lease.validate(&mut file, profile)?;
        self.first = None;
        let patience =
            Duration::from_nanos(CALLS_PATIENCE_NS.min(deadline_ns.saturating_sub(now_ns)));
        self.deliver_once(binding, serial, now_ns, frame.bytes(), file, patience)
    }

    /// Only call from the durable sms_store receipt after sync and readback.
    /// The first independently verified Inbox fd pins the ACK node. Sequence
    /// zero is valid after wrap. Submit decimal ASCII with one terminal LF.
    pub fn ack_inbox(
        &mut self,
        binding: Binding,
        serial: u64,
        now_ns: u64,
        deadline_ns: u64,
        mut inbox: File,
        sequence: u32,
    ) -> Result<Delivery, Error> {
        self.admit(binding, serial, now_ns, deadline_ns)?;
        self.lease.ack_target(&mut inbox)?;
        let frame = Frame::ack(sequence);
        Ok(
            self.dispatch(binding, serial, now_ns, frame.bytes(), |bytes| {
                descriptor::write_once(inbox, bytes)
            }),
        )
    }

    /// BOOTTIME of the last entered write, for both slots. The module holds
    /// one command at a time until its own thread has taken it.
    pub fn last_write_ns(&self) -> u64 {
        self.last_boot_ns
    }

    pub fn uncertain(&self) -> Option<(Binding, u64)> {
        self.barrier
    }

    /// MM supplies an independently proven outcome for the original attempt.
    /// A slot replacement does not clear a barrier or reset the serial floor.
    pub fn reconcile(
        &mut self,
        binding: Binding,
        serial: u64,
        outcome: Outcome,
    ) -> Result<(), Error> {
        if self.barrier != Some((binding, serial)) {
            return Err(Error::Stale);
        }
        if outcome == Outcome::Unknown {
            return Err(Error::InProgress);
        }
        self.release_home();
        self.barrier = None;
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::*;
    use support::{Files, ONE, TWO};

    #[test]
    fn ambiguous_secondary_delivery_blocks_both_slots_across_rebinding() {
        let files = Files::new();
        let mut io = Io::new(files.file("owner"), files.file("calls")).unwrap();
        io.bind(ONE).unwrap();
        io.bind(TWO).unwrap();
        let words = [1_u64, 10, 4, 8, 20, 3, 0].map(u64::to_le_bytes);
        let packet: &[u8; 56] = words.as_flattened().try_into().unwrap();
        let mut writes = 0;
        // Inject a short return at the common, single-call writer boundary.
        let result = io.dispatch(TWO, 1, 20, packet, |bytes| {
            writes += 1;
            assert_eq!(bytes, packet);
            Ok(55)
        });
        assert_eq!((writes, result), (1, Delivery::Unknown));
        io.interrupt(TWO).unwrap();
        let next = Binding {
            generation: 2,
            ..TWO
        };
        io.bind(next).unwrap();
        assert_eq!(io.uncertain(), Some((TWO, 1)));
        assert_eq!(io.reconcile(next, 1, Outcome::Confirmed), Err(Error::Stale));
        assert_eq!(
            io.reconcile(TWO, 1, Outcome::Unknown),
            Err(Error::InProgress)
        );
        assert_eq!(
            io.submit(ONE, 2, 21, 22, Command::ModeGet),
            Err(Error::InProgress)
        );
        assert_eq!(
            io.submit_on(
                next,
                2,
                21,
                22,
                files.file("query"),
                Command::SecondaryQuery(packet)
            ),
            Err(Error::InProgress)
        );
        assert!(files.bytes("calls").is_empty() && files.bytes("query").is_empty());
        assert_eq!(io.uncertain(), Some((TWO, 1)));
    }

    #[test]
    fn short_interrupted_and_busy_are_single_unknown_attempts() {
        let files = Files::new();
        let mut io = Io::new(files.file("owner"), files.file("command")).unwrap();
        io.bind(ONE).unwrap();
        io.bind(TWO).unwrap();
        for (index, result) in [
            Ok(0),
            Ok(1),
            Err(libc::EINTR),
            Err(libc::EBUSY),
            Err(libc::EIO),
        ]
        .into_iter()
        .enumerate()
        {
            let serial = index as u64 + 1;
            let mut attempts = 0;
            let outcome = io.dispatch(ONE, serial, 1, b"XX", |_| {
                attempts += 1;
                result.map_err(std::io::Error::from_raw_os_error)
            });
            assert_eq!(attempts, 1);
            assert_eq!(outcome, Delivery::Unknown);
            assert_eq!(io.uncertain(), Some((ONE, serial)));
            let set = ApnSet::new(6, "example.test", false)
                .unwrap()
                .allow_session_close();
            assert_eq!(
                io.set_apn_on(ONE, serial + 1, 2, 7, files.file("apn"), set),
                Err(Error::InProgress)
            );
            assert_eq!(
                io.submit(TWO, serial + 1, 2, 7, Command::VoiceList),
                Err(Error::InProgress)
            );
            io.reconcile(ONE, serial, Outcome::Rejected).unwrap();
            assert_eq!(
                io.submit(ONE, serial, 2, 7, Command::VoiceList),
                Err(Error::Stale)
            );
        }
        assert!(files.bytes("command").is_empty());
    }
}
