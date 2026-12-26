// SPDX-License-Identifier: GPL-2.0-or-later
//! Whether Wi-Fi keeps its connection in the next sleep.
//!
//! The kernel drops the network before every sleep unless Wake-on-WLAN is set.
//! That is right for a phone whose calls come over LTE: the modem wakes it, and
//! a silent Wi-Fi costs nothing. While a line is registered over Wi-Fi, a call
//! comes only through that connection, so it stays and its packets wake the
//! phone. The setting belongs to the radio: it covers wlan0 and wlan1.
use crate::files::Files;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// The telephone service keeps this file while a line is on Wi-Fi.
const LINE: &str = "/run/a22x/wifi-calling-line";
/// We set it, so we also take it back. A setting of the user is left alone.
const OURS: &str = "/run/a22x-wowlan";
const RADIO: &str = "/sys/class/net/wlan0/phy80211/index";

const CONTROL: u16 = 16; // GENL_ID_CTRL
const GET_FAMILY: u8 = 3;
const FAMILY_ID: u16 = 1;
const FAMILY_NAME: u16 = 2;
const SET_WOWLAN: u8 = 74;
const WIPHY: u16 = 1;
const TRIGGERS: u16 = 117;
const TRIGGER_ANY: u16 = 1;
const NESTED: u16 = 0x8000;

fn attribute(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut out = ((data.len() + 4) as u16).to_ne_bytes().to_vec();
    out.extend(kind.to_ne_bytes());
    out.extend(data);
    out.resize(out.len().next_multiple_of(4), 0);
    out
}

fn message(family: u16, command: u8, attributes: &[u8]) -> Vec<u8> {
    let mut out = ((20 + attributes.len()) as u32).to_ne_bytes().to_vec();
    out.extend(family.to_ne_bytes());
    out.extend(((libc::NLM_F_REQUEST | libc::NLM_F_ACK) as u16).to_ne_bytes());
    out.extend(1u32.to_ne_bytes());
    out.extend(0u32.to_ne_bytes());
    out.extend([command, 1, 0, 0]);
    out.extend(attributes);
    out
}

fn request(family: u16, wiphy: u32, on: bool) -> Vec<u8> {
    let mut attributes = attribute(WIPHY, &wiphy.to_ne_bytes());
    if on {
        attributes.extend(attribute(NESTED | TRIGGERS, &attribute(TRIGGER_ANY, &[])));
    }
    message(family, SET_WOWLAN, &attributes)
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn half(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_ne_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// The messages of one datagram: a family number, and the verdict if any.
fn answer(data: &[u8]) -> (Option<u16>, Option<i32>) {
    let (mut family, mut verdict, mut at) = (None, None, 0);
    while let (Some(length), Some(kind)) = (word(data, at), half(data, at + 4)) {
        let end = at + length as usize;
        if length < 16 || end > data.len() {
            break;
        }
        if kind == libc::NLMSG_ERROR as u16 {
            verdict = word(data, at + 16).map(|e| e as i32);
        } else if kind == CONTROL {
            let mut a = at + 20;
            while let (Some(size), Some(name)) = (half(&data[..end], a), half(&data[..end], a + 2))
            {
                if name == FAMILY_ID {
                    family = half(&data[..end], a + 4);
                }
                if size < 4 {
                    break;
                }
                a += usize::from(size).next_multiple_of(4);
            }
        }
        at = end.next_multiple_of(4);
    }
    (family, verdict)
}

/// One request and everything up to its verdict.
fn talk(socket: &OwnedFd, bytes: &[u8]) -> io::Result<Option<u16>> {
    // SAFETY: the buffer is live for the call.
    let sent = unsafe { libc::send(socket.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), 0) };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut family = None;
    loop {
        let mut data = [0u8; 8192];
        // SAFETY: as above, with the size of the buffer.
        let n = unsafe { libc::recv(socket.as_raw_fd(), data.as_mut_ptr().cast(), data.len(), 0) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        let (found, verdict) = answer(&data[..n as usize]);
        family = family.or(found);
        match verdict {
            Some(0) => return Ok(family),
            Some(error) => return Err(io::Error::from_raw_os_error(-error)),
            None if n == 0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            None => {}
        }
    }
}

fn set(wiphy: u32, on: bool) -> io::Result<()> {
    // SAFETY: a new descriptor, owned at once.
    let socket = unsafe {
        let fd = libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_GENERIC,
        );
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd)
    };
    let limit = libc::timeval {
        tv_sec: 2,
        tv_usec: 0,
    };
    // SAFETY: the option takes a timeval. The sleep must not wait for ever.
    unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const limit).cast(),
            size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    let name = attribute(FAMILY_NAME, b"nl80211\0");
    let family = talk(&socket, &message(CONTROL, GET_FAMILY, &name))?;
    let family = family.ok_or(io::ErrorKind::NotFound)?;
    talk(&socket, &request(family, wiphy, on)).map(drop)
}

