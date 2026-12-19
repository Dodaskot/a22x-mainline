// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::{jack_value, mixer_contents, Jack, Row, CARD};
use crate::desktop::Graph;
use crate::engine::{Driver, Node, Status};
use crate::process::{amixer, now, Streams};
use crate::screen::Feed;
use crate::{invalid, Result};
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

const STATUS: &str = "/run/a22x-voice-bt-status";
const SOUND: &str = "/sys/class/sound";
const PROC: &str = "/proc/asound";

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
}
impl Linux {
    fn graph(&mut self) -> Result<&mut Graph> {
        self.graph
            .as_mut()
            .ok_or_else(|| invalid("no active graph"))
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
    fn read(&mut self, node: Node) -> Result<String> {
        read_node(node)
    }
    fn write(&mut self, node: Node, data: &[u8]) -> Result<()> {
        write_once(Path::new(node.path()), data)
    }
    fn mixer(&mut self, rows: &[Row], strict: bool) -> Result<()> {
        for (key, value) in rows {
            if let Err(e) = amixer(&["-q", "cset", &format!("name='{key}'"), value]) {
                if strict {
                    return Err(e);
                }
                eprintln!("a22x-voice: mixer operation unavailable");
            }
        }
        Ok(())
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
            eprintln!("a22x-voice: route status unavailable")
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
        self.graph = Some(Graph::start()?);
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
}
