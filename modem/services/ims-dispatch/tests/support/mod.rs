//! All values here are non-routable synthetic fixtures.
use a22x_ims_dispatch::*;
use client::{Action, Event, EventKind, Kind, Session, SECOND};
use std::net::Ipv6Addr;
use std::sync::Arc;
pub const LOCAL: &str = "2001:db8::1";
pub const PEER: &str = "2001:db8::2";
pub const CONTACT: &str = "<sip:test@[2001:db8::1]:5080>";
pub const AOR: &str = "sip:test@ims.invalid";

pub fn session() -> Session {
    Session::new(LOCAL.parse().unwrap(), PEER.parse().unwrap(), None).unwrap()
}
pub fn profile(binding: Binding) -> Arc<cp::Profile> {
    let templates = cp::Templates {
        call_info: "fa<local>bb",
        codec: &"ac".repeat(32),
        codec_nb: &"bc".repeat(32),
        dtmf: "000102030405",
        rtcp: "000091050000db010000aa",
        rtcp_mt: "0033445566778899aabbff",
        media_reset: &format!("00{}<mno>", "11".repeat(44)),
        media_tail: "0a<mno>",
        media_end: &format!("00{}<mno>", "22".repeat(44)),
    };
    Arc::new(cp::Profile::from_hex(binding, templates, None, &[]).unwrap())
}
pub fn register(start: &str, seq: u32, fields: &str) -> String {
    format!("{start}\r\nVia: SIP/2.0/UDP [{LOCAL}]:5080;branch=z9hG4bK{seq}\r\nCall-ID: register@ims.invalid\r\nCSeq: {seq} REGISTER\r\n{fields}Content-Length: 0\r\n\r\n")
}
pub fn metadata(seq: u32, expires: u32) -> String {
    register(
        "REGISTER sip:ims.invalid SIP/2.0",
        seq,
        &format!("Contact: {CONTACT}\r\nExpires: {expires}\r\n"),
    )
}
pub fn final_packet(seq: u32, seconds: u32) -> String {
    register(
        "SIP/2.0 200 OK",
        seq,
        &format!("P-Associated-URI: <{AOR}>\r\nContact: {CONTACT};expires={seconds}\r\n"),
    )
}
pub fn response(ticket: Ticket, path: u64, message: &str) -> Input<'_> {
    Input::Response {
        ticket,
        response: Response {
            path,
            message,
            peer: PEER.parse().unwrap(),
            contact: CONTACT,
            desired: Some(3600),
        },
    }
}
pub fn event(binding: Binding, kind: EventKind) -> Input<'static> {
    Input::Worker(Event {
        binding,
        serial: None,
        kind,
    })
}
pub fn record(i: &cp::Intent, seq: u64, accept: bool) -> String {
    let code = if accept { "0080" } else { "0001" };
    format!(
        "{seq} test ipc{} 8001/2 {:04x}03{code}",
        i.binding.slot.number() - 1,
        i.command as u16
    )
}

