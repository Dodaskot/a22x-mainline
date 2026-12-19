// SPDX-License-Identifier: GPL-2.0-or-later
//! Keeps the USB network of BOOT reachable under any network manager: a fixed
//! address on usb0 and a DHCP server with one address for the computer on the
//! other end of the cable.
use crate::Result;
use std::io::{Error, ErrorKind};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::Duration;

const LINK: &[u8] = b"usb0";
const PHONE: Ipv4Addr = Ipv4Addr::new(172, 16, 42, 1);
const COMPUTER: Ipv4Addr = Ipv4Addr::new(172, 16, 42, 2);
const MASK: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 0);
const LEASE: u32 = 10 * 24 * 3600;
const CHECK: Duration = Duration::from_secs(30);
const COOKIE: [u8; 4] = [99, 130, 83, 99];
const OPTIONS: usize = 240;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;
const INFORM: u8 = 8;

/// The value of one option of a message, if it is complete.
fn option(message: &[u8], wanted: u8) -> Option<&[u8]> {
    let mut rest = message.get(OPTIONS..)?;
    loop {
        match *rest {
            [0, ref next @ ..] => rest = next,
            [255, ..] | [] | [_] => return None,
            [code, len, ref next @ ..] => {
                let value = next.get(..len as usize)?;
                if code == wanted {
                    return Some(value);
                }
                rest = &next[len as usize..];
            }
        }
    }
}

fn address(bytes: &[u8]) -> Option<Ipv4Addr> {
    Some(Ipv4Addr::from(<[u8; 4]>::try_from(bytes).ok()?))
}

/// The answer to one message and where it goes.
fn answer(message: &[u8]) -> Option<(Vec<u8>, Ipv4Addr)> {
    // A request from Ethernet with the DHCP cookie.
    if message.len() < OPTIONS || message[..3] != [1, 1, 6] || message[236..240] != COOKIE {
        return None;
    }
    let client = address(&message[12..16])?;
    let to_us = option(message, 54).is_none_or(|id| id == PHONE.octets());
    let kind = match option(message, 53)? {
        [DISCOVER] => OFFER,
        [REQUEST] if !to_us => return None,
        [REQUEST] => {
            let asked = option(message, 50).and_then(address).unwrap_or(client);
            if asked == COMPUTER { ACK } else { NAK }
        }
        [INFORM] => ACK,
        _ => return None,
    };
    let inform = option(message, 53) == Some(&[INFORM]);

    let mut reply = message[..OPTIONS].to_vec();
    reply[0] = 2;
    reply[3] = 0; // hops
    reply[8..10].fill(0); // seconds
    // your address, server, server name and boot file
    reply[16..24].fill(0);
    reply[44..236].fill(0);
    if kind == NAK {
        reply[12..16].fill(0);
    } else if !inform {
        reply[16..20].copy_from_slice(&COMPUTER.octets());
    }
    reply.extend([53, 1, kind, 54, 4]);
    reply.extend(PHONE.octets());
    if kind != NAK {
        if !inform {
            reply.extend([51, 4]);
            reply.extend(LEASE.to_be_bytes());
        }
        reply.extend([1, 4]);
        reply.extend(MASK.octets());
    }
    reply.push(255);
    reply.resize(reply.len().max(300), 0);
    // A client without an address hears only a broadcast on this cable.
    let to = if client.is_unspecified() || kind == NAK {
        Ipv4Addr::BROADCAST
    } else {
        client
    };
    Some((reply, to))
}

fn failed(what: &str) -> String {
    format!("{what}: {}", Error::last_os_error())
}

fn request() -> libc::ifreq {
    // SAFETY: ifreq is plain data; all zeros is a valid value of it.
    let mut r: libc::ifreq = unsafe { std::mem::zeroed() };
    for (to, from) in r.ifr_name.iter_mut().zip(LINK) {
        *to = *from as libc::c_char;
    }
    r
}

/// Changes nothing when the address is already there.
fn configure(socket: &impl AsRawFd) -> Result<()> {
    let control = |code: libc::c_ulong, r: &mut libc::ifreq, what: &str| {
        // SAFETY: each code used here takes a pointer to an ifreq, which
        // lives for the call. The request type is c_ulong in glibc and c_int
        // in musl (libc::Ioctl); these codes fit both (W10).
        let status = unsafe {
            libc::ioctl(socket.as_raw_fd(), code as libc::Ioctl, r as *mut libc::ifreq)
        };
        (status == 0).then_some(()).ok_or_else(|| failed(what))
    };
    for (code, value, what) in [
        (libc::SIOCSIFADDR, PHONE, "usb0 address"),
        (libc::SIOCSIFNETMASK, MASK, "usb0 netmask"),
    ] {
        let mut r = request();
        let sin = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: 0,
            sin_addr: libc::in_addr {
                s_addr: u32::from_ne_bytes(value.octets()),
            },
            sin_zero: [0; 8],
        };
        // SAFETY: both are 16-byte plain socket address structures.
        r.ifr_ifru.ifru_addr =
            unsafe { std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(sin) };
        control(code, &mut r, what)?;
    }
    let mut r = request();
    control(libc::SIOCGIFFLAGS, &mut r, "usb0 flags")?;
    // SAFETY: SIOCGIFFLAGS has just filled this member.
    let flags = unsafe { r.ifr_ifru.ifru_flags };
    r.ifr_ifru.ifru_flags = flags | (libc::IFF_UP | libc::IFF_RUNNING) as libc::c_short;
    control(libc::SIOCSIFFLAGS, &mut r, "usb0 up")
}

