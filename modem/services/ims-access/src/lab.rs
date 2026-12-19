// SPDX-License-Identifier: GPL-2.0-or-later
//! A registrar with its own ESP and a SIM, in memory. Only for tests of the
//! service which embeds this crate. Never part of a service build.
use crate::{
    digest::Digest,
    esp::{self, Esp, Integrity, Payload, UDP},
    hash::base64_encode,
    sip, Entropy, EquipmentError, Error, Fault, Modem, Net, Opening, Query, RadioGeneration,
    Receipt, Reply, Result, Sensitive, Socket,
};
use std::{
    cell::RefCell,
    io::{self, ErrorKind},
    net::Ipv6Addr,
    os::{
        fd::{AsRawFd, RawFd},
        unix::net::UnixDatagram,
    },
    rc::Rc,
};

const RES: &[u8; 8] = b"LAB-RES1";

struct Wire(UnixDatagram);

impl Socket for Wire {
    fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
    fn recv(&mut self, buffer: &mut [u8]) -> io::Result<Option<usize>> {
        match self.0.recv(buffer) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            other => other.map(Some),
        }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.send(bytes).map(drop)
    }
}

#[derive(Default)]
struct Ends {
    offer: Option<(Ipv6Addr, Ipv6Addr, UnixDatagram)>,
    esp: Option<(Ipv6Addr, Ipv6Addr, UnixDatagram)>,
}

struct Network(Rc<RefCell<Ends>>);

fn pair() -> io::Result<(Box<dyn Socket>, UnixDatagram)> {
    let (a, b) = UnixDatagram::pair()?;
    a.set_nonblocking(true)?;
    b.set_nonblocking(true)?;
    Ok((Box::new(Wire(a)), b))
}

impl Net for Network {
    fn offer(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        let (a, b) = pair()?;
        self.0.borrow_mut().offer = Some((local, peer, b));
        Ok(a)
    }
    fn esp(&mut self, local: Ipv6Addr, peer: Ipv6Addr) -> io::Result<Box<dyn Socket>> {
        let (a, b) = pair()?;
        self.0.borrow_mut().esp = Some((local, peer, b));
        Ok(a)
    }
    fn stream(&mut self, _: Ipv6Addr, _: Ipv6Addr, _: u16) -> io::Result<Box<dyn Opening>> {
        Err(ErrorKind::Unsupported.into())
    }
}

struct Guard {
    esp: Esp,
    spi_s: u32,
    spi_c: u32,
    port_c: u16,
    nonce: String,
}

/// Accepts exactly the credentials of [`SimCard`]. Every wrong digest, SPI
/// or port is a panic, because the test has nothing else to learn then.
pub struct Registrar {
    ends: Rc<RefCell<Ends>>,
    guards: Vec<Guard>,
    challenges: u8,
    pub lifetime: u32,
    /// Answer the next protected REGISTER with this status instead.
    pub refuse: Option<u16>,
    /// Drop this many requests of any kind first.
    pub lose: u32,
    /// Method or REGISTER expiry of everything which was accepted.
    pub log: Vec<String>,
    /// Requests without REGISTER, as they were received.
    pub requests: Vec<String>,
}

fn field(text: &str, name: &str) -> u32 {
    let at = text.find(name).expect("offer field") + name.len();
    let value = text[at..].split(';').next().unwrap_or_default();
    value.parse().expect("offer number")
}

fn reply(request: &str, status: &str, extra: &str) -> String {
    let h = |n| sip::header(request, n);
    let tag = if h("To").contains("tag=") {
        ""
    } else {
        ";tag=lab"
    };
    format!(
        "SIP/2.0 {status}\r\nVia: {}\r\nFrom: {}\r\nTo: {}{tag}\r\nCall-ID: {}\r\nCSeq: {}\r\n\
         {extra}Content-Length: 0\r\n\r\n",
        h("Via"),
        h("From"),
        h("To"),
        h("Call-ID"),
        h("CSeq")
    )
}

