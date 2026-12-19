use std::net::Ipv6Addr;

use a22x_ims_multi::{Binding, Config, Control, Delivery, Error, Media};
use a22x_telephony::subscription::Slot;

pub const SECOND: u64 = 1_000_000_000;
pub const OWNER: Binding = Binding {
    slot: Slot::One,
    generation: 1,
};

pub fn config() -> Config {
    Config {
        me: "2001:db8::1".parse().unwrap(),
        pc: 5060,
        contact: "<sip:local@example.invalid>".into(),
        server: "test-suite".into(),
        ringing_ns: 120 * SECOND,
    }
}

pub struct Fake {
    pub events: Vec<Vec<String>>,
    pub fail: String,
    pub queued: Option<(usize, String)>,
    pub loss: bool,
    pub rejected: String,
    pub playing: bool,
    pub fence: bool,
    pub now: Option<u64>,
    rng: u64,
}

impl Fake {
    pub fn new() -> Self {
        Self {
            events: vec![],
            fail: String::new(),
            queued: None,
            loss: false,
            rejected: String::new(),
            playing: true,
            fence: false,
            now: None,
            rng: 16,
        }
    }

    fn emit(&mut self, values: &[&str]) {
        self.events
            .push(values.iter().map(|value| value.to_string()).collect());
    }

    fn delivery(&mut self, kind: &str, message: &str) -> Delivery {
        self.emit(&[kind, message]);
        if self.fail == kind {
            self.fail.clear();
            Delivery::Refused
        } else if self.fail == "unknown" {
            self.fail.clear();
            Delivery::Unknown
        } else {
            Delivery::Sent
        }
    }
}

impl Control for Fake {
    fn random(&mut self) -> u64 {
        self.rng += 1;
        self.rng
    }

    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        self.emit(&["sdp", &me.to_string(), &id.to_string(), offer]);
        if self.fail == "sdp" {
            self.fail.clear();
            return Err(Error::Unsupported);
        }
        // Only a single synthetic AMR offer is used to admit waiting calls.
        Ok(format!("v=0\r\no=- {id} 1 IN IP6 {me}\r\ns=-\r\nc=IN IP6 {me}\r\nt=0 0\r\nm=audio 1234 RTP/AVP 96\r\na=rtpmap:96 AMR/8000\r\na=ptime:20\r\na=maxptime:240\r\na=sendrecv\r\n"))
    }

    fn send(&mut self, packet: &str) -> Delivery {
        self.delivery("send", packet)
    }

    fn answer(&mut self, packet: &str) -> Delivery {
        self.delivery("answer", packet)
    }

    fn replay(&mut self, packet: &str) -> Delivery {
        self.delivery("answer", packet)
    }

    fn acquire(&mut self, media: Media<'_>) -> bool {
        assert!(
            !self.playing && !self.fence,
            "two media owners or unconfirmed release"
        );
        self.playing = true;
        let incoming = if media.incoming { "1" } else { "0" };
        self.emit(&[
            "acquire",
            &media.remote.to_string(),
            &media.port.to_string(),
            media.body,
            incoming,
        ]);
        if self.fail == "advance" {
            self.fail.clear();
            self.now = Some(2 * SECOND);
        }
        if self.fail == "acquire" {
            self.fail.clear();
            return false;
        }
        self.emit(&["call", media.number, incoming]);
        true
    }

    fn release(&mut self) -> bool {
        assert!(self.playing && !self.fence, "duplicate media release");
        self.playing = false;
        self.emit(&["release"]);
        if self.fail == "release" {
            self.fail.clear();
            self.fence = true;
        }
        !self.fence
    }

    fn clear_call_list(&mut self) {
        self.emit(&["clear"]);
    }

    fn line(&mut self, line: &str) {
        assert!(!line.contains(['\n', '\r', '\0']));
        self.emit(&["line", line]);
    }

    fn idle_request(&mut self, message: &str) {
        self.emit(&["idle", message]);
    }

    fn binding_loss(&self) -> bool {
        self.loss
    }

    fn dialog_rejected(&self, identity: &str) -> bool {
        !self.rejected.is_empty() && self.rejected == identity
    }

    fn queued_cancel(&mut self, _: &str) -> Option<String> {
        let (remaining, _) = self.queued.as_mut()?;
        if *remaining == 0 {
            self.queued.take().map(|(_, packet)| packet)
        } else {
            *remaining -= 1;
            None
        }
    }

    fn now_ns(&self) -> Option<u64> {
        self.now
    }
}
