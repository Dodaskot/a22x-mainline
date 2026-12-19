// SPDX-License-Identifier: GPL-2.0-or-later
//! Independent, expiring leases from the voice path and proximity helper.
//! The sole panel writer does not change brightness or request DPMS on.
use crate::platform::write_once;
#[cfg(not(feature = "native-r"))]
use crate::process::{bounded_output, command};
use crate::process::{nonblocking, parent, poll, ready};
use crate::{invalid, stopping, Result};
use std::ffi::CString;
#[cfg(not(feature = "native-r"))]
use std::fs::OpenOptions;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
#[cfg(not(feature = "native-r"))]
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(not(feature = "native-r"))]
const TCP: &str = "e7284dc4527e25092c17ddf9caac5121fdbe4bf7a8b93d7db1b15022095cc838";
#[cfg(not(feature = "native-r"))]
const AA: &str = "fb2943e4eb2044d621d893eaef0990fa1b7a8be5b47e3174d2d862a7cd9b2297";
const COMPATIBLE: &str = "firmware/devicetree/base/display-ml/dsi-ml@14013000/panel@0/compatible";
const BACKLIGHT: &str = "class/backlight/14013000.dsi-ml.0";
const LEASE: Duration = Duration::from_secs(6);

fn native(root: &Path) -> Result<()> {
    if fs::read(root.join(COMPATIBLE))? != b"jdi,hx83112f-a22x\x00"
        || fs::read(root.join(BACKLIGHT).join("max_brightness"))? != b"255\n"
    {
        return Err(invalid("unsupported panel"));
    }
    Ok(())
}

fn helper() -> Result<Command> {
    let mut c = Command::new(std::env::current_exe()?);
    c.env_clear()
        .env("PATH", "/bin:/usr/bin")
        .current_dir("/")
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(c)
}
fn fifo(fd: RawFd) -> Result<(libc::dev_t, libc::ino_t)> {
    // SAFETY: fstat fills the output on success. Never read uninitialized bytes.
    unsafe {
        let mut st = std::mem::MaybeUninit::uninit();
        if libc::fstat(fd, st.as_mut_ptr()) < 0 {
            return Err(io::Error::last_os_error());
        }
        let st = st.assume_init();
        if st.st_mode & libc::S_IFMT != libc::S_IFIFO {
            return Err(invalid("expected pipe"));
        }
        Ok((st.st_dev, st.st_ino))
    }
}
fn pipe() -> Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: exactly two output slots. Both returned descriptors are owned.
    unsafe {
        if libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])))
    }
}