impl Registrar {
    pub fn new(lifetime: u32) -> (Self, Box<dyn Net>) {
        let ends = Rc::new(RefCell::new(Ends::default()));
        let net = Box::new(Network(ends.clone()));
        let this = Self {
            ends,
            guards: Vec::new(),
            challenges: 0,
            lifetime,
            refuse: None,
            lose: 0,
            log: Vec::new(),
            requests: Vec::new(),
        };
        (this, net)
    }

    /// The current number of accepted challenges, one per association set.
    pub fn challenges(&self) -> u8 {
        self.challenges
    }

    fn challenge(&mut self, request: &str) -> String {
        self.challenges += 1;
        let k = self.challenges;
        let nonce = base64_encode(&[[k; 16], [k ^ 0xff; 16]].concat());
        let offer = sip::header(request, "Security-Client");
        let spi = 0x9000 + u32::from(k) * 2;
        self.guards.push(Guard {
            esp: Esp::new(Integrity::Sha1, &[k; 16], [spi, spi + 1]),
            spi_s: field(offer, "spi-s="),
            spi_c: field(offer, "spi-c="),
            port_c: field(offer, "port-c=") as u16,
            nonce: nonce.clone(),
        });
        let domain = request
            .strip_prefix("REGISTER sip:")
            .and_then(|s| s.split(' ').next())
            .expect("request line");
        reply(
            request,
            "401 Unauthorized",
            &format!(
                "WWW-Authenticate: Digest realm=\"{domain}\",nonce=\"{nonce}\",\
                 algorithm=AKAv1-MD5,qop=\"auth\"\r\nSecurity-Server: ipsec-3gpp;\
                 alg=hmac-sha-1-96;ealg=null;spi-c={spi};spi-s={};port-c=9950;port-s=9900\r\n",
                spi + 1
            ),
        )
    }

    /// None for a nonce of an older challenge, which needs a new one.
    fn authorized(&self, guard: usize, request: &str) -> bool {
        let value = sip::header(request, "Authorization");
        let part = |name: &str| {
            let at = value.find(name).expect("credentials") + name.len();
            value[at..].split([',', '"']).next().unwrap_or_default()
        };
        let uri = part(",uri=\"");
        let expected = Digest {
            user: part("username=\""),
            realm: part("realm=\""),
            nonce: &self.guards[guard].nonce,
            uri,
            count: u32::from_str_radix(part("nc="), 16).expect("count"),
            client: u64::from_str_radix(part("cnonce=\""), 16).expect("client nonce"),
        }
        .register(RES, None);
        assert_eq!(value, expected, "wrong credentials");
        // The first use of an association proves it. Later ones are renewals.
        part("nc=") == "00000001"
    }

    fn register(&mut self, guard: usize, request: &str) -> String {
        let first = self.authorized(guard, request);
        if let Some(code) = self.refuse.take() {
            return reply(request, &format!("{code} Lab"), "");
        }
        if !first {
            return self.challenge(request);
        }
        let expires = sip::header(request, "Expires");
        self.log.push(format!("REGISTER {expires}"));
        let contact = sip::header(request, "Contact");
        let extra = if expires == "0" {
            String::new()
        } else {
            format!(
                "Contact: {contact};expires={}\r\nP-Associated-URI: <sip:line@example.invalid>\r\n\
                 Service-Route: <sip:route.invalid;lr>\r\n",
                self.lifetime
            )
        };
        reply(request, "200 OK", &extra)
    }

