// SPDX-License-Identifier: GPL-2.0-or-later
//! The original kernel transport requires exactly one SIPC RX reader
//! before activation. It drains into an ephemeral, fixed-size buffer.
use crate::{Error, Result, ensure};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const PATH: &str = "/sys/kernel/debug/a22x_ccci_runtime_probe/sipc-rx";
const WAIT: u8 = 0;
const LIVE: u8 = 1;
const DONE: u8 = 2;
const FAILED: u8 = 3;

fn drain(status: &AtomicU8) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut fd = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
            .open(PATH)
        {
            Ok(fd) => break fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(e) => return Err(e),
        }
    };
    status.store(LIVE, Ordering::Release);
    let mut buf = [0u8; 4096];
    loop {
        match fd.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => buf[..n].fill(0),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

pub(super) struct Reader(Arc<AtomicU8>);
impl Reader {
    pub(super) fn begin() -> Result<Self> {
        let value = Arc::new(AtomicU8::new(WAIT));
        let status = value.clone();
        let (sender, ready) = std::sync::mpsc::sync_channel(0);
        // The lifetime of the only drain thread is that of this service
        // process. No restart after open, EOF or a failed stream.
        thread::Builder::new()
            .name("a22x-sipc-rx".into())
            .stack_size(128 << 10)
            .spawn(move || {
                if sender.send(()).is_err() {
                    return;
                }
                let result = drain(&status);
                status.store(
                    if result.is_ok() { DONE } else { FAILED },
                    Ordering::Release,
                );
            })
            .map_err(|_| Error::Unknown)?;
        ready
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| Error::Unknown)?;
        Ok(Self(value))
    }
    pub(super) fn online(&self) -> Result<bool> {
        match self.0.load(Ordering::Acquire) {
            WAIT => Ok(false),
            LIVE => Ok(true),
            _ => Err(Error::Unknown),
        }
    }
    pub(super) fn healthy(&self) -> Result<()> {
        ensure(self.online()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_current_live_reader_counts() {
        let status = Arc::new(AtomicU8::new(WAIT));
        let reader = Reader(status.clone());
        assert_eq!(reader.online(), Ok(false));
        assert!(reader.healthy().is_err());
        status.store(LIVE, Ordering::Release);
        reader.healthy().unwrap();
        for value in [DONE, FAILED, 255] {
            status.store(value, Ordering::Release);
            assert!(reader.online().is_err());
        }
    }
}