pub struct Feed {
    stream: Option<File>,
    proc: Option<Child>,
    previous: Option<(bool, Instant)>,
}
impl Feed {
    pub fn voice() -> Result<Self> {
        let pid = parent();
        if pid <= 1 {
            return Err(invalid("voice parent"));
        }
        native(Path::new("/sys"))?;
        let mut proc = helper()?
            .arg("--earpiece-signal")
            .arg(pid.to_string())
            .stdin(Stdio::piped())
            .spawn()?;
        let input: OwnedFd = proc
            .stdin
            .take()
            .ok_or_else(|| invalid("voice output"))?
            .into();
        Self::new(input, proc)
    }
    fn panel() -> Result<Self> {
        let (rd, wr) = pipe()?;
        let fd = rd.as_raw_fd();
        if fd < 3 {
            return Err(invalid("invalid descriptor"));
        }
        let mut c = helper()?;
        c.arg("--earpiece-panel")
            .arg(fd.to_string())
            .stdin(Stdio::inherit());
        // SAFETY: owned pipe reader remains live until spawn returns. Only
        // this reader and the inherited voice input cross the exec boundary.
        unsafe {
            c.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        Self::new(wr, c.spawn()?)
    }
    fn new(fd: OwnedFd, proc: Child) -> Result<Self> {
        let feed = Self {
            stream: Some(File::from(fd)),
            proc: Some(proc),
            previous: None,
        };
        nonblocking(feed.stream.as_ref().unwrap().as_raw_fd())?;
        Ok(feed)
    }
    pub fn alive(&mut self) -> Result<()> {
        if self
            .proc
            .as_mut()
            .ok_or_else(|| invalid("missing panel helper"))?
            .try_wait()?
            .is_some()
        {
            return Err(invalid("panel helper stopped"));
        }
        Ok(())
    }
    pub fn send(&mut self, value: bool) -> Result<()> {
        self.alive()?;
        if self
            .previous
            .is_some_and(|(v, t)| v == value && (!value || t.elapsed() < Duration::from_secs(1)))
        {
            return Ok(());
        }
        let f = self
            .stream
            .as_mut()
            .ok_or_else(|| invalid("missing pipe"))?;
        if f.write(if value { b"1" } else { b"0" })? != 1 {
            return Err(invalid("panel pipe closed"));
        }
        self.previous = Some((value, Instant::now()));
        Ok(())
    }
}
impl Drop for Feed {
    fn drop(&mut self) {
        // Closing the original voice pipe releases the mask even when the
        // other helper is waiting on a sensor query. Never kill its writer.
        self.stream = None;
        if let Some(mut child) = self.proc.take() {
            let _ = std::thread::Builder::new()
                .name("panel-wait".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

struct Panel {
    drm: PathBuf,
    light: PathBuf,
    watch: Option<File>,
}
impl Panel {
    fn new(root: &Path) -> Result<Self> {
        native(root)?;
        let connectors: Vec<_> = (0..=1)
            .map(|i| root.join(format!("class/drm/card{i}-DSI-1")))
            .filter(|path| path.exists())
            .collect();
        if connectors.len() != 1 {
            return Err(invalid("panel count"));
        }
        Ok(Self {
            drm: connectors[0].clone(),
            light: root.join(BACKLIGHT),
            watch: None,
        })
    }
    fn power(&self) -> PathBuf {
        self.light.join("bl_power")
    }
    fn valid(&self, power: &[u8]) -> Result<bool> {
        for _ in 0..2 {
            if fs::read(self.drm.join("status"))? != b"connected\n"
                || fs::read(self.drm.join("dpms"))? != b"On\n"
                || fs::read(self.drm.join("enabled"))? != b"enabled\n"
                || fs::read(self.power())? != power
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
    fn foreign(&self) -> Result<bool> {
        Ok(ready(
            self.watch
                .as_ref()
                .ok_or_else(|| invalid("panel watch"))?
                .as_raw_fd(),
            0,
        )? != 0)
    }
    fn begin(&mut self) -> Result<()> {
        let brightness = fs::read_to_string(self.light.join("brightness"))?;
        if !matches!(brightness.trim().parse::<u8>(), Ok(1..=255)) || !self.valid(b"0\n")? {
            return Ok(());
        }
        let path =
            CString::new(self.power().as_os_str().as_bytes()).map_err(|_| invalid("panel path"))?;
        // SAFETY: create one owned watch. C string remains valid for the call.
        let file = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            let file = File::from_raw_fd(fd);
            let mask = libc::IN_MODIFY
                | libc::IN_ATTRIB
                | libc::IN_CLOSE_WRITE
                | libc::IN_DELETE_SELF
                | libc::IN_MOVE_SELF;
            if libc::inotify_add_watch(fd, path.as_ptr(), mask) < 0 {
                return Err(io::Error::last_os_error());
            }
            file
        };
        if ready(file.as_raw_fd(), 0)? != 0
            || !self.valid(b"0\n")?
            || ready(file.as_raw_fd(), 0)? != 0
        {
            return Ok(());
        }
        write_once(&self.power(), b"4\n")?;
        self.watch = Some(file);
        if self.foreign()? {
            let _ = self.watch.as_mut().unwrap().read(&mut [0u8; 4096])?;
        }
        Ok(())
    }
    fn still_owned(&self) -> Result<bool> {
        Ok(self.watch.is_some() && !self.foreign()? && self.valid(b"4\n")? && !self.foreign()?)
    }
    fn release(&mut self) -> Result<()> {
        if self.watch.is_none() {
            return Ok(());
        }
        let result = (|| {
            for n in 0..4 {
                if !self.still_owned()? {
                    return Ok(());
                }
                if n < 3 {
                    std::thread::sleep(Duration::from_millis(40))
                }
            }
            write_once(&self.power(), b"0\n")
        })();
        self.watch = None;
        result
    }
}
impl Drop for Panel {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

fn grant(bytes: &[u8], now: Instant) -> Result<Option<Instant>> {
    if bytes.is_empty() || !bytes.iter().all(|b| matches!(*b, b'0' | b'1')) {
        return Err(invalid("panel lease"));
    }
    Ok((bytes.last() == Some(&b'1')).then_some(now + LEASE))
}

fn watch(mut gate: Panel, controller: RawFd, voice: RawFd) -> Result<()> {
    let mut fds = [controller, voice].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    let mut until = [None, None];
    let mut before = false;
    while !stopping() {
        poll(&mut fds, if gate.watch.is_some() { 125 } else { 500 })?;
        for (i, p) in fds.iter().enumerate() {
            if p.revents == 0 {
                continue;
            }
            if p.revents != libc::POLLIN {
                return gate.release();
            }
            let mut buf = [0; 4096];
            // SAFETY: the two FIFO descriptors were validated in guard().
            // This process is the only reader, and buf has the given length.
            let n = unsafe { libc::read(p.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return gate.release();
            }
            until[i] = grant(&buf[..n as usize], Instant::now())?;
        }
        let now = Instant::now();
        let active = !stopping() && until.iter().all(|v| v.is_some_and(|t| t > now));
        if active && !before {
            gate.begin()?;
        } else if before && !active {
            gate.release()?;
        } else if gate.watch.is_some() && !gate.still_owned()? {
            gate.watch = None;
        }
        before = active;
    }
    gate.release()
}
pub fn guard(controller: i32) -> Result<()> {
    if fifo(0)? == fifo(controller)? {
        return Err(invalid("same writer"));
    }
    watch(Panel::new(Path::new("/sys"))?, controller, 0)
}

#[cfg(not(feature = "native-r"))]
fn controller(path: &Path) -> Result<bool> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let st = f.metadata()?;
    if !st.is_file() || st.len() > 250_000 {
        return Err(invalid("controller file"));
    }
    let mut c = command("/usr/bin/sha256sum");
    c.stdin(Stdio::from(f));
    let out = bounded_output(c, 500, 128)?;
    match out.get(..64) {
        Some(digest) if digest == AA.as_bytes() => Ok(true),
        Some(digest) if digest == TCP.as_bytes() => Ok(false),
        _ => Err(invalid("unsupported controller")),
    }
}

pub fn signals(owner: u32) -> Result<()> {
    fifo(0)?;
    native(Path::new("/sys"))?;
    #[cfg(not(feature = "native-r"))]
    let modern = controller(&std::env::current_exe()?.with_file_name("a22x-modemd.py"))?;
    #[cfg(feature = "native-r")]
    let modern = true;
    crate::sensor::run(owner, modern, Feed::panel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Tree;

    fn panel() -> (Tree, Panel) {
        let t = Tree::new();
        t.file(COMPATIBLE, b"jdi,hx83112f-a22x\x00");
        for (name, data) in [
            ("max_brightness", "255\n"),
            ("brightness", "20\n"),
            ("bl_power", "0\n"),
        ] {
            t.file(&format!("{BACKLIGHT}/{name}"), data);
        }
        for (name, data) in [
            ("status", "connected\n"),
            ("enabled", "enabled\n"),
            ("dpms", "On\n"),
        ] {
            t.file(&format!("class/drm/card1-DSI-1/{name}"), data);
        }
        let p = Panel::new(t.path()).unwrap();
        (t, p)
    }

    #[test]
    fn leases_expire_and_validate_all_bytes() {
        let now = Instant::now();
        assert_eq!(
            grant(b"0101", now).unwrap(),
            Some(now + Duration::from_secs(6))
        );
        assert_eq!(grant(b"110", now).unwrap(), None);
        for invalid in [b"".as_slice(), b"2", b"1\n", b"x1", b"10\x00"] {
            assert!(grant(invalid, now).is_err())
        }
    }

    #[test]
    fn only_exact_native_single_panel_is_supported() {
        let (t, _p) = panel();
        t.file(COMPATIBLE, b"jdi,hx83112f-a22x");
        assert!(Panel::new(t.path()).is_err());
        t.file(COMPATIBLE, b"jdi,hx83112f-a22x\x00");
        t.file(&format!("{BACKLIGHT}/max_brightness"), "1023\n");
        assert!(Panel::new(t.path()).is_err());
        t.file(&format!("{BACKLIGHT}/max_brightness"), "255\n");
        t.file("class/drm/card0-DSI-1/status", "connected\n");
        assert!(Panel::new(t.path()).is_err());
    }

    #[test]
    fn release_restores_only_owned_backlight() {
        let (_t, mut p) = panel();
        p.begin().unwrap();
        assert!(p.still_owned().unwrap());
        assert_eq!(fs::read(p.power()).unwrap(), b"4\n");
        p.release().unwrap();
        assert_eq!(fs::read(p.power()).unwrap(), b"0\n");
        assert_eq!(fs::read(p.light.join("brightness")).unwrap(), b"20\n");
        assert_eq!(fs::read(p.drm.join("dpms")).unwrap(), b"On\n");
    }

    #[test]
    fn same_value_external_writer_and_display_off_override_mask() {
        for foreign in [true, false] {
            let (_t, mut p) = panel();
            p.begin().unwrap();
            if foreign {
                fs::write(p.power(), b"4\n").unwrap();
            } else {
                fs::write(p.drm.join("dpms"), b"Off\n").unwrap();
            }
            p.release().unwrap();
            assert_eq!(fs::read(p.power()).unwrap(), b"4\n");
            assert!(p.watch.is_none());
        }
    }

    #[test]
    fn dark_or_unconnected_panel_is_untouched() {
        let (_t, mut p) = panel();
        for level in ["0\n", "256\n", "unknown\n"] {
            fs::write(p.light.join("brightness"), level).unwrap();
            p.begin().unwrap();
            assert!(p.watch.is_none());
        }
        fs::write(p.light.join("brightness"), "100\n").unwrap();
        fs::write(p.drm.join("status"), "disconnected\n").unwrap();
        p.begin().unwrap();
        assert!(p.watch.is_none());
        assert_eq!(fs::read(p.power()).unwrap(), b"0\n");
    }

    #[test]
    fn losing_either_writer_releases_mask() {
        for which in [0, 1] {
            let (_t, p) = panel();
            let power = p.power();
            let (r1, w1) = pipe().unwrap();
            let (r2, w2) = pipe().unwrap();
            let mut out = [Some(File::from(w1)), Some(File::from(w2))];
            assert_ne!(fifo(r1.as_raw_fd()).unwrap(), fifo(r2.as_raw_fd()).unwrap());
            let task = std::thread::spawn(move || watch(p, r1.as_raw_fd(), r2.as_raw_fd()));
            out[0].as_mut().unwrap().write_all(b"1").unwrap();
            std::thread::sleep(Duration::from_millis(25));
            assert_eq!(fs::read(&power).unwrap(), b"0\n");
            out[1].as_mut().unwrap().write_all(b"1").unwrap();
            let deadline = Instant::now() + Duration::from_secs(4);
            while fs::read(&power).unwrap() != b"4\n" && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(fs::read(&power).unwrap(), b"4\n");
            out[which] = None;
            task.join().unwrap().unwrap();
            assert_eq!(fs::read(&power).unwrap(), b"0\n");
        }
    }

    #[cfg(not(feature = "native-r"))]
    #[test]
    fn controller_file_refuses_symlink_oversize_or_unknown_version() {
        let t = Tree::new();
        let file = t.path().join("controller");
        t.file("controller", vec![0; 250001]);
        assert!(controller(&file).is_err());
        t.file("controller", "unknown");
        let link = t.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(controller(&link).is_err());
        assert!(controller(&file).is_err());
    }
}
