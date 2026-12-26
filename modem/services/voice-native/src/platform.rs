// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::{headset, jack_value, mixer_contents, Jack, Route, Row, CARD};
use crate::desktop::Graph;
use crate::engine::{Driver, Node, Status};
use crate::process::{amixer, now, Streams};
use crate::screen::Feed;
use crate::speech::{Given, Levels, Parameters, Trial, BLOCK, LAST_PLACE};
use crate::{invalid, Result};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const STATUS: &str = "/run/a22x-voice-bt-status";
const SOUND: &str = "/sys/class/sound";
const PROC: &str = "/proc/asound";
/// One word file, like the other trials of the modem service. No file: the
/// messages and levels are byte for byte the ones without this feature.
const TRIAL: &str = "/var/lib/a22x-modem/speech-params";
/// The phone's own vendor/etc/audio_param, copied there by its owner.
const VALUES: &str = "/var/lib/a22x-modem/audio_param";
const SHARED: &str = "/sys/kernel/debug/a22x_sms/aud-param";

impl Node {
    fn path(self) -> &'static str {
        match self {
            Self::Audio => "/sys/kernel/debug/a22x_sms/aud",
            Self::Enable => "/sys/kernel/debug/a22x_sms/aud-on",
            Self::Direct => "/sys/kernel/debug/a22x_sms/aud-route",
            Self::Calls => "/sys/kernel/debug/a22x_sms/calls",
            Self::Controls => "/run/a22x-voice-ctl",
            Self::Tone => "/run/a22x-voice-tone",
        }
    }
}

fn read_node(node: Node) -> Result<String> {
    let optional = matches!(node, Node::Controls | Node::Tone);
    let flags = if optional {
        libc::O_NONBLOCK | libc::O_NOFOLLOW
    } else {
        0
    };
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(node.path())
    {
        Err(e) if optional && e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        other => other?,
    };
    if optional && !f.metadata()?.is_file() {
        return Err(invalid("unexpected control type"));
    }
    let cap = if optional { 512 } else { 1024 * 1024 };
    let mut out = String::new();
    if f.take(cap + 1).read_to_string(&mut out)? > cap as usize {
        return Err(invalid("oversized input"));
    }
    Ok(out)
}

pub fn write_once(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    if f.write(data)? != data.len() {
        return Err(io::Error::from(io::ErrorKind::WriteZero));
    }
    Ok(())
}

fn publish_status(path: &Path, generation: &str, state: Status) -> Result<()> {
    let value = match state {
        Status::Active => "active",
        Status::Reverted => "reverted",
        Status::Blocked => "blocked",
    };
    let tmp = path.with_extension(format!("new-{}", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let result = writeln!(f, "{generation} {value}").and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn numbered(path: &Path, prefix: &str) -> bool {
    path.file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(prefix))
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
}

fn card(sound: &Path) -> Result<PathBuf> {
    let mut found = None;
    for entry in fs::read_dir(sound)? {
        let path = entry?.path();
        if !numbered(&path, "card") || fs::read_to_string(path.join("id"))?.trim() != CARD {
            continue;
        }
        if found.replace(path).is_some() {
            return Err(invalid("multiple audio cards"));
        }
    }
    found.ok_or_else(|| invalid("missing audio card"))
}

// Before releasing the direct path its active keys must be a subset of
// DIRECT. An extra active key could mean a second audio owner. After
// detaching, the active set must be exactly the requested crosspoints.
fn check_snapshot(
    snapshot: &std::collections::BTreeSet<String>,
    expected: &[&str],
    subset: bool,
) -> Result<()> {
    if (!subset && snapshot.len() != expected.len())
        || !snapshot.iter().all(|key| expected.contains(&key.as_str()))
    {
        return Err(invalid("mixer verification failed"));
    }
    Ok(())
}

fn backend(sound: &Path) -> Result<()> {
    let c = card(sound)?;
    let real = c.canonicalize()?;
    let mut roots = vec![c.join("device")];
    if let Some(path) = real
        .parent()
        .filter(|p| p.ends_with("sound"))
        .and_then(Path::parent)
    {
        roots.push(path.to_owned());
    }
    let links = ["Primary Codec", "Playback_2", "Capture_2", "PCM 2"];
    if roots.iter().any(|root| {
        links
            .iter()
            .all(|name| root.join(name).join("pmdown_time").is_file())
    }) {
        Ok(())
    } else {
        Err(invalid("audio links unavailable"))
    }
}

fn value<'a>(txt: &'a str, key: &str) -> Result<&'a str> {
    let mut matches = txt
        .lines()
        .filter_map(|s| s.split_once(':'))
        .filter(|(k, _)| k.trim_end() == key);
    match (matches.next(), matches.next()) {
        (Some((_, v)), None) => Ok(v.trim()),
        _ => Err(invalid("ambiguous device field")),
    }
}