    /// Read and answer everything that has arrived.
    pub fn poll(&mut self) {
        let mut buffer = vec![0; 65_536];
        loop {
            let offer = {
                let ends = self.ends.borrow();
                ends.offer.as_ref().and_then(|e| e.2.recv(&mut buffer).ok())
            };
            if let Some(n) = offer {
                let request = String::from_utf8(buffer[..n].to_vec()).expect("text");
                if self.lost() {
                    continue;
                }
                let answer = self.challenge(&request);
                if let Some((_, _, socket)) = &self.ends.borrow().offer {
                    let _ = socket.send(answer.as_bytes());
                }
                continue;
            }
            let packet = {
                let ends = self.ends.borrow();
                ends.esp.as_ref().and_then(|e| e.2.recv(&mut buffer).ok())
            };
            let Some(n) = packet else { return };
            if self.lost() {
                continue;
            }
            let guard = self
                .guards
                .iter()
                .position(|g| g.esp.owns(&buffer[..n]))
                .expect("unknown association");
            assert_eq!(buffer[8..10], self.guards[guard].port_c.to_be_bytes());
            assert_eq!(buffer[10..12], 9900u16.to_be_bytes());
            let Some(Payload::Udp(text)) = self.guards[guard].esp.open(&buffer[..n], |_, _| false)
            else {
                panic!("unprotected packet")
            };
            let request = String::from_utf8(text.to_vec()).expect("text");
            if request.starts_with("SIP/2.0 ") {
                continue;
            }
            let answer = if request.starts_with("REGISTER ") {
                self.register(guard, &request)
            } else {
                let method = request.split(' ').next().unwrap_or_default().to_owned();
                self.log.push(method);
                let answer = reply(&request, "200 OK", "Expires: 600000\r\n");
                self.requests.push(request);
                answer
            };
            self.send(guard, false, &answer);
        }
    }

    fn lost(&mut self) -> bool {
        let lost = self.lose > 0;
        self.lose = self.lose.saturating_sub(1);
        lost
    }

    fn send(&mut self, guard: usize, server: bool, text: &str) {
        let ends = self.ends.borrow();
        let Some((local, peer, socket)) = &ends.esp else {
            return;
        };
        let g = &mut self.guards[guard];
        let (spi, ports) = if server {
            (g.spi_s, (9950, 5062))
        } else {
            (g.spi_c, (9900, g.port_c))
        };
        let inner = esp::udp(*peer, *local, ports, text.as_bytes()).expect("size");
        let packet = g.esp.seal(spi, UDP, &inner).expect("sequence");
        let _ = socket.send(&packet);
    }

    /// A request of the network on the newest association.
    pub fn request(&mut self, text: &str) {
        let newest = self.guards.len() - 1;
        self.send(newest, true, text);
    }
}

/// Answers every query at the next poll.
pub struct SimCard {
    pub imsi: &'static str,
    /// Final reports after the end of a worker.
    pub reports: u32,
    queries: [Option<Vec<u8>>; 3],
    receipt: String,
}

impl SimCard {
    pub fn new(imsi: &'static str) -> Self {
        Self {
            imsi,
            reports: 0,
            queries: Default::default(),
            receipt: "v1 0 0\n".into(),
        }
    }
}

impl Modem for SimCard {
    fn submit(&mut self, query: &Query<'_>) -> std::result::Result<bool, Fault> {
        let (reply, data) = match query {
            Query::Identity => {
                let size = [self.imsi.len() as u8];
                (Reply::Identity, [&size, self.imsi.as_bytes()].concat())
            }
            Query::Equipment => {
                self.receipt = "v1 1 2 35000000000001\n".into();
                return Ok(true);
            }
            Query::Cell => (Reply::Cell, Vec::new()),
            Query::Challenge { rand, autn } => {
                assert_eq!(autn[0], rand[0] ^ 0xff);
                let parts: [&[u8]; 5] = [&[2, 0, 8], RES, &[16; 17], &[16], *rand];
                (Reply::Challenge, parts.concat())
            }
            Query::Detached | Query::Idle => {
                self.reports += 1;
                return Ok(true);
            }
        };
        self.queries[reply as usize] = Some(data);
        Ok(true)
    }
    fn reply(&mut self, reply: Reply) -> Option<Sensitive> {
        self.queries[reply as usize].take().map(Sensitive::new)
    }
    fn equipment(&mut self) -> std::result::Result<Receipt, Fault> {
        Receipt::parse(self.receipt.as_bytes()).map_err(|_| Fault::Lost)
    }
    fn radio(&mut self) -> std::result::Result<RadioGeneration, EquipmentError> {
        Err(EquipmentError::Unstable)
    }
}

/// Distinct, repeatable numbers.
pub struct Numbers(pub u64);

impl Entropy for Numbers {
    fn word(&mut self) -> Result<u64> {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        if self.0 == 0 {
            return Err(Error::Io);
        }
        Ok(self.0 ^ self.0 >> 29)
    }
}
