// SPDX-License-Identifier: GPL-2.0-or-later
//! The access side of one IMS registration, for one SIM. It answers the AKA
//! challenge through the modem, negotiates the IPsec associations of TS
//! 33.203, runs ESP in user space and composes every REGISTER of ims.py.
//!
//! [`Agent`] is a nonblocking state machine. The MM scheduler polls it, and
//! asks it for a prepared value whenever the dispatcher wants to send. The
//! dispatcher keeps all retry, lease and dialog decisions. It sees plain SIP
//! datagrams on private socket pairs, never a key or a credential.
//!
//! Nothing here is written to disk or to a log. [`Note`] has fixed labels.
#![deny(unsafe_op_in_unsafe_fn)]
#![deny(unsafe_code)]

mod aes;
mod agent;
mod agreement;
mod carriage;
mod digest;
mod equipment;
mod esp;
mod hash;
mod identity;
#[cfg(feature = "lab")]
pub mod lab;
mod link;
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
mod linux;
mod outbound;
mod request;
mod secret;
mod shape;
mod stream;
#[cfg(feature = "swu")]
pub mod swu;
mod terms;

pub use a22x_ims_core::{self as sip, Naming};
pub use a22x_ims_worker::session::{equipment_radio, EquipmentError, RadioGeneration};
pub use agent::{
    call_trace, Agent, Ask, Begin, CallMethod, CallTrace, Clock, Config, DatagramResult, Kind,
    Modem, Note, Offer, Protected, Query, Record, Reply, Sms, Via,
};
pub use agreement::Security;
pub use carriage::Transport;
pub use digest::ChallengeIssue;
pub use equipment::Equipment;
pub use identity::Receipt;
#[cfg(all(target_os = "linux", feature = "swu"))]
pub use linux::Uplink;
#[cfg(target_os = "linux")]
pub use linux::{Linux, Urandom};
pub use outbound::StreamProgress;
pub use secret::{Secret, Sensitive};
pub use shape::run_shape;
pub use stream::{Event as StreamEvent, Listening, Opening, Stream, Tunnel};
pub use terms::InviteTerms;

/// Field-free errors. A value of the protocol must not escape by a report.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// No usable 401, or not the one which was asked for.
    Challenge,
    /// The P-CSCF named no mechanism which this client offered.
    Agreement,
    /// The SIM refused the challenge, or its answer has an unknown layout.
    Sim,
    Identity,
    Receipt,
    /// A request for another exchange, path or attempt.
    Stale,
    /// A definite refusal. Nothing was sent.
    Refused,
    Io,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Why the modem port could not take a query or return a receipt.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    /// The running kernel module has no such endpoint.
    Missing,
    Lost,
}

/// A nonblocking datagram socket on the IMS interface of this SIM.
pub trait Socket {
    fn fd(&self) -> std::os::fd::RawFd;
    /// None if nothing is queued.
    fn recv(&mut self, buffer: &mut [u8]) -> std::io::Result<Option<usize>>;
    fn send(&mut self, bytes: &[u8]) -> std::io::Result<()>;
}

/// The only way out of this crate to a network.
pub trait Net {
    /// UDP from local:5060 to peer:5060, for the unprotected offer only.
    fn offer(
        &mut self,
        local: std::net::Ipv6Addr,
        peer: std::net::Ipv6Addr,
    ) -> std::io::Result<Box<dyn Socket>>;
    /// Raw IP protocol 50 between the two addresses.
    fn esp(
        &mut self,
        local: std::net::Ipv6Addr,
        peer: std::net::Ipv6Addr,
    ) -> std::io::Result<Box<dyn Socket>>;
    /// Start a private TCP endpoint on local:port which can only see peer.
    fn stream(
        &mut self,
        local: std::net::Ipv6Addr,
        peer: std::net::Ipv6Addr,
        port: u16,
    ) -> std::io::Result<Box<dyn Opening>>;

    /// UDP from local:port to the SIP port of the peer, and back from any of
    /// its ports. Only for an operator without associations, like the next
    /// two: a backend has to know them expressly.
    fn plain(
        &mut self,
        _local: std::net::Ipv6Addr,
        _peer: std::net::Ipv6Addr,
        _port: u16,
    ) -> std::io::Result<Box<dyn Socket>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// A TCP listener on local:port which only takes the peer.
    fn plain_stream(
        &mut self,
        _local: std::net::Ipv6Addr,
        _peer: std::net::Ipv6Addr,
        _port: u16,
    ) -> std::io::Result<Box<dyn Opening>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    /// A TCP connection to the SIP port of the peer.
    fn plain_connect(
        &mut self,
        _local: std::net::Ipv6Addr,
        _peer: std::net::Ipv6Addr,
    ) -> std::io::Result<Box<dyn Opening>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    /// Open an isolated client for the agreed UE and proxy port pair.
    /// A backend without support must not use a public socket instead.
    fn connect(
        &mut self,
        _local: std::net::Ipv6Addr,
        _peer: std::net::Ipv6Addr,
        _ports: (u16, u16),
    ) -> std::io::Result<Box<dyn Opening>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

pub trait Entropy {
    fn word(&mut self) -> Result<u64>;
}

#[cfg(test)]
#[path = "../tests/unit/vectors.rs"]
mod vectors;
