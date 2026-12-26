// SPDX-License-Identifier: GPL-2.0-or-later
//! The sound of a headset. On this phone it goes through memory which the
//! Bluetooth chip shares with the processor, and a helper which calls of the
//! modem use as well knows how. It gets one end of a stream socket: samples
//! of 16 bits, one channel, both ways. A byte on its pipes tells the steps.
use crate::sound::{Microphone, Speaker};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::Shutdown,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

const NAME: &str = "libexec/a22x-hfp/hfp-select";
const SELECTED: &str = "/run/a22x-selected";
const FRAME: Duration = Duration::from_millis(20);
/// A helper which does not hear its end is stopped after this.
const GOODBYE: Duration = Duration::from_millis(500);
/// The microphone paces the call. Without a sample for so long it is gone.
const SILENT: Duration = Duration::from_secs(1);

/// Of the same installation as this program.
pub fn program() -> Option<PathBuf> {
    let own = std::env::current_exe().ok();
    // lib/a22x-modem/a22x-wifi-voice
    let near = own.and_then(|p| Some(p.ancestors().nth(3)?.join(NAME)));
    let all = [near, Some(Path::new(SELECTED).join(NAME))];
    all.into_iter().flatten().find(|p| p.is_file())
}

/// Our end of the sound.
#[derive(Debug)]
pub struct Bridge(UnixStream);

/// The helper keeps one rate while calls of either codec come and go.
pub const RATE: u32 = 16_000;

impl Bridge {
    /// rate: of the call, the same or half of the other one.
    pub fn speaker(self: &Arc<Self>, rate: u32) -> Option<Box<dyn Speaker>> {
        let half = half(rate)?;
        Some(Box::new(Mouth {
            bridge: self.clone(),
            due: None,
            half,
            last: 0,
        }))
    }
    pub fn microphone(self: &Arc<Self>, rate: u32) -> Option<Box<dyn Microphone>> {
        Some(Box::new(Ear(self.clone(), half(rate)?)))
    }
}

fn half(rate: u32) -> Option<bool> {
    match rate {
        RATE => Some(false),
        r if 2 * r == RATE => Some(true),
        _ => None,
    }
}

/// The helper takes what comes and never holds us up, so the frames of the
/// other side need a clock of their own.
struct Mouth {
    bridge: Arc<Bridge>,
    due: Option<Instant>,
    half: bool,
    last: i16,
}
struct Ear(Arc<Bridge>, bool);

fn middle(a: i16, b: i16) -> i16 {
    ((i32::from(a) + i32::from(b)) / 2) as i16
}

impl Mouth {
    fn octets(&mut self, sound: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 * sound.len());
        for &s in sound {
            if self.half {
                out.extend(middle(self.last, s).to_le_bytes());
                self.last = s;
            }
            out.extend(s.to_le_bytes());
        }
        out
    }
}

impl Speaker for Mouth {
    fn write(&mut self, sound: &[i16]) -> bool {
        let now = Instant::now();
        // After a pause of any kind it starts anew instead of catching up.
        let due = self.due.filter(|d| *d + FRAME > now).unwrap_or(now);
        std::thread::sleep(due.saturating_duration_since(now));
        self.due = Some(due + FRAME);
        let data = self.octets(sound);
        // SAFETY: data is valid for its length.
        let sent = unsafe {
            let flags = libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL;
            libc::send(
                self.bridge.0.as_raw_fd(),
                data.as_ptr().cast(),
                data.len(),
                flags,
            )
        };
        // Half of a sample would swap the octets of all which follow.
        match usize::try_from(sent) {
            Ok(size) => size % 2 == 0,
            Err(_) => io::Error::last_os_error().kind() == ErrorKind::WouldBlock,
        }
    }
}

impl Microphone for Ear {
    fn read(&mut self, sound: &mut [i16]) -> bool {
        let step = 1 + usize::from(self.1);
        let mut data = vec![0; 2 * step * sound.len()];
        if (&self.0 .0).read_exact(&mut data).is_err() {
            return false;
        }
        let all = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b));
        let all: Vec<i16> = all.collect();
        for (to, from) in sound.iter_mut().zip(all.chunks_exact(step)) {
            *to = middle(from[0], from[step - 1]);
        }
        true
    }
}

/// The running helper.
pub struct Link {
    child: Child,
    words: ChildStdin,
    answers: ChildStdout,
    bridge: Arc<Bridge>,
}

impl Link {
    pub fn start(program: &Path, address: &str) -> io::Result<Self> {
        let (near, far) = UnixStream::pair()?;
        near.set_read_timeout(Some(SILENT))?;
        let far = OwnedFd::from(far);
        let fd = far.as_raw_fd();
        let mut helper = Command::new(program);
        helper
            .env("A22X_HEADSET", address)
            .env("A22X_HFP_SOUND", format!("{fd}:{RATE}"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        // SAFETY: one plain call between fork and exec. Only the child loses
        // the flag, and it needs this descriptor.
        unsafe {
            helper.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
                0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            });
        }
        let mut child = helper.spawn()?;
        let missing = || io::Error::from(ErrorKind::BrokenPipe);
        let words = child.stdin.take().ok_or_else(missing)?;
        let answers = child.stdout.take().ok_or_else(missing)?;
        // SAFETY: a plain call on our own descriptor.
        unsafe { libc::fcntl(answers.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        Ok(Self {
            child,
            words,
            answers,
            bridge: Arc::new(Bridge(near)),
        })
    }

    pub fn bridge(&self) -> Arc<Bridge> {
        self.bridge.clone()
    }

    pub fn say(&mut self, word: u8) -> io::Result<()> {
        self.words.write_all(&[word])
    }

    /// Its next word. None: nothing new. An error is its end.
    pub fn heard(&mut self) -> io::Result<Option<u8>> {
        let mut word = [0];
        match self.answers.read(&mut word) {
            Ok(0) => Err(ErrorKind::UnexpectedEof.into()),
            Ok(_) => Ok(Some(word[0])),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // Before our end of the sound goes, which would look like a fault.
        let _ = self.say(b'q');
        let end = Instant::now() + GOODBYE;
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= end {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(FRAME);
        }
        // Whoever still waits for its microphone.
        let _ = self.bridge.0.shutdown(Shutdown::Both);
    }
}