pub struct Fake {
    pub owner: Binding,
    pub inline: Vec<(Key, Source, bool, String)>,
    pub verdict: Outcome,
    pub acquired: usize,
    pub released: usize,
    pub mode: bool,
    pub version: u64,
    pub discarded: Vec<u64>,
    /// Use the queued group instead of the synchronous callbacks below.
    pub queued: Option<Arc<cp::Profile>>,
}
impl Fake {
    pub fn new(owner: Binding) -> Self {
        Self {
            owner,
            inline: Vec::new(),
            verdict: Outcome::Confirmed,
            acquired: 0,
            released: 0,
            mode: true,
            version: 2,
            discarded: Vec::new(),
            queued: None,
        }
    }
}
impl Ports for Fake {
    fn endpoint(&self, owner: Binding, epoch: u64) -> Option<reg_event::Endpoint<'_>> {
        assert_eq!(owner, self.owner);
        assert!(epoch > 0);
        Some(reg_event::Endpoint {
            me: LOCAL,
            ps: 5080,
            routes: &[],
            server: "",
        })
    }
    fn registration(&self, owner: Binding, _: u64) -> Option<ussi::Registration<'_>> {
        assert_eq!(owner, self.owner);
        Some(ussi::Registration {
            identity: AOR,
            me: LOCAL,
            domain: "ims.invalid",
            pcscf: PEER,
            server: "synthetic",
            contact: CONTACT,
            port: 5080,
            proxy_port: 5081,
            routes: &[],
        })
    }
    fn entropy(&mut self, owner: Binding, dest: &mut [u8]) -> Result<(), Error> {
        assert_eq!(owner, self.owner);
        dest.fill(8);
        Ok(())
    }
    fn ussi_policy(&mut self, owner: Binding, _: u64) -> Option<(u64, ussi::wire::Mode)> {
        assert_eq!(owner, self.owner);
        self.mode.then_some((9, ussi::wire::Mode::Online))
    }
    fn inline(&mut self, key: Key, source: Source, answer: bool, packet: &str) -> Outcome {
        assert_eq!(key.binding, self.owner);
        assert!(!self.inline.iter().any(|(old, ..)| *old == key));
        self.inline.push((key, source, answer, packet.into()));
        self.verdict
    }
    fn outgoing(
        &mut self,
        owner: Binding,
        _: u64,
        dialog: u64,
        number: &str,
        multi: bool,
    ) -> Result<mo::Config, Error> {
        assert_eq!(owner, self.owner);
        Ok(mo::Config {
            session: adapters::outgoing::Session {
                me: LOCAL.parse().unwrap(),
                pcscf: PEER.parse().unwrap(),
                port: 5080,
                proxy_port: 5081,
                routes: vec![],
                identity: AOR.into(),
                contact: CONTACT.into(),
                server: "synthetic".into(),
                pani: None,
                rtp_port: cp::RTP,
                sdp_id: 1,
                call_id: dialog + 3,
                from_tag: 5,
                fresh_branch: || 7,
            },
            normalized: number.starts_with('+').then(|| number.into()),
            policy: adapters::sip::VoicePolicy::default(),
            multi,
            profile: self.queued.clone().unwrap_or_else(|| profile(owner)),
        })
    }
    fn group_queued(
        &mut self,
        owner: Binding,
        _: u64,
        _: u64,
        last_serial: u64,
    ) -> Result<group::queued::Config, Error> {
        let profile = self.queued.clone().ok_or(Error::Unsupported)?;
        let group::Config { path, .. } = self.group_config(owner, 0, 0, last_serial)?;
        Ok(group::queued::Config {
            path,
            server_port: 5082,
            last_serial,
            profile,
            fresh: || 7,
        })
    }
    fn group_outgoing(
        &mut self,
        owner: Binding,
        epoch: u64,
        dialog: u64,
        number: &str,
    ) -> Result<mo::Config, Error> {
        // Another Call-ID than the first call of this dialog.
        self.outgoing(owner, epoch, dialog + 100, number, true)
    }
    fn outgoing_sdp_version(&self, owner: Binding, epoch: u64, dialog: u64) -> u64 {
        assert_eq!(owner, self.owner);
        assert!(epoch > 0 && dialog > 0);
        self.version
    }
    fn voice_setup_failed(&mut self, owner: Binding, epoch: u64, dialog: u64) {
        assert_eq!(owner, self.owner);
        assert!(epoch > 0);
        self.discarded.push(dialog);
    }
    fn incoming(
        &mut self,
        owner: Binding,
        _: u64,
        _: u64,
        invite: String,
        multi: bool,
    ) -> Result<mt::Config, Error> {
        assert_eq!(owner, self.owner);
        Ok(mt::Config {
            incoming: adapters::incoming::Config {
                owner,
                session: adapters::incoming_sdp::Session {
                    me: LOCAL.parse().unwrap(),
                    sdp_id: 7,
                    sdp_ver: 1,
                },
                tag: "localtag".into(),
                contact: CONTACT.into(),
                ringing_secs: 120,
                multi,
            },
            invite,
            profile: profile(owner),
            pc: 5080,
            security_verify: "synthetic".into(),
            bye_branch: 8,
            bye_cseq: 90,
        })
    }
    fn group_config(
        &mut self,
        owner: Binding,
        _: u64,
        _: u64,
        last_serial: u64,
    ) -> Result<group::Config, Error> {
        assert_eq!(owner, self.owner);
        Ok(group::Config {
            path: multi::Config {
                me: LOCAL.parse().unwrap(),
                pc: 5080,
                contact: CONTACT.into(),
                server: "synthetic".into(),
                ringing_ns: 120 * SECOND,
            },
            last_serial,
        })
    }
    fn group(&mut self, owner: Binding, _: u64, _: u64) -> Option<&mut dyn multi::Control> {
        assert_eq!(owner, self.owner);
        Some(self)
    }
}
impl multi::Control for Fake {
    fn random(&mut self) -> u64 {
        8
    }
    fn answer_sdp(&mut self, me: Ipv6Addr, id: u64, offer: &str) -> Result<String, Error> {
        adapters::voice::answer_sdp(me, id, offer)
    }
    fn send(&mut self, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn answer(&mut self, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn replay(&mut self, _: &str) -> multi::Delivery {
        multi::Delivery::Sent
    }
    fn acquire(&mut self, _: multi::Media<'_>) -> bool {
        self.acquired += 1;
        true
    }
    fn release(&mut self) -> bool {
        self.released += 1;
        true
    }
    fn clear_call_list(&mut self) {}
    fn line(&mut self, _: &str) {
        panic!("group must capture lines")
    }
    fn idle_request(&mut self, _: &str) {
        panic!("group must capture idle")
    }
    fn binding_loss(&self) -> bool {
        false
    }
    fn dialog_rejected(&self, _: &str) -> bool {
        false
    }
    fn queued_cancel(&mut self, _: &str) -> Option<String> {
        None
    }
}

pub struct Test {
    pub binding: Binding,
    pub d: Dispatcher,
    pub now: u64,
    pub port: Fake,
    pub seq: u64,
}
impl Test {
    pub fn new(binding: Binding) -> Self {
        Self {
            binding,
            d: Dispatcher::new(binding).unwrap(),
            now: 0,
            port: Fake::new(binding),
            seq: 1,
        }
    }
    pub fn take(&mut self, input: Input<'_>) -> Vec<Output> {
        self.d
            .step(self.binding, self.now, 5000, input, &mut self.port)
            .unwrap()
    }
    pub fn worker(&mut self, kind: EventKind) -> Vec<Output> {
        self.take(event(self.binding, kind))
    }
    pub fn action(&mut self, a: Action) -> Vec<Output> {
        self.worker(EventKind::Registration(a))
    }
    pub fn ticket(&self, serial: u64, kind: Kind) -> Ticket {
        Ticket {
            owner: self.binding,
            serial,
            kind,
        }
    }
    pub fn ready(&mut self) {
        assert!(matches!(
            self.worker(EventKind::Ready).as_slice(),
            [Output::Publish(_)]
        ))
    }
    pub fn exchange(&mut self) -> Key {
        let t = self.ticket(1, Kind::Initial);
        let v = self.action(Action::Exchange {
            ticket: t,
            session: session(),
            requested: 7200,
            deadline_ns: self.now + 60 * SECOND,
        });
        let [Output::Prepare { key, .. }] = v.as_slice() else {
            panic!("prepare")
        };
        *key
    }
    pub fn begin(&mut self) -> Key {
        let key = self.exchange();
        let v = self.take(Input::Begin {
            key,
            paths: &[1],
            metadata: &metadata(1, 7200),
        });
        let [Output::Send {
            key,
            transmission:
                Transmission::Registration {
                    attempt: 1,
                    path: 1,
                    ..
                },
            ..
        }] = v.as_slice()
        else {
            panic!("offer")
        };
        *key
    }
    pub fn grant(&mut self) {
        let g = self.grant_with(&final_packet(2, 600));
        assert!(g.lifetime == 600 && g.subscribe && g.sole_aor);
    }
    pub fn grant_with(&mut self, response_packet: &str) -> client::Grant {
        let key = self.begin();
        let ticket = self.ticket(1, Kind::Initial);
        assert!(self
            .take(Input::Delivery {
                key,
                outcome: Outcome::Confirmed
            })
            .is_empty());
        let v = self.take(response(
            ticket,
            1,
            &register("SIP/2.0 401 Challenge", 1, ""),
        ));
        let [Output::Protected { key, .. }] = v.as_slice() else {
            panic!("handoff")
        };
        let v = self.take(Input::Protected {
            key: *key,
            path: 2,
            metadata: &metadata(2, 7200),
        });
        let [Output::Send { key, .. }] = v.as_slice() else {
            panic!("second leg")
        };
        self.take(Input::Delivery {
            key: *key,
            outcome: Outcome::Confirmed,
        });
        let v = self.take(response(ticket, 2, response_packet));
        let [Output::Observe {
            value:
                Feedback::Complete {
                    result: client::ResultOf::Granted(g),
                    ..
                },
            ..
        }] = v.as_slice()
        else {
            panic!("grant")
        };
        *g
    }
    pub fn accept(&mut self, intent: cp::Intent) -> Vec<Output> {
        let token = intent.token;
        let v = self.take(Input::Cp(cp::Event::Sent {
            token,
            before_seq: self.seq,
        }));
        match intent.wait {
            cp::Wait::Immediate => v,
            cp::Wait::Delay => {
                assert!(v.is_empty());
                self.now += 50_000_000;
                self.take(Input::Tick)
            }
            cp::Wait::Verdict { .. } => {
                assert!(v.is_empty());
                self.seq += 1;
                self.take(Input::Cp(cp::Event::Record {
                    token,
                    line: &record(&intent, self.seq, true),
                }))
            }
        }
    }
    pub fn cp(&mut self) -> Vec<Output> {
        let mut v = self.take(Input::Tick);
        for _ in 0..10 {
            if !matches!(v.as_slice(), [Output::Cp(_)]) {
                return v;
            }
            let Output::Cp(i) = v.pop().unwrap() else {
                unreachable!()
            };
            v = self.accept(i)
        }
        panic!("no terminal CP receipt")
    }
    pub fn online(&mut self) {
        self.ready();
        self.grant();
        self.confirm();
    }
    pub fn confirm(&mut self) {
        let ticket = self.ticket(2, Kind::Confirm);
        self.action(Action::Confirm {
            ticket,
            deadline_ns: self.now + 10 * SECOND,
        });
        let v = self.cp();
        assert!(v.iter().any(|o| matches!(
            o,
            Output::Observe {
                value: Feedback::Complete {
                    result: client::ResultOf::Confirmed,
                    ..
                },
                ..
            }
        )));
        let v = self.action(Action::Registered { epoch: 1 });
        assert!(matches!(
            v.as_slice(),
            [Output::Observe {
                value: Feedback::Ussi {
                    event: client::WireUssi::Ready { cookie: 9, .. },
                    ..
                },
                ..
            }]
        ));
        assert!(self.d.online());
    }
}
