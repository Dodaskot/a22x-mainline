//! Test adapters only. n084::Io writes to a new private regular file.
//! The IMS client's writer is a Vec. No real endpoint is accepted.
use super::{A, B};
use a22x_ussd_service::*;
use ims::client;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;

pub struct Fixture {
    dir: PathBuf,
    io: n084::Io,
    serial: u64,
    now: u64,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!(".n084-oracle-{}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let create = |name| {
            File::options()
                .write(true)
                .read(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(name))
                .unwrap()
        };
        let mut io = n084::Io::new(create("lease"), create("writer")).unwrap();
        io.bind(A).unwrap();
        io.bind(B).unwrap();
        Self {
            dir,
            io,
            serial: 0,
            now: 0,
        }
    }

    pub fn links(&mut self) -> Links<'_> {
        self.now += 1_000_000_000_000;
        Links {
            fixture: self,
            client: None,
            pipe: 2,
            writes: Vec::new(),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["writer", "lease"] {
            fs::remove_file(self.dir.join(name)).unwrap();
        }
        fs::remove_dir(&self.dir).unwrap();
    }
}

pub struct Links<'a> {
    fixture: &'a mut Fixture,
    client: Option<client::State>,
    pipe: u64,
    pub writes: Vec<Vec<u8>>,
}

impl Links<'_> {
    pub fn permit(&mut self, a: Attempt) -> Permit {
        self.fixture.serial += 1;
        Permit {
            owner: a.owner,
            serial: a.serial,
            io_serial: self.fixture.serial,
            route: a.route,
        }
    }

    pub fn online(&mut self) {
        use client::{Grant, Kind, Observation, ResultOf, Ticket};
        let mut c = client::State::new(A, 0).unwrap();
        let registered = ResultOf::Granted(Grant {
            lifetime: 60,
            peer: "2001:db8::2".parse().unwrap(),
            sole_aor: true,
            subscribe: true,
        });
        c.action(A, 0, "1 7 ready 1").unwrap();
        c.action(
            A,
            0,
            "1 7 exchange 1 initial 7200 9000000000 2001:db8::1 2001:db8::2 -",
        )
        .unwrap();
        for (serial, kind, result) in [
            (1, Kind::Initial, registered),
            (2, Kind::Confirm, ResultOf::Confirmed),
        ] {
            if serial == 2 {
                c.action(A, 0, "1 7 subscribe 1").unwrap();
                c.action(A, 0, "1 7 confirm 2 8000000000").unwrap();
            }
            c.observe(
                A,
                serial,
                0,
                Observation::Complete {
                    ticket: Ticket {
                        owner: A,
                        serial,
                        kind,
                    },
                    result,
                },
                |line| Ok(line.len()),
            )
            .unwrap();
        }
        c.action(A, 0, "1 7 registered 1").unwrap();
        c.legacy(A, 0, "registered").unwrap();
        assert!(c.registered());
        self.client = Some(c);
    }

    pub fn notice(
        &mut self,
        now: Clock,
        detail: &str,
        active: Option<Attempt>,
    ) -> Option<ims::Notice> {
        let line = format!("ussi {detail}");
        let e = self
            .client
            .as_mut()
            .unwrap()
            .legacy(A, now.boot_ns, &line)
            .unwrap()?;
        let ims::EventKind::Ussi(value) = e.kind else {
            panic!("unexpected IMS family")
        };
        // Same pipe -> external serial mapping as ims-service for this one
        // command family. The paired test exercises the actual routing.
        let serial = e.serial.map(|pipe| {
            let a = active.unwrap();
            assert_eq!(a.pipe_serial, Some(pipe));
            a.io_serial.unwrap()
        });
        Some(ims::Notice {
            binding: A,
            serial,
            operation: None,
            kind: ims::NoticeKind::Ussi(value),
        })
    }
}

impl Ports for Links<'_> {
    fn n084(
        &mut self,
        a: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: n084::Command<'_>,
    ) -> Result<n084::Delivery, Error> {
        assert!(matches!(command, n084::Command::Ussd(_)));
        let f = &mut self.fixture;
        let path = f.dir.join("writer");
        let file = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let delivery = f.io.submit_on(
            a.owner,
            a.io_serial.unwrap(),
            f.now + now.boot_ns,
            f.now + deadline_ns,
            file,
            command,
        )?;
        assert_eq!(delivery, n084::Delivery::Written);
        self.writes.push(fs::read(path).unwrap());
        Ok(delivery)
    }
    fn ims(
        &mut self,
        a: Attempt,
        now: Clock,
        deadline_ns: u64,
        command: ims::Command<'_>,
    ) -> Result<ims::Receipt, Error> {
        assert!(
            a.owner == A && now.boot_ns < deadline_ns && matches!(command, ims::Command::Ussi(_))
        );
        self.pipe += 1;
        let delivery =
            self.client
                .as_mut()
                .unwrap()
                .send(A, self.pipe, now.boot_ns, command, |line| {
                    self.writes.push(line.strip_suffix(b"\n").unwrap().to_vec());
                    Ok(line.len())
                })?;
        Ok(ims::Receipt {
            key: ims::Key {
                binding: A,
                serial: self.pipe,
            },
            serial: a.io_serial,
            delivery,
        })
    }
}