/// Before every sleep. True: the connection stays.
pub fn before_sleep(files: &Files) -> bool {
    choose(files, set)
}

fn choose(files: &Files, set: impl FnOnce(u32, bool) -> io::Result<()>) -> bool {
    let (line, ours) = (files.exists(LINE), files.exists(OURS));
    let Ok(wiphy) = files.text(RADIO).parse() else {
        return false;
    };
    if !line && !ours {
        return false;
    }
    match set(wiphy, line) {
        Ok(()) if line => {
            let _ = std::fs::write(files.path(OURS), "");
        }
        Ok(()) => {
            let _ = std::fs::remove_file(files.path(OURS));
        }
        Err(e) => {
            eprintln!("a22x-system: Wake-on-WLAN: {e}");
            return !line;
        }
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::testing::Tree;
    use std::cell::RefCell;

    #[test]
    fn requests_are_those_of_the_kernel() {
        // Length, family 0x1c, flags, sequence, port, command 74 version 1,
        // attribute 1 = 3, nested attribute 117 with the empty attribute 1.
        let on: [u8; 36] = [
            36, 0, 0, 0, 0x1c, 0, 5, 0, 1, 0, 0, 0, 0, 0, 0, 0, 74, 1, 0, 0, 8, 0, 1, 0, 3, 0, 0,
            0, 8, 0, 117, 0x80, 4, 0, 1, 0,
        ];
        assert_eq!(request(0x1c, 3, true), on);
        let mut off = on[..28].to_vec();
        off[0] = 28;
        assert_eq!(request(0x1c, 3, false), off);
    }

    #[test]
    fn answers_are_read_and_broken_ones_end() {
        let mut data = message(CONTROL, 1, &attribute(FAMILY_NAME, b"nl80211\0"));
        data.extend(attribute(FAMILY_ID, &0x1cu16.to_ne_bytes()));
        let length = data.len() as u32;
        data[..4].copy_from_slice(&length.to_ne_bytes());
        assert_eq!(answer(&data), (Some(0x1c), None));
        let mut verdict = 36u32.to_ne_bytes().to_vec();
        verdict.extend((libc::NLMSG_ERROR as u16).to_ne_bytes());
        verdict.resize(16, 0);
        verdict.extend((-19i32).to_ne_bytes());
        verdict.resize(36, 0);
        assert_eq!(answer(&verdict), (None, Some(-19)));
        for cut in 0..data.len() {
            assert_eq!(answer(&data[..cut]), (None, None));
        }
        assert_eq!(answer(&[0; 64]), (None, None));
    }

    #[test]
    fn the_connection_stays_only_for_a_line_on_wifi() {
        let tree = Tree::new();
        tree.add(RADIO, "3\n");
        tree.add("/run/a22x/other", "");
        let files = tree.files();
        let calls = RefCell::new(Vec::new());
        let step = |works: bool| {
            choose(&files, |wiphy, on| {
                calls.borrow_mut().push((wiphy, on));
                if works {
                    Ok(())
                } else {
                    Err(io::ErrorKind::Other.into())
                }
            })
        };
        // Nothing of ours: a setting of the user stays.
        assert!(!step(true));
        assert!(calls.borrow().is_empty());
        tree.add(LINE, "");
        assert!(step(true));
        assert!(step(true));
        // The radio lost it with a restart of Wi-Fi; a refusal is no success.
        assert!(!step(false));
        std::fs::remove_file(files.path(LINE)).unwrap();
        assert!(!step(true));
        assert!(!step(true));
        assert_eq!(
            *calls.borrow(),
            [(3, true), (3, true), (3, true), (3, false)]
        );
        // Without a radio there is nothing to ask.
        tree.add(LINE, "");
        tree.add(RADIO, "");
        assert!(!step(true));
        assert_eq!(calls.borrow().len(), 4);
    }
}
