//! SMS over IMS inside the one dispatcher of a line. The engine decides, the
//! ports carry, and the owner stores. No text of a message stays here.
use super::*;
use engine::Bridge;
use sms::engine::{Engine, Event as Message, Outcome as Sent, Transport};

/// Orders of the owner. No Debug: a part is private.
pub enum SmsCommand {
    /// Exactly one Settled answers this, also for a refusal.
    Submit {
        epoch: u64,
        serial: u64,
        centre: Vec<u8>,
        tpdu: Vec<u8>,
    },
    /// `saved` says that the message is on the disk.
    Stored { token: u64, saved: bool },
}

impl<P: Ports> Bridge<'_, P> {
    fn sms(&mut self, answer: bool, text: &str) -> Sent {
        if !self.ledger.unknown.is_empty() {
            return Sent::NotWritten;
        }
        match self.attempt(Source::Sms, answer, text) {
            Ok(()) => Sent::Written,
            Err(Error::Rejected | Error::TooMany) => Sent::NotWritten,
            Err(_) => Sent::Unknown,
        }
    }
}

impl<P: Ports> Transport for Bridge<'_, P> {
    fn registration(&self) -> Option<sms::message::Registration<'_>> {
        let r = self.port.registration(self.ledger.binding, self.epoch)?;
        Some(sms::message::Registration {
            identity: r.identity,
            me: r.me,
            domain: r.domain,
            pcscf: r.pcscf,
            server: r.server,
            port: r.port,
            proxy_port: r.proxy_port,
            routes: r.routes,
        })
    }
    fn random(&mut self, bytes: &mut [u8]) -> bool {
        self.port.entropy(self.ledger.binding, bytes).is_ok()
    }
    fn send(&mut self, request: &str) -> Sent {
        self.sms(false, request)
    }
    fn answer(&mut self, response: &str) -> Sent {
        self.sms(true, response)
    }
}

impl Dispatcher {
    /// What the registration owner has told the network about SMS and what
    /// the registrar kept. The owner repeats it before each turn, so that no
    /// request can come before this side knows of the offer.
    pub fn sms_line(
        &mut self,
        binding: Binding,
        declared: bool,
        line: sms::submit::Line,
    ) -> Result<(), Error> {
        self.verify(binding)?;
        self.sms.set_line(declared, line);
        Ok(())
    }

    /// Asked right before a message is handed over, never remembered.
    pub fn sms_ready(&self) -> bool {
        self.online() && self.engine_open && self.sms.path() == sms::submit::Path::Ims
    }

    fn with_sms<P: Ports, T>(
        &mut self,
        ports: &mut P,
        out: &mut Vec<Output>,
        f: impl FnOnce(&mut Engine, &mut Bridge<'_, P>, &mut Vec<Message>) -> T,
    ) -> T {
        let mut events = Vec::new();
        let mut bridge = Bridge {
            ledger: &mut self.ledger,
            epoch: self.epoch,
            now: self.now,
            online: self.online,
            port: ports,
            out,
        };
        let result = f(&mut self.sms, &mut bridge, &mut events);
        out.extend(events.into_iter().map(Output::Sms));
        result
    }

    pub(super) fn sms_command(
        &mut self,
        command: SmsCommand,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) {
        let now = self.now;
        match command {
            SmsCommand::Submit {
                epoch,
                serial,
                centre,
                tpdu,
            } => {
                if self.epoch() != Some(epoch) || !self.sms_ready() {
                    // Nothing of it has left, and nothing of it will.
                    out.push(Output::Sms(Message::Settled {
                        serial,
                        act: sms::submit::Act::FallbackNas,
                        reference: 0,
                    }));
                    return;
                }
                self.with_sms(ports, out, |e, b, events| {
                    e.submit(now, serial, &centre, &tpdu, b, events)
                });
            }
            SmsCommand::Stored { token, saved } => {
                self.with_sms(ports, out, |e, b, _| e.stored(now, token, saved, b))
            }
        }
    }

    pub(super) fn sms_packet(
        &mut self,
        text: &str,
        ports: &mut impl Ports,
        out: &mut Vec<Output>,
    ) -> bool {
        let now = self.now;
        self.with_sms(ports, out, |e, b, events| e.packet(now, text, b, events))
    }

    pub(super) fn sms_tick(&mut self, ports: &mut impl Ports, out: &mut Vec<Output>) {
        if self.sms.deadline_ns().is_some_and(|t| t <= self.now) {
            let now = self.now;
            self.with_sms(ports, out, |e, b, events| e.tick(now, b, events));
        }
    }

    pub(super) fn sms_close(&mut self, out: &mut Vec<Output>) {
        let mut events = Vec::new();
        self.sms.close(&mut events);
        out.extend(events.into_iter().map(Output::Sms));
    }
}
