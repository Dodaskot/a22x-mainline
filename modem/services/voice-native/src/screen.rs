// SPDX-License-Identifier: GPL-2.0-or-later
//! Independent, expiring leases from the voice path and proximity helper.
//! The sole panel writer does not change brightness or request DPMS on.
use crate::platform::write_once;
use crate::process::{nonblocking, parent, poll, ready};
use crate::{invalid, stopping, Result};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const COMPATIBLE: &str = "firmware/devicetree/base/display-ml/dsi-ml@14013000/panel@0/compatible";
const BACKLIGHT: &str = "class/backlight/14013000.dsi-ml.0";
const LEASE: Duration = Duration::from_secs(6);
/// From the sensor worker only: not granted, and the sensor has read far.
const FAR: u8 = b'f';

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
    /// Revoke, and let the next approach darken a dismissed screen again.
    pub fn far(&mut self) -> Result<()> {
        self.alive()?;
        let f = self
            .stream
            .as_mut()
            .ok_or_else(|| invalid("missing pipe"))?;
        if f.write(&[FAR])? != 1 {
            return Err(invalid("panel pipe closed"));
        }
        self.previous = Some((false, Instant::now()));
        Ok(())
    }
}
impl Drop for Feed {
    fn drop(&mut self) {
        // Closing the original voice pipe releases the mask even when the
        // other helper is waiting on a sensor query. Never kill its writer.
        self.stream = None;
        if let Some(mut child) = self.proc.take() {
            // A killed helper could not give the light back itself.
            if matches!(child.try_wait(), Ok(Some(status)) if !status.success()) {
                let _ = relight(Path::new("/sys"));
                return;
            }
            let _ = std::thread::Builder::new()
                .name("panel-wait".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

/// Input nodes with a power key. A press must give the light back at once,
/// also for the menu of a long press. Reading does not take keys from others.
struct PowerKeys(Vec<File>);
impl PowerKeys {
    const KEY: usize = 116;

    fn open(sys: &Path, dev: &Path) -> Self {
        let mut found = Vec::new();
        for entry in fs::read_dir(sys.join("class/input")).into_iter().flatten() {
            let Ok(name) = entry.map(|e| e.file_name()) else {
                continue;
            };
            let keys = sys
                .join("class/input")
                .join(&name)
                .join("device/capabilities/key");
            if !name.as_bytes().starts_with(b"event")
                || !fs::read_to_string(keys).is_ok_and(|s| Self::listed(&s))
            {
                continue;
            }
            let node = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW)
                .open(dev.join("input").join(&name));
            found.extend(node);
        }
        found.truncate(8);
        Self(found)
    }
    /// The kernel prints words of a long, the highest first.
    fn listed(bitmap: &str) -> bool {
        let bits = usize::BITS as usize;
        bitmap
            .split_whitespace()
            .rev()
            .nth(Self::KEY / bits)
            .and_then(|word| usize::from_str_radix(word, 16).ok())
            .is_some_and(|word| word >> (Self::KEY % bits) & 1 == 1)
    }
    /// Read what one node has. An unplugged or broken node is not used again.
    fn pressed(&mut self, index: usize) -> bool {
        const SIZE: usize = std::mem::size_of::<libc::input_event>();
        const TAIL: usize = SIZE - 8;
        let mut data = [0; SIZE * 32];
        let Ok(n) = self.0[index].read(&mut data) else {
            self.0.remove(index);
            return false;
        };
        if n == 0 {
            self.0.remove(index);
        }
        // type EV_KEY, the code, value 1 for a press
        data[..n].chunks_exact(SIZE).any(|event| {
            event[TAIL..TAIL + 2] == 1_u16.to_ne_bytes()
                && event[TAIL + 2..TAIL + 4] == (Self::KEY as u16).to_ne_bytes()
                && event[TAIL + 4..] == 1_i32.to_ne_bytes()
        })
    }
}

struct Panel {
    drm: PathBuf,
    light: PathBuf,
    watch: Option<File>,
    /// The display was switched by someone else, e.g. with the power button.
    /// It stays lit until the sensor has been far again.
    dismissed: bool,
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
            dismissed: false,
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
                    self.dismissed = true;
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

/// An enabled display that is on but has no light. DRM never leaves this
/// state itself, so it is the mask of a helper that was killed.
fn relight(root: &Path) -> Result<()> {
    let panel = Panel::new(root)?;
    for n in 0..4 {
        if !panel.valid(b"4\n")? {
            return Ok(());
        }
        if n < 3 {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    write_once(&panel.power(), b"0\n")
}

fn grant(bytes: &[u8], now: Instant) -> Result<Option<Instant>> {
    if bytes.is_empty() || !bytes.iter().all(|b| matches!(*b, b'0' | b'1' | FAR)) {
        return Err(invalid("panel lease"));
    }
    Ok((bytes.last() == Some(&b'1')).then_some(now + LEASE))
}

fn watch(mut gate: Panel, mut keys: PowerKeys, controller: RawFd, voice: RawFd) -> Result<()> {
    let mut until = [None, None];
    let mut before = false;
    while !stopping() {
        let mut fds: Vec<_> = [controller, voice]
            .into_iter()
            .chain(keys.0.iter().map(|f| f.as_raw_fd()))
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        poll(&mut fds, if gate.watch.is_some() { 125 } else { 500 })?;
        let mut press = false;
        for index in (2..fds.len()).rev().filter(|&i| fds[i].revents != 0) {
            press |= keys.pressed(index - 2);
        }
        if press && gate.watch.is_some() {
            gate.release()?;
            gate.dismissed = true;
        }
        for (i, p) in fds[..2].iter().enumerate() {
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
            let bytes = &buf[..n as usize];
            until[i] = grant(bytes, Instant::now())?;
            if bytes.contains(&FAR) {
                if i != 0 {
                    return Err(invalid("panel lease"));
                }
                gate.dismissed = false;
                // Far and the next approach may arrive in one read.
                before &= gate.watch.is_some();
            }
        }
        let now = Instant::now();
        let active = !stopping() && until.iter().all(|v| v.is_some_and(|t| t > now));
        if active && !before {
            if !gate.dismissed {
                gate.begin()?;
            }
        } else if before && !active {
            gate.release()?;
        } else if gate.watch.is_some() && !gate.still_owned()? {
            gate.watch = None;
            gate.dismissed = true;
        }
        before = active;
    }
    gate.release()
}
pub fn guard(controller: i32) -> Result<()> {
    if fifo(0)? == fifo(controller)? {
        return Err(invalid("same writer"));
    }
    let sys = Path::new("/sys");
    let keys = PowerKeys::open(sys, Path::new("/dev"));
    watch(Panel::new(sys)?, keys, controller, 0)
}

pub fn signals(owner: u32) -> Result<()> {
    fifo(0)?;
    native(Path::new("/sys"))?;
    // A mask left by a session that was killed as a whole.
    relight(Path::new("/sys"))?;
    crate::sensor::run(owner, Feed::panel)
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
        assert_eq!(grant(b"11f", now).unwrap(), None);
        assert!(grant(b"0f1", now).unwrap().is_some());
        for invalid in [b"".as_slice(), b"2", b"1\n", b"x1", b"F", b"10\x00"] {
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
            let task = std::thread::spawn(move || {
                watch(p, PowerKeys(vec![]), r1.as_raw_fd(), r2.as_raw_fd())
            });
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

    fn wait_for(power: &Path, value: &[u8]) {
        let deadline = Instant::now() + Duration::from_secs(4);
        while fs::read(power).unwrap() != value && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fs::read(power).unwrap(), value);
    }

    #[test]
    fn display_switched_off_and_on_keeps_the_light_until_the_next_approach() {
        let (_t, p) = panel();
        let (power, dpms) = (p.power(), p.drm.join("dpms"));
        let (r1, w1) = pipe().unwrap();
        let (r2, w2) = pipe().unwrap();
        let (mut sensor, mut voice) = (File::from(w1), File::from(w2));
        let task =
            std::thread::spawn(move || watch(p, PowerKeys(vec![]), r1.as_raw_fd(), r2.as_raw_fd()));
        voice.write_all(b"1").unwrap();
        sensor.write_all(b"f1").unwrap();
        wait_for(&power, b"4\n");
        // One press: the display is off. The next one lights it again.
        fs::write(&dpms, b"Off\n").unwrap();
        std::thread::sleep(Duration::from_millis(300));
        fs::write(&power, b"0\n").unwrap();
        fs::write(&dpms, b"On\n").unwrap();
        // Renewals, and a revoke and grant without far, do not darken it.
        for bytes in [&b"1"[..], b"0", b"1"] {
            sensor.write_all(bytes).unwrap();
            voice.write_all(b"1").unwrap();
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(fs::read(&power).unwrap(), b"0\n");
        }
        // The hand went away and came back, seen in a single read.
        sensor.write_all(b"f1").unwrap();
        wait_for(&power, b"4\n");
        drop(voice);
        task.join().unwrap().unwrap();
        assert_eq!(fs::read(&power).unwrap(), b"0\n");
    }

    #[test]
    fn voice_pipe_cannot_report_the_sensor() {
        let (_t, p) = panel();
        let power = p.power();
        let (r1, _w1) = pipe().unwrap();
        let (r2, w2) = pipe().unwrap();
        let mut voice = File::from(w2);
        voice.write_all(b"f").unwrap();
        assert!(watch(p, PowerKeys(vec![]), r1.as_raw_fd(), r2.as_raw_fd()).is_err());
        assert_eq!(fs::read(power).unwrap(), b"0\n");
    }

    #[test]
    fn relight_only_an_enabled_display_without_light() {
        let (t, p) = panel();
        fs::write(p.power(), b"4\n").unwrap();
        fs::write(p.drm.join("dpms"), b"Off\n").unwrap();
        relight(t.path()).unwrap();
        assert_eq!(fs::read(p.power()).unwrap(), b"4\n");
        fs::write(p.drm.join("dpms"), b"On\n").unwrap();
        relight(t.path()).unwrap();
        assert_eq!(fs::read(p.power()).unwrap(), b"0\n");
        assert_eq!(fs::read(p.light.join("brightness")).unwrap(), b"20\n");
    }

    fn event(kind: u16, code: u16, value: i32) -> Vec<u8> {
        let mut data = vec![0; std::mem::size_of::<libc::input_event>() - 8];
        data.extend(kind.to_ne_bytes());
        data.extend(code.to_ne_bytes());
        data.extend(value.to_ne_bytes());
        data
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn power_key_bitmap_is_read_from_the_lowest_word() {
        assert!(PowerKeys::listed("10000000000000 0\n"));
        assert!(PowerKeys::listed("1 0 10000000000000 0"));
        for other in [
            "",
            "0",
            "10000000000000",
            "8000000000000 0",
            "x 0",
            "10000000000000 0 0",
        ] {
            assert!(!PowerKeys::listed(other), "{other}");
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn a_press_of_the_power_key_lights_the_screen_at_once() {
        let (t, p) = panel();
        for (name, keys) in [("event0", "0\n"), ("event3", "10000000000000 0\n")] {
            t.file(&format!("class/input/{name}/device/capabilities/key"), keys);
            t.file(&format!("dev/input/{name}.note"), "");
            let node = t.path().join("dev/input").join(name);
            let node = CString::new(node.as_os_str().as_bytes()).unwrap();
            // SAFETY: a NUL-terminated path in our private directory.
            assert_eq!(unsafe { libc::mkfifo(node.as_ptr(), 0o600) }, 0);
        }
        let keys = PowerKeys::open(t.path(), &t.path().join("dev"));
        assert_eq!(keys.0.len(), 1);
        let mut key = OpenOptions::new()
            .write(true)
            .open(t.path().join("dev/input/event3"))
            .unwrap();
        let power = p.power();
        let (r1, w1) = pipe().unwrap();
        let (r2, w2) = pipe().unwrap();
        let (mut sensor, mut voice) = (File::from(w1), File::from(w2));
        let task = std::thread::spawn(move || watch(p, keys, r1.as_raw_fd(), r2.as_raw_fd()));
        voice.write_all(b"1").unwrap();
        sensor.write_all(b"f1").unwrap();
        wait_for(&power, b"4\n");
        // Volume down, a release and a repeat of the power key are no press.
        for (code, value) in [(114, 1), (116, 0), (116, 2)] {
            key.write_all(&event(1, code, value)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(fs::read(&power).unwrap(), b"4\n");
        key.write_all(&event(1, 116, 1)).unwrap();
        wait_for(&power, b"0\n");
        sensor.write_all(b"1").unwrap();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(fs::read(&power).unwrap(), b"0\n");
        // A vanished node changes nothing else.
        drop(key);
        sensor.write_all(b"f").unwrap();
        sensor.write_all(b"1").unwrap();
        wait_for(&power, b"4\n");
        drop(sensor);
        task.join().unwrap().unwrap();
        assert_eq!(fs::read(&power).unwrap(), b"0\n");
    }
}
