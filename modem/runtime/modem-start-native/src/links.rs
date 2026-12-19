// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{Error, Result, ensure, files};
use a22x_boot_state_native::{Link, Links, observation};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const NETWORK: &str = "/sys/class/net";
// Keep the historical pair in order. Include the optional second IMS link.
const INTERFACES: [&str; 3] = ["a22x1", "a22x0", "a22x2"];
fn inventory(names: impl IntoIterator<Item = Result<String>>) -> Result<[bool; 3]> {
    let mut present = [false; 3];
    let mut loopback = false;
    for name in names {
        let name = name?;
        if name == "lo" {
            loopback = true
        }
        if let Some(slot) = INTERFACES.iter().position(|&n| n == name) {
            ensure(!present[slot])?;
            present[slot] = true;
        } else if name
            .strip_prefix("a22x")
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|v| v.is_ascii_digit()))
        {
            return Err(Error::Links);
        }
    }
    ensure(loopback)?;
    Ok(present)
}
fn names() -> Result<[bool; 3]> {
    inventory(
        std::fs::read_dir(NETWORK)
            .map_err(|_| Error::Links)?
            .map(|e| {
                e.map_err(|_| Error::Links)?
                    .file_name()
                    .into_string()
                    .map_err(|_| Error::Links)
            }),
    )
}

fn sample(name: &str) -> Result<Link> {
    let index = format!("{NETWORK}/{name}/ifindex");
    let flags = format!("{NETWORK}/{name}/flags");
    let before = files::read(&index, 32)?;
    let link = observation::link(&before, &files::read(&flags, 32)?)?;
    ensure(files::read(&index, 32)? == before)?;
    Ok(link)
}
pub(super) fn links() -> Result<Links<3>> {
    let before = names()?;
    let mut result = [None; 3];
    for (i, &present) in before.iter().enumerate() {
        if present {
            result[i] = Some(sample(INTERFACES[i])?);
        }
    }
    ensure(names()? == before)?;
    Ok(result)
}
pub(super) fn down(slot: usize, ifindex: u32) -> Result<()> {
    let name = *INTERFACES.get(slot).ok_or(Error::Links)?;
    ensure(ifindex > 0 && sample(name)? == Link { ifindex, up: true })?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut child = Command::new("/usr/sbin/ip")
        .args(["link", "set", "dev", name, "down"])
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| Error::Links)?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return ensure(status.success() && sample(name)? == Link { ifindex, up: false });
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Links);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn list(s: &str) -> Result<[bool; 3]> {
        inventory(s.split_ascii_whitespace().map(|n| Ok(n.to_owned())))
    }
    #[test]
    fn exact_interface_names_and_order() {
        assert_eq!(list("lo usb0 a22x0").unwrap(), [false, true, false]);
        assert_eq!(
            list("lo a22x1 wlan0 a22x-ims").unwrap(),
            [true, false, false]
        );
        assert_eq!(list("lo a22x0 a22x1").unwrap(), [true, true, false]);
        assert_eq!(list("lo a22x2 a22x0 a22x1").unwrap(), [true; 3]);
        assert_eq!(list("lo a22x2").unwrap(), [false, false, true]);
        for bad in ["", "a22x0", "lo a22x1 a22x1", "lo a22x3", "lo a22x01"] {
            assert!(list(bad).is_err());
        }
        assert!(inventory([Ok("lo".to_owned()), Err(Error::Unknown)]).is_err());
    }
}