fn valid_rate(rate: &str) -> bool {
    if rate == "48000" {
        return true;
    }
    let Some((num, den)) = rate
        .strip_prefix("48000 (")
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.split_once('/'))
    else {
        return false;
    };
    [num, den]
        .iter()
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
}

fn frontends(sound: &Path, proc: &Path, pid: Option<u32>) -> Result<()> {
    let c = card(sound)?;
    let root = proc.join(c.file_name().ok_or_else(|| invalid("card name"))?);
    for pcm in ["pcm1p", "pcm4c"] {
        let base = root.join(pcm);
        let mut streams = Vec::new();
        for entry in fs::read_dir(&base)? {
            let p = entry?.path();
            if numbered(&p, "sub") {
                streams.push(p)
            }
        }
        let sub = base.join("sub0");
        if streams.len() != 1 || streams[0] != sub {
            return Err(invalid("unexpected substream"));
        }
        let status = fs::read_to_string(sub.join("status"))?;
        if let Some(owner) = pid {
            let config = fs::read_to_string(sub.join("hw_params"))?;
            if value(&status, "state")? != "RUNNING"
                || value(&status, "owner_pid")?.parse::<u32>() != Ok(owner)
                || value(&config, "format")? != "S16_LE"
                || value(&config, "channels")? != "2"
                || value(&config, "access")? != "RW_INTERLEAVED"
                || !valid_rate(value(&config, "rate")?)
            {
                return Err(invalid("unexpected voice stream"));
            }
        } else if status.trim() != "closed" {
            return Err(invalid("voice stream occupied"));
        }
    }
    Ok(())
}

#[derive(Default)]
pub struct Linux {
    streams: Streams,
    graph: Option<Graph>,
    feed: Option<Feed>,
    activation: Option<fs::File>,
    parameters: Option<Parameters>,
}

fn trial(path: &Path) -> Trial {
    let mut text = String::new();
    let read = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .and_then(|f| f.take(33).read_to_string(&mut text));
    match read {
        Ok(n) if n <= 32 => Trial::parse(&text),
        _ => Trial::default(),
    }
}

/// The driver answers for the block it has just stored and read back:
/// "index=98304 size=49152 version=0x3000 refused=0". The version is the one
/// the modem reports for the parameters it reads. The driver takes no block
/// for another one; here it is asked for once more before the modem is told.
fn stored(text: &str) -> Result<u32> {
    let bad = || invalid("speech parameter answer");
    let mut fields = text.split_ascii_whitespace();
    let mut next = |key: &str| {
        fields
            .next()
            .and_then(|s| s.strip_prefix(key))
            .ok_or_else(bad)
    };
    let index = next("index=")?.parse::<u32>().map_err(|_| bad())?;
    let size = next("size=")?.parse::<usize>().map_err(|_| bad())?;
    let version = u32::from_str_radix(next("version=0x")?, 16).map_err(|_| bad())?;
    let refused = next("refused=")?;
    if size != BLOCK || index % BLOCK as u32 != 0 || index > LAST_PLACE {
        return Err(bad());
    }
    if version >> 8 != 0x30 || refused != "0" {
        return Err(invalid("speech parameter version of the modem"));
    }
    Ok(index)
}

fn hand_over(
    cache: &mut Option<Parameters>,
    values: &Path,
    shared: &Path,
    route: Route,
) -> Result<Given> {
    if cache.is_none() {
        *cache = Some(Parameters::load(values)?);
    }
    let parameters = cache.as_mut().ok_or_else(|| invalid("speech parameters"))?;
    let (common, debug) = parameters.common()?;
    write_once(shared, &parameters.block(route.output, route.headset_mic)?)?;
    Ok(Given {
        index: stored(&fs::read_to_string(shared)?)?,
        common,
        debug,
    })
}

