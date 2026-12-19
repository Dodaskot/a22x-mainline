use a22x_ims_ussi::{wire::Event, Error, Registration, Transport};
use std::collections::VecDeque;

pub struct Fake {
    pub output: VecDeque<(&'static str, String)>,
    pub port: u16,
    pub server: &'static str,
    pub fail_send: bool,
    pub unavailable: bool,
    // Keep the registration snapshot readable across a loss of write permission.
    pub revoke_during_build: bool,
    pub revoke_on_finish: bool,
    revoked: bool,
    pub now: Option<u64>,
    pub domain: &'static str,
    routes: Vec<String>,
    random: u32,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            output: VecDeque::new(),
            port: 5070,
            server: "test-agreement",
            fail_send: false,
            unavailable: false,
            revoke_during_build: false,
            revoke_on_finish: false,
            revoked: false,
            now: None,
            domain: "ims.example.test",
            routes: vec!["<sip:initial.example.test;lr>".into()],
            random: 0,
        }
    }
}

impl Transport for Fake {
    fn registration(&self) -> Option<Registration<'_>> {
        (!self.unavailable).then_some(Registration {
            identity: "sip:user@example.test",
            me: "2001:db8::1",
            domain: self.domain,
            pcscf: "2001:db8::2",
            server: self.server,
            contact: "<sip:user@[2001:db8::1]:5070>",
            port: self.port,
            proxy_port: 5060,
            routes: &self.routes,
        })
    }

    fn now_ms(&self) -> Option<u64> {
        self.now
    }

    fn usable(&self) -> bool {
        !self.revoked && self.registration().is_some()
    }

    fn random(&mut self, bytes: &mut [u8]) -> Result<(), Error> {
        self.revoked |= self.revoke_during_build;
        for byte in bytes {
            self.random = self.random.wrapping_add(1);
            *byte = (self.random ^ (self.random >> 8)) as u8;
        }
        Ok(())
    }

    fn send(&mut self, message: &str) -> Result<(), Error> {
        self.output.push_back(("send", message.to_owned()));
        if std::mem::take(&mut self.fail_send) {
            return Err(Error::Unavailable);
        }
        Ok(())
    }

    fn answer(&mut self, message: &str) -> Result<(), Error> {
        self.output.push_back(("answer", message.to_owned()));
        Ok(())
    }

    fn event(&mut self, event: Event) {
        if self.revoke_on_finish && matches!(event, Event::Error { .. }) {
            self.revoked = true;
        }
        self.output.push_back(("event", event.encode()));
    }
}
