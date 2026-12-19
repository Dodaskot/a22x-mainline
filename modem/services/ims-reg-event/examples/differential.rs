//! Test-only adapter. Read the synthetic Python oracle's trace on stdin and
//! compare every packet and observation without printing any message values.
use a22x_ims_reg_event::{Binding, Endpoint, Error, Observation, Subscription, Transport};
use a22x_telephony::subscription::Slot;
use std::collections::VecDeque;
use std::io::{self, BufRead};

struct Mock {
    owner: Binding,
    me: String,
    ps: u16,
    server: String,
    routes: Vec<String>,
    random: VecDeque<u8>,
    failure: String,
    log: Vec<String>,
}

impl Transport for Mock {
    fn binding(&self) -> Binding {
        self.owner
    }

    fn endpoint(&self) -> Endpoint<'_> {
        Endpoint {
            me: &self.me,
            ps: self.ps,
            routes: &self.routes,
            server: &self.server,
        }
    }

    fn entropy(&mut self, dest: &mut [u8]) -> Result<(), Error> {
        for byte in dest {
            *byte = self
                .random
                .pop_front()
                .expect("unexpected request for randomness");
        }
        Ok(())
    }

    fn send(&mut self, packet: &str) -> Result<(), Error> {
        self.log.push(format!("send {packet}"));
        if self.failure == "send" {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }

    fn answer(&mut self, packet: &str) -> Result<(), Error> {
        self.log.push(format!("answer {packet}"));
        if self.failure == "answer" {
            Err(Error::Protocol)
        } else {
            Ok(())
        }
    }

    fn observe(&mut self, event: Observation<'_>) {
        self.log.push(match event {
            Observation::Started => "reg-event SUBSCRIBE started".into(),
            Observation::Final(code) => format!("reg-event SUBSCRIBE final {code}"),
            Observation::FirstNotify(d) => {
                format!("reg-event first matched NOTIFY; own binding {}", d.as_str())
            }
            Observation::Detail(d) => format!("reg-event binding detail {}", d.as_str()),
            Observation::Profile(profile) => format!("reg-event binding profile {profile}"),
        });
    }
}

fn bytes(hex: &str) -> Vec<u8> {
    assert_eq!(hex.len() % 2, 0);
    hex.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}

fn decode(hex: &str) -> String {
    String::from_utf8(bytes(hex)).unwrap()
}

fn main() {
    let mut current: Option<(Subscription, Mock)> = None;
    let mut count = 0;
    for (number, line) in io::stdin().lock().lines().enumerate() {
        let line = line.unwrap();
        let row: Vec<_> = line.split('\t').collect();
        if row[0] == "new" {
            let owner = Binding {
                slot: Slot::try_from(row[1].parse::<u8>().unwrap()).unwrap(),
                generation: 1,
            };
            let sub =
                Subscription::new(owner, &decode(row[3]), &decode(row[4]), row[2].parse().ok())
                    .unwrap();
            let mock = Mock {
                owner,
                me: decode(row[5]),
                ps: row[6].parse().unwrap(),
                server: decode(row[7]),
                routes: row[8..].iter().map(|r| decode(r)).collect(),
                random: VecDeque::new(),
                failure: String::new(),
                log: Vec::new(),
            };
            current = Some((sub, mock));
            continue;
        }
        let (sub, mock) = current.as_mut().expect("new session");
        let now = row[1].parse().unwrap();
        mock.random = bytes(row[2]).into();
        row[3].clone_into(&mut mock.failure);
        let handled = match row[0] {
            "tick" => {
                sub.tick(mock.owner, now, mock).unwrap();
                None
            }
            "close" => {
                sub.close(mock.owner, mock).unwrap();
                None
            }
            "handle" => Some(sub.handle(mock.owner, now, &decode(row[4]), mock).unwrap()),
            _ => panic!("unrecognized test step"),
        };
        let idx = number + 1;
        assert!(mock.random.is_empty(), "entropy row {idx}");
        assert_eq!(handled, row[5].parse::<bool>().ok(), "handled row {idx}");
        assert_eq!(
            sub.deadline_ns(),
            row[6].parse::<u64>().ok(),
            "deadline row {idx}"
        );
        assert_eq!(sub.direction().as_str(), row[7], "direction row {idx}");
        assert_eq!(
            sub.take_loss_event().map(|e| e.as_str()).unwrap_or(""),
            row[8],
            "loss row {idx}"
        );
        assert_eq!(mock.log.len(), row.len() - 9, "output count row {idx}");
        for (i, (actual, expected)) in mock.log.drain(..).zip(&row[9..]).enumerate() {
            assert!(actual == decode(expected), "output {i} row {idx}");
        }
        count += 1;
    }
    assert!(count > 0);
    println!("OFFLINE_PASS {count} differential steps");
}