fn open() -> Result<UdpSocket> {
    // SAFETY: a plain socket call; the result is checked and owned once.
    let socket = unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0);
        if fd < 0 {
            return Err(failed("socket"));
        }
        OwnedFd::from_raw_fd(fd)
    };
    configure(&socket)?;
    let set = |option, value: &[u8], what: &str| {
        // SAFETY: the pointer and the length describe one live slice.
        let status = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                value.as_ptr().cast(),
                value.len() as libc::socklen_t,
            )
        };
        (status == 0).then_some(()).ok_or_else(|| failed(what))
    };
    // Only this cable, next to a DHCP server of another interface.
    let one = 1u32.to_ne_bytes();
    set(libc::SO_REUSEADDR, &one, "shared port")?;
    set(libc::SO_BROADCAST, &one, "broadcast")?;
    set(libc::SO_BINDTODEVICE, LINK, "usb0 only")?;
    let any = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 67u16.to_be(),
        sin_addr: libc::in_addr { s_addr: 0 },
        sin_zero: [0; 8],
    };
    // SAFETY: a complete sockaddr_in and its size.
    let status = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            (&raw const any).cast(),
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        )
    };
    if status != 0 {
        return Err(failed("DHCP port"));
    }
    Ok(socket.into())
}

pub fn serve() -> Result<()> {
    let socket = open()?;
    let mut buffer = [0; 1500];
    socket
        .set_read_timeout(Some(CHECK))
        .map_err(|e| format!("usb0: {e}"))?;
    loop {
        match socket.recv_from(&mut buffer) {
            Ok((len, _)) => {
                if let Some((reply, to)) = answer(&buffer[..len]) {
                    // The computer asks again when an answer is lost.
                    let _ = socket.send_to(&reply, SocketAddrV4::new(to, 68));
                }
            }
            // A network manager may have taken the address away. A vanished
            // interface ends the service; systemd starts it again.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                configure(&socket)?;
            }
            Err(e) => return Err(format!("usb0: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u8, more: &[u8]) -> Vec<u8> {
        let mut m = vec![0; OPTIONS];
        m[..4].copy_from_slice(&[1, 1, 6, 0]);
        m[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        m[28..34].copy_from_slice(&[2, 1, 2, 3, 4, 5]);
        m[236..240].copy_from_slice(&COOKIE);
        m.extend([0, 53, 1, kind]);
        m.extend(more);
        m.push(255);
        m
    }
    fn kind(reply: &[u8]) -> u8 {
        option(reply, 53).unwrap()[0]
    }

    #[test]
    fn a_new_computer_gets_the_one_address() {
        let (offer, to) = answer(&message(DISCOVER, &[55, 2, 1, 3])).unwrap();
        assert_eq!((kind(&offer), to), (OFFER, Ipv4Addr::BROADCAST));
        assert_eq!(offer[0], 2);
        assert_eq!(offer[4..8], [0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(offer[16..20], COMPUTER.octets());
        assert_eq!(offer[28..34], [2, 1, 2, 3, 4, 5]);
        assert_eq!(option(&offer, 54).unwrap(), PHONE.octets());
        assert_eq!(option(&offer, 1).unwrap(), MASK.octets());
        assert_eq!(option(&offer, 51).unwrap(), LEASE.to_be_bytes());
        // No default route and no name server through the phone.
        assert!(option(&offer, 3).is_none() && option(&offer, 6).is_none());
        assert!(offer.len() >= 300);
        let select = [&[54, 4][..], &PHONE.octets(), &[50, 4], &COMPUTER.octets()].concat();
        let (ack, _) = answer(&message(REQUEST, &select)).unwrap();
        assert_eq!((kind(&ack), &ack[16..20]), (ACK, &COMPUTER.octets()[..]));
    }

    #[test]
    fn renewal_goes_to_the_address_and_a_wrong_one_is_refused() {
        let mut renew = message(REQUEST, &[]);
        renew[12..16].copy_from_slice(&COMPUTER.octets());
        let (ack, to) = answer(&renew).unwrap();
        assert_eq!((kind(&ack), to), (ACK, COMPUTER));
        let (nak, to) = answer(&message(REQUEST, &[50, 4, 192, 168, 1, 7])).unwrap();
        assert_eq!((kind(&nak), to), (NAK, Ipv4Addr::BROADCAST));
        assert_eq!(nak[16..20], [0; 4]);
        assert!(option(&nak, 51).is_none());
    }

    #[test]
    fn inform_gets_settings_but_no_lease() {
        let mut inform = message(INFORM, &[]);
        inform[12..16].copy_from_slice(&[172, 16, 42, 9]);
        let (ack, to) = answer(&inform).unwrap();
        assert_eq!((kind(&ack), to), (ACK, Ipv4Addr::new(172, 16, 42, 9)));
        assert_eq!(ack[16..20], [0; 4]);
        assert!(option(&ack, 51).is_none());
    }

    #[test]
    fn other_servers_and_broken_messages_get_no_answer() {
        assert!(answer(&message(REQUEST, &[54, 4, 10, 0, 0, 1])).is_none());
        for kind in [0, OFFER, 4, ACK, 7, 9] {
            assert!(answer(&message(kind, &[])).is_none());
        }
        let good = message(DISCOVER, &[]);
        for n in 0..OPTIONS + 4 {
            assert!(answer(&good[..n]).is_none(), "{n}");
        }
        for (at, value) in [(0, 2), (1, 6), (2, 8), (236, 0)] {
            let mut bad = good.clone();
            bad[at] = value;
            assert!(answer(&bad).is_none());
        }
        let mut cut = good[..OPTIONS].to_vec();
        cut.extend([12, 200, 1]);
        assert!(answer(&cut).is_none());
    }
}