fn activation(pipe: &mut fs::File) -> Result<bool> {
    if !pipe.metadata()?.file_type().is_fifo() {
        return Err(invalid("expected private IMS pipe"));
    }
    let mut fd = libc::pollfd {
        fd: pipe.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: fd is a single initialized pollfd, borrowing a live file for
    // the duration of a zero-timeout poll. This process is the only reader.
    let n = unsafe { libc::poll(&mut fd, 1, 0) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n == 0 {
        return Ok(false);
    }
    let mut command = [0; 2];
    if fd.revents != libc::POLLIN || pipe.read(&mut command)? != 1 || command[0] != b'A' {
        return Err(invalid("IMS activation cancelled"));
    }
    Ok(true)
}
impl Linux {
    fn graph(&mut self) -> Result<&mut Graph> {
        self.graph
            .as_mut()
            .ok_or_else(|| invalid("no active graph"))
    }
}
/// The service listens at our output for one byte. Nobody else may write
/// there, so the programs we start get none of it.
static REPORT: std::sync::OnceLock<std::os::fd::OwnedFd> = std::sync::OnceLock::new();

pub fn take_report() {
    let pipe = |fd: &std::os::fd::OwnedFd| {
        fs::File::from(fd.try_clone()?)
            .metadata()
            .map(|m| m.file_type().is_fifo())
    };
    let Ok(out) = io::stdout().as_fd().try_clone_to_owned() else {
        return;
    };
    let Ok(null) = OpenOptions::new().write(true).open("/dev/null") else {
        return;
    };
    // By hand from a terminal nobody listens, and the output stays as it is.
    if pipe(&out).unwrap_or(false) {
        // SAFETY: both descriptors are open, and nothing else uses stdout yet.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) } >= 0 {
            let _ = REPORT.set(out);
        }
    }
}

fn report() {
    if let Some(Ok(fd)) = REPORT.get().map(|fd| fd.try_clone()) {
        // Without a listener there is nobody to tell.
        let _ = fs::File::from(fd).write(b"R");
    }
}

impl Driver for Linux {
    fn now(&self) -> u64 {
        now()
    }
    fn sleep(&mut self, ms: u64) {
        std::thread::sleep(Duration::from_millis(ms))
    }
    fn stopping(&self) -> bool {
        crate::stopping()
    }
    fn ready(&mut self) {
        report()
    }
    fn activation(&mut self) -> Result<bool> {
        if self.activation.is_none() {
            self.activation = Some(io::stdin().as_fd().try_clone_to_owned()?.into());
        }
        activation(
            self.activation
                .as_mut()
                .ok_or_else(|| invalid("IMS pipe"))?,
        )
    }
    fn read(&mut self, node: Node) -> Result<String> {
        read_node(node)
    }
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()> {
        write_once(Path::new(node.path()), data)
    }
    fn mixer(&mut self, rows: &[Row], strict: bool) -> Result<()> {
        crate::process::mixer_rows("/usr/bin/amixer", rows, strict)
    }
    fn trial(&mut self) -> Trial {
        let trial = trial(Path::new(TRIAL));
        // Read the files before the call is heard, not while a change of the
        // output keeps it silent. A failure is reported when they are needed.
        if trial.speaker && self.parameters.is_none() {
            self.parameters = Parameters::load(Path::new(VALUES)).ok();
        }
        trial
    }
    fn parameters(&mut self, route: Route) -> Option<Given> {
        let (values, shared) = (Path::new(VALUES), Path::new(SHARED));
        match hand_over(&mut self.parameters, values, shared, route) {
            Ok(given) => {
                crate::note(&format!("speech parameters at {:#x}", given.index));
                Some(given)
            }
            Err(e) => {
                // The driver's reasons: 61 the modem named no version, 93 it
                // named another one, 5 the memory kept no write, 13 since then.
                let code = e.raw_os_error().unwrap_or(0);
                crate::note(&format!("no speech parameters, {:?} {code}", e.kind()));
                None
            }
        }
    }
    fn levels(&mut self, route: Route) -> Option<Levels> {
        Parameters::levels(Path::new(VALUES), route.output, route.headset_mic).ok()
    }
    fn jack(&mut self) -> Jack {
        let sample = |name: &str| {
            amixer(&["cget", &format!("iface=CARD,name={name}")])
                .map(|s| jack_value(&s))
                .unwrap_or_default()
        };
        let (headphones, clear) = sample("Headphone Jack");
        let (microphone, _) = sample("Headset Mic Jack");
        Jack {
            headphones,
            microphone,
            clear,
        }
    }
    fn streams(&mut self) -> Result<()> {
        self.streams.keep()
    }
    fn tone(&mut self, wanted: bool) -> Result<()> {
        self.streams.tone(wanted)
    }
    fn close_streams(&mut self) -> Result<()> {
        self.streams.close()
    }
    fn screen_start(&mut self) {
        self.feed = Feed::voice().ok()
    }
    fn screen_signal(&mut self, on: bool) {
        if let Some(f) = &mut self.feed {
            if f.send(on).is_err() {
                self.feed = None;
            }
        }
    }
    fn screen_end(&mut self) {
        self.feed = None;
    }
    fn status(&mut self, token: &str, state: Status) {
        if publish_status(Path::new(STATUS), token, state).is_err() {
            crate::note("route status unavailable")
        }
    }
    fn backend(&mut self) -> Result<()> {
        backend(Path::new(SOUND))
    }
    fn frontends(&mut self, owned: bool) -> Result<()> {
        let pid = if owned {
            Some(self.graph()?.pid())
        } else {
            None
        };
        frontends(Path::new(SOUND), Path::new(PROC), pid)
    }
    fn verify_mixer(&mut self, expected: &[&str], subset: bool) -> Result<()> {
        let snapshot = mixer_contents(&amixer(&["contents"])?)?;
        check_snapshot(&snapshot, expected, subset)
    }
    fn spawn_graph(&mut self) -> Result<()> {
        if self.graph.is_some() {
            return Err(invalid("graph already in use"));
        }
        let text = self.read(Node::Controls)?;
        self.graph = Some(Graph::start(headset(&text))?);
        Ok(())
    }
    fn graph_write(&mut self, cmd: u8) -> Result<()> {
        self.graph()?.send(cmd)
    }
    fn graph_read(&mut self, ms: u64) -> Result<Option<u8>> {
        self.graph()?.receive(ms)
    }
    fn graph_alive(&mut self) -> Result<()> {
        self.graph()?.alive()
    }
    fn same_desktop(&mut self) -> Result<()> {
        self.graph()?.same_desktop()
    }
    fn stop_graph(&mut self) -> Result<()> {
        self.graph()?.close()?;
        self.graph = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::Tree;

    #[test]
    fn only_a_single_activation_byte_on_a_live_pipe_is_accepted() {
        use std::os::fd::FromRawFd;
        for signal in [&b"A"[..], b"X", b"AA", b"\0"] {
            let mut pair = [-1; 2];
            // SAFETY: two writable descriptors, owned by Files only on success.
            assert_eq!(
                unsafe { libc::pipe2(pair.as_mut_ptr(), libc::O_CLOEXEC) },
                0
            );
            // SAFETY: ownership of each end is transferred once.
            let (mut reader, mut writer) = unsafe {
                (
                    fs::File::from_raw_fd(pair[0]),
                    fs::File::from_raw_fd(pair[1]),
                )
            };
            assert!(!activation(&mut reader).unwrap());
            writer.write_all(signal).unwrap();
            assert_eq!(
                activation(&mut reader).ok(),
                (signal == b"A").then_some(true)
            );
            drop(writer);
            assert!(activation(&mut reader).is_err());
        }
        let mut file = fs::File::open("/dev/null").unwrap();
        assert!(activation(&mut file).is_err());
    }

    #[test]
    fn direct_preflight_rejects_foreign_active_keys() {
        use crate::controls::{CROSS, DIRECT};
        let mut keys = std::collections::BTreeSet::new();
        check_snapshot(&keys, &DIRECT, true).unwrap();
        for key in DIRECT {
            keys.insert(key.to_owned());
            check_snapshot(&keys, &DIRECT, true).unwrap();
        }
        check_snapshot(&keys, &DIRECT, false).unwrap();
        keys.insert(CROSS[0].to_owned());
        assert!(check_snapshot(&keys, &DIRECT, true).is_err());
        keys.clear();
        for key in CROSS {
            assert!(check_snapshot(&keys, &CROSS, false).is_err());
            keys.insert(key.to_owned());
        }
        check_snapshot(&keys, &CROSS, false).unwrap();
    }

    #[test]
    fn only_one_card_with_all_pcm_links() {
        let t = Tree::new();
        t.file("card4/id", "mt6833mt6359\n");
        t.file("card3/id", "other\n");
        for name in ["Primary Codec", "Playback_2", "Capture_2", "PCM 2"] {
            assert!(backend(t.path()).is_err());
            t.file(&format!("card4/device/{name}/pmdown_time"), "0\n");
        }
        backend(t.path()).unwrap();
        t.file("card9/id", "mt6833mt6359\n");
        assert!(backend(t.path()).is_err());
    }

    #[test]
    fn closed_or_owned_streams_must_agree_on_both_channels() {
        let t = Tree::new();
        t.file("card5/id", "mt6833mt6359\n");
        let closed = || frontends(t.path(), t.path(), None);
        let owned = || frontends(t.path(), t.path(), Some(777));
        for pcm in ["pcm1p", "pcm4c"] {
            t.file(&format!("card5/{pcm}/sub0/status"), "closed\n");
        }
        closed().unwrap();
        assert!(owned().is_err());
        let params = "format: S16_LE\nchannels: 2\naccess: RW_INTERLEAVED\nrate: 48000 (48000/1)\n";
        for pcm in ["pcm1p", "pcm4c"] {
            t.file(
                &format!("card5/{pcm}/sub0/status"),
                "state: RUNNING\nowner_pid  : 777\n",
            );
            t.file(&format!("card5/{pcm}/sub0/hw_params"), params);
        }
        owned().unwrap();
        assert!(closed().is_err());
        for malformed in [
            params.replace("S16_LE", "S32_LE"),
            params.replace("channels: 2", "channels: 1"),
            params.replace("48000", "8000"),
            params.replace("RW_INTERLEAVED", "MMAP_INTERLEAVED"),
            params.to_owned() + "channels: 2\n",
        ] {
            t.file("card5/pcm4c/sub0/hw_params", malformed);
            assert!(owned().is_err());
        }
        t.file("card5/pcm4c/sub0/hw_params", params);
        for bad in [
            "owner_pid: 777\n",
            "state: RUNNING\nowner_pid: 778\n",
            "state: RUNNING\nowner_pid: 777\nowner_pid: 778\n",
        ] {
            t.file("card5/pcm1p/sub0/status", bad);
            assert!(owned().is_err());
        }
        t.file(
            "card5/pcm1p/sub0/status",
            "state: RUNNING\nowner_pid: 777\n",
        );
        owned().unwrap();
        t.file("card5/pcm1p/sub1/status", "closed\n");
        assert!(owned().is_err());
    }

    #[test]
    fn status_file_is_replaced_and_never_follows_a_link() {
        let t = Tree::new();
        t.file("target", "unchanged");
        let path = t.path().join("status");
        std::os::unix::fs::symlink(t.path().join("target"), &path).unwrap();
        assert!(write_once(&path, b"bad").is_err());
        for (state, text) in [
            (Status::Active, "active"),
            (Status::Blocked, "blocked"),
            (Status::Reverted, "reverted"),
        ] {
            publish_status(&path, "120", state).unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), format!("120 {text}\n"));
        }
        assert_eq!(
            fs::read_to_string(t.path().join("target")).unwrap(),
            "unchanged"
        );
        assert_eq!(fs::read_dir(t.path()).unwrap().count(), 2);
    }

    /// The debugfs file is an ordinary one here: it keeps the block instead
    /// of answering, so the answer is checked apart from the write.
    #[test]
    fn a_block_is_named_only_after_the_driver_answered() {
        use crate::controls::Local;
        let tree = crate::speech_tests::fixture();
        let shared = tree.path().join("aud-param");
        let route = Route::new(Local::Speaker, false);
        let mut cache = None;
        assert!(hand_over(&mut cache, tree.path(), &shared, route).is_err());
        tree.file("aud-param", "");
        assert!(hand_over(&mut cache, tree.path(), &shared, route).is_err());
        assert_eq!(fs::metadata(&shared).unwrap().len(), BLOCK as u64);
        let answer = |s: &str| stored(&format!("{s}\n"));
        for index in [0, 49152, 98304] {
            let text = format!("index={index} size=49152 version=0x30a1 refused=0");
            assert_eq!(answer(&text).unwrap(), index);
        }
        for bad in [
            "",
            "index=0 size=49152",
            "size=49152 index=0 version=0x3000 refused=0",
            "index=0 size=0 version=0x3000 refused=0",
            "index=-1 size=49152 version=0x3000 refused=0",
            "index=4 size=49152 version=0x3000 refused=0",
            "index=147456 size=49152 version=0x3000 refused=0",
            "index=0 size=49152 version=0x0000 refused=0",
            "index=0 size=49152 version=0x2f00 refused=0",
            "index=0 size=49152 version=0x3100 refused=0",
            "index=0 size=49152 version=0x13000 refused=0",
            "index=0 size=49152 version=3000 refused=0",
            "index=0 size=49152 version=0x3000 refused=1",
        ] {
            assert!(stored(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn trial_file() {
        let tree = Tree::new();
        let path = tree.path().join("speech-params");
        assert_eq!(trial(&path), Trial::default());
        tree.file("speech-params", "speaker\n");
        assert_eq!(trial(&path), Trial::parse("speaker"));
        tree.file("speech-params", format!("all{}", " ".repeat(40)));
        assert_eq!(trial(&path), Trial::default());
        std::os::unix::fs::symlink(&path, tree.path().join("link")).unwrap();
        assert_eq!(trial(&tree.path().join("link")), Trial::default());
    }
}
