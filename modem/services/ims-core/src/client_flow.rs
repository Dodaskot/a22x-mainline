//! Synchronous public registration policy for standalone callers. The owner
//! provides attempts and public responses, never access to external resources.
use crate::{binding::binding_grant_observed, status};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Failure {
    Refused,
    Timeout,
    NetworkUnreachable,
    HostUnreachable,
    Io,
    NoProxy,
    Changed,
    Status(u16),
    Binding,
    Owner,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notice {
    Bindings { local: usize, other: usize },
    Proxy { index: u8, answered: bool },
    FailedWithdrawal { fresh: bool, reason: Failure },
}

/// Public fields for one logical owner. A new endpoint and a replacement
/// candidate are values, not handles that provide access to any device.
#[derive(Clone)]
pub struct Client {
    pub domain: String,
    pub contact: String,
    pub client_port: u16,
    pub sequence: u32,
    pub path: Option<u64>,
    pub selected: Option<u8>,
    pub proxies: u8,
}

pub trait ClientPort {
    fn drain(&mut self) -> Result<(), Failure>;
    fn check_change(&mut self, owner: &Client) -> Result<bool, Failure>;
    fn first(&mut self, owner: &mut Client, expires: u32) -> Result<String, Failure>;
    fn open(&mut self, index: u8) -> Result<(), Failure>;
    fn bind(&mut self, index: u8) -> Result<(), Failure>;
    fn connect(&mut self, index: u8) -> Result<(), Failure>;
    fn initial(&mut self, index: u8, projection: &str) -> Result<Option<String>, Failure>;
    fn close_proxy(&mut self, index: u8);
    fn report(&mut self, notice: Notice);
    fn offer(
        &mut self,
        owner: &mut Client,
        candidate: &mut Client,
        expires: u32,
    ) -> Result<String, Failure>;
    fn request(
        &mut self,
        owner: &Client,
        projection: &str,
        timeout_ns: u64,
    ) -> Result<String, Failure>;
    fn complete(
        &mut self,
        owner: &mut Client,
        answer: &str,
        expires: u32,
        withdrawal: Option<&str>,
    ) -> Result<String, Failure>;
    fn release(&mut self, path: u64);
    fn fresh(&mut self) -> Result<Client, Failure>;
    fn rotate(&mut self, owner: &mut Client) -> Result<(), Failure>;
}

impl Client {
    /// A response from a proxy fixes the selected endpoint. Completion errors
    /// on that endpoint are terminal and must not trigger proxy failover.
    pub fn register(
        &mut self,
        expires: u32,
        port: &mut impl ClientPort,
    ) -> Result<String, Failure> {
        port.drain()?;
        if expires != 0 && port.check_change(self)? {
            return Err(Failure::Changed);
        }
        let first = port.first(self, expires)?;
        for index in 1..=self.proxies {
            port.open(index)?;
            let result = self.try_proxy(port, index, &first, expires);
            port.close_proxy(index);
            if let Some(response) = result? {
                return Ok(response);
            }
            port.report(Notice::Proxy {
                index,
                answered: false,
            });
        }
        Err(Failure::NoProxy)
    }

    fn try_proxy(
        &mut self,
        port: &mut impl ClientPort,
        index: u8,
        first: &str,
        expires: u32,
    ) -> Result<Option<String>, Failure> {
        port.bind(index)?;
        let answer = match port.connect(index).and_then(|_| port.initial(index, first)) {
            Err(
                Failure::Refused
                | Failure::Timeout
                | Failure::NetworkUnreachable
                | Failure::HostUnreachable,
            ) => None,
            other => other?,
        };
        let Some(answer) = answer else {
            return Ok(None);
        };
        self.selected = Some(index);
        port.report(Notice::Proxy {
            index,
            answered: true,
        });
        port.complete(self, &answer, expires, None).map(Some)
    }

    /// The candidate is isolated until an external completion is accepted.
    /// On failure only its spent sequence numbers survive.
    pub fn refresh(&mut self, expires: u32, port: &mut impl ClientPort) -> Result<String, Failure> {
        port.drain()?;
        let mut candidate = self.clone();
        let projection = port.offer(self, &mut candidate, expires)?;
        let response = port.request(self, &projection, 4_000_000_000)?;
        match status(&response) {
            200 => {
                if expires == 0 {
                    binding_grant_observed(&response, &self.contact, 0, |local, other| {
                        port.report(Notice::Bindings { local, other })
                    })
                    .map_err(|_| Failure::Binding)?;
                }
                Ok(response)
            }
            401 => {
                candidate.sequence = self.sequence;
                match port.complete(
                    &mut candidate,
                    &response,
                    expires,
                    (expires == 0).then_some(&self.contact),
                ) {
                    Err(e) => {
                        self.sequence = candidate.sequence;
                        if let Some(new) = candidate.path.filter(|p| Some(*p) != self.path) {
                            port.release(new);
                        }
                        Err(e)
                    }
                    Ok(done) => {
                        if let Some(path) = self.path {
                            port.release(path);
                        }
                        *self = candidate;
                        Ok(done)
                    }
                }
            }
            code => Err(Failure::Status(code)),
        }
    }

    /// Preserve the original registration identity on the fallback path.
    /// Every allocated retry path is released even on an early mismatch.
    pub fn deregister(&mut self, port: &mut impl ClientPort) -> bool {
        self.deregister_with(port, |_| {})
    }

    pub fn deregister_with(
        &mut self,
        port: &mut impl ClientPort,
        observe: impl FnOnce(&Client),
    ) -> bool {
        match self.refresh(0, port) {
            Ok(_) => return true,
            Err(reason) => port.report(Notice::FailedWithdrawal {
                fresh: false,
                reason,
            }),
        }
        let mut retry = None;
        let result = (|| {
            let fresh = retry.insert(port.fresh()?);
            if fresh.client_port != self.client_port {
                port.rotate(fresh)?;
            }
            if fresh.contact != self.contact || fresh.domain != self.domain {
                return Ok(false);
            }
            fresh.register(0, port)?;
            Ok(true)
        })();
        let removed = result.unwrap_or_else(|reason| {
            port.report(Notice::FailedWithdrawal {
                fresh: true,
                reason,
            });
            false
        });
        if let Some(client) = retry {
            if let Some(path) = client.path {
                port.release(path);
            }
            observe(&client);
        }
        removed
    }
}
