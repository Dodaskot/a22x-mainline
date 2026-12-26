// SPDX-License-Identifier: GPL-2.0-or-later
//! What the modem service says about a call. One datagram is one line of
//! words, and the first one brings the two sockets along. Nothing in it names
//! a subscriber.
use crate::route::Target;
use a22x_ims_rtp::{
    amr::{Codec, Format},
    stream::{Settings, Way},
};
use std::{
    io::{self, ErrorKind},
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, net::UnixDatagram},
    },
    path::Path,
};

pub(crate) const LONGEST: usize = 512;

#[derive(Debug)]
pub enum Order {
    Start(Box<Settings>, Way),
    /// Hold, and its end.
    Way(Way),
    Mute(bool),
    /// The other side rings, and its network sends no tone of its own.
    Ring(bool),
    Route(Target),
    Key(char),
    Stop,
}

fn way(word: &str) -> Option<Way> {
    let (send, receive) = match word {
        "sendrecv" => (true, true),
        "sendonly" => (true, false),
        "recvonly" => (false, true),
        "inactive" => (false, false),
        _ => return None,
    };
    Some(Way { send, receive })
}

fn switch(word: &str) -> Option<bool> {
    match word {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// A headset has a number of the service, which its answers carry.
fn target(rest: &str) -> Option<Target> {
    match rest {
        "quiet" => return Some(Target::Quiet),
        "loud" => return Some(Target::Loud),
        "rest" => return Some(Target::Rest),
        _ => {}
    }
    let (number, address) = rest.strip_prefix("headset ")?.split_once(' ')?;
    let whole = address.len() == 17
        && address.bytes().enumerate().all(|(i, c)| match i % 3 {
            2 => c == b':',
            _ => c.is_ascii_hexdigit(),
        });
    let number = number.parse().ok().filter(|n| *n > 0)?;
    whole.then(|| Target::Headset(number, address.into()))
}

fn kind(word: &str) -> Option<u8> {
    word.parse().ok().filter(|n| *n < 128)
}

/// Every field once and in this order, so that a mistake is no guess.
fn start(rest: &str) -> Option<Order> {
    let mut words = rest.split(' ');
    let mut next = |name: &str| words.next()?.strip_prefix(name)?.strip_prefix('=');
    let codec = match next("codec")? {
        "amrwb" => Codec::Wide,
        "amr" => Codec::Narrow,
        _ => return None,
    };
    let format = Format {
        codec,
        aligned: switch(next("aligned")?)?,
        modes: next("modes")?.parse().ok()?,
    };
    let speech = [kind(next("send")?)?, kind(next("hear")?)?];
    let tones = match (next("send-key")?, next("hear-key")?) {
        ("-", "-") => None,
        (send, hear) => Some([kind(send)?, kind(hear)?]),
    };
    let settings = Settings {
        format,
        speech,
        tones,
        frames: next("frames")?
            .parse()
            .ok()
            .filter(|n| (1..=12).contains(n))?,
        limit: next("limit")?.parse().ok().filter(|n| *n <= codec.best())?,
        reports: switch(next("reports")?)?,
        name: next("name")?.into(),
    };
    let way = way(next("way")?)?;
    words
        .next()
        .is_none()
        .then(|| Order::Start(Box::new(settings), way))
}

pub fn parse(line: &str) -> Option<Order> {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    Some(match word {
        "start" => return start(rest),
        "way" => Order::Way(way(rest)?),
        "mute" => Order::Mute(switch(rest)?),
        "ring" => Order::Ring(switch(rest)?),
        "route" => Order::Route(target(rest)?),
        "key" => {
            let mut keys = rest.chars();
            Order::Key(keys.next().filter(|_| keys.next().is_none())?)
        }
        "stop" if rest.is_empty() => Order::Stop,
        _ => return None,
    })
}

/// Whole messages in order, and an end which the other side can see.
pub fn connect(path: &Path) -> io::Result<OwnedFd> {
    let name = path.as_os_str().as_bytes();
    // SAFETY: all zero is a valid address.
    let mut address: libc::sockaddr_un = unsafe { zeroed() };
    if name.is_empty() || name.len() >= address.sun_path.len() {
        return Err(ErrorKind::InvalidInput.into());
    }
    address.sun_family = libc::AF_UNIX as _;
    for (to, from) in address.sun_path.iter_mut().zip(name) {
        *to = *from as _;
    }
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // SAFETY: plain calls, and the address lives through the second one.
    unsafe {
        let fd = libc::socket(libc::AF_UNIX, kind, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = OwnedFd::from_raw_fd(fd);
        let size = size_of::<libc::sockaddr_un>() as libc::socklen_t;
        if libc::connect(fd.as_raw_fd(), (&raw const address).cast(), size) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(fd)
    }
}

pub fn say(to: &OwnedFd, text: &str) -> io::Result<()> {
    // SAFETY: text is valid for its length.
    let sent = unsafe {
        libc::send(
            to.as_raw_fd(),
            text.as_ptr().cast(),
            text.len(),
            libc::MSG_NOSIGNAL,
        )
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The next line and its sockets. An empty line is the end of the service.
pub fn receive(from: &impl AsRawFd) -> io::Result<(String, Vec<UnixDatagram>)> {
    let mut text = [0u8; LONGEST];
    let mut control = [0u64; 8];
    let mut part = libc::iovec {
        iov_base: text.as_mut_ptr().cast(),
        iov_len: LONGEST,
    };
    // SAFETY: all zero is a valid msghdr.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &mut part;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: the buffers outlive the call.
    let size = unsafe { libc::recvmsg(from.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if size < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut sockets = Vec::new();
    // SAFETY: the kernel has filled msg_control with whole messages.
    unsafe {
        let mut head = libc::CMSG_FIRSTHDR(&message);
        while !head.is_null() {
            if ((*head).cmsg_level, (*head).cmsg_type) == (libc::SOL_SOCKET, libc::SCM_RIGHTS) {
                let size = (*head).cmsg_len as usize - libc::CMSG_LEN(0) as usize;
                let data = libc::CMSG_DATA(head).cast::<i32>();
                for i in 0..size / size_of::<i32>() {
                    let fd = OwnedFd::from_raw_fd(data.add(i).read_unaligned());
                    sockets.push(UnixDatagram::from(fd));
                }
            }
            head = libc::CMSG_NXTHDR(&message, head);
        }
    }
    let cut = message.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0;
    let text = std::str::from_utf8(&text[..size as usize]);
    match text {
        Ok(text) if !cut => Ok((text.into(), sockets)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &str = "start codec=amrwb aligned=0 modes=0 send=104 hear=98 send-key=105 \
                         hear-key=99 frames=1 limit=8 reports=1 name=0a1b way=sendrecv";

    #[test]
    fn only_a_complete_line_starts_a_call() {
        let Some(Order::Start(s, way)) = parse(START) else {
            panic!("no start")
        };
        assert_eq!(
            (s.speech, s.tones, s.limit),
            ([104, 98], Some([105, 99]), 8)
        );
        assert!(way.send && way.receive && s.reports && !s.format.aligned);
        let none = START.replace("send-key=105", "send-key=-");
        assert!(parse(&none).is_none());
        assert!(parse(&none.replace("hear-key=99", "hear-key=-")).is_some());
        for (from, to) in [
            ("amrwb", "evs"),
            ("limit=8", "limit=9"),
            ("frames=1", "frames=0"),
            ("send=104", "send=128"),
            (" way", "  way"),
            ("sendrecv", "sendrecv more=1"),
            ("modes=0 ", ""),
        ] {
            assert!(parse(&START.replace(from, to)).is_none(), "{to}");
        }
    }

    #[test]
    fn the_other_orders() {
        assert!(matches!(parse("key #"), Some(Order::Key('#'))));
        assert!(matches!(parse("mute 1"), Some(Order::Mute(true))));
        let to = |text: &str| match parse(text) {
            Some(Order::Route(target)) => Some(target),
            _ => None,
        };
        assert_eq!(to("route loud"), Some(Target::Loud));
        let address = "00:11:22:AA:BB:CC";
        assert_eq!(
            to(&format!("route headset 41 {address}")),
            Some(Target::Headset(41, address.into()))
        );
        for bad in [
            "headset 0 00:11:22:AA:BB:CC",
            "headset 41",
            "headset 41 a",
            "up",
        ] {
            assert_eq!(to(&format!("route {bad}")), None);
        }
        assert!(matches!(parse("stop"), Some(Order::Stop)));
        let hold = Way {
            send: false,
            receive: false,
        };
        assert!(matches!(parse("way inactive"), Some(Order::Way(w)) if w == hold));
        for bad in [
            "", "key", "key 12", "mute", "mute 2", "stop now", "way", "go",
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
    }
}
