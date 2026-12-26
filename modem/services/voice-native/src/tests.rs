// SPDX-License-Identifier: GPL-2.0-or-later
use crate::controls::*;
use crate::protocol::*;
use crate::{parse, Action, Mode};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
mod virtual_session;

pub struct Tree(PathBuf);
impl Tree {
    pub fn new() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let id = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("voice-private-{}-{id}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn file(&self, name: &str, data: impl AsRef<[u8]>) {
        let file = self.0.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, data).unwrap();
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn hex(data: &[u8]) -> String {
    let mut out = String::new();
    for b in data {
        write!(out, "{b:02x}").unwrap();
    }
    out
}

#[test]
fn shipped_python_vectors() {
    let mut count = 0;
    for line in include_str!("../tests/reference.txt").lines() {
        let mut fields = line.splitn(3, ' ');
        let kind = fields.next().unwrap();
        let key = fields.next().unwrap();
        let tail = fields.next().unwrap();
        match kind {
            "mail" | "info" => {
                let mut args = tail.split(' ');
                let a = args.next().unwrap();
                let b = args.next().unwrap();
                let id = key.parse().unwrap();
                let actual = if kind == "mail" {
                    hex(&mailbox(id, a.parse().unwrap(), b.parse().unwrap()))
                } else {
                    hex(&info(id, a.parse().unwrap(), b.parse().unwrap()).unwrap())
                };
                assert_eq!(actual, args.next().unwrap());
            }
            "rows" => {
                let rows = match key {
                    "OFF" => OFF,
                    "OUT_OFF" => OUT_OFF,
                    "MIC" => MIC,
                    "MIC_PHONE" => Route::new(Local::Earpiece, false).mic(),
                    "MIC_HEADSET" => Route::new(Local::Headset, true).mic(),
                    name => Local::parse(name).unwrap().rows(),
                };
                assert_eq!(
                    rows.iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("|"),
                    tail
                );
            }
            "keys" => {
                let list = if key == "CROSS" {
                    CROSS
                } else {
                    let mut sorted = DIRECT;
                    sorted.sort();
                    sorted
                };
                assert_eq!(list.join("|"), tail);
            }
            "period" => {
                // tests/isolated_elf.py verifies the entire live child pipe,
                // including the four seconds streamed from a small buffer.
                assert_eq!(key, "960000");
                assert_eq!(tail.len(), 64);
            }
            "pcm" => {
                let pcm = ringback();
                assert_eq!(pcm.len(), key.parse::<usize>().unwrap());
                let hash = pcm.iter().fold(0xcbf29ce484222325u64, |acc, &b| {
                    (acc ^ u64::from(b)).wrapping_mul(0x100000001b3)
                });
                assert_eq!(format!("{hash:016x}"), tail);
            }
            _ => panic!(),
        }
        count += 1;
    }
    assert_eq!(count, 32);
    assert!(info(SPEECH_ON, 44100, 0).is_err());
}

#[test]
fn cli_has_only_explicit_actions() {
    assert_eq!(
        parse(&[]),
        Some(Action::Session(Mode::Run, Local::Earpiece))
    );
    for (name, mode) in [("run", Mode::Run), ("answer", Mode::Answer)] {
        assert_eq!(
            parse(&[name, "headset"]),
            Some(Action::Session(mode, Local::Headset))
        );
    }
    assert_eq!(
        parse(&["off"]),
        Some(Action::Session(Mode::Off, Local::Earpiece))
    );
    assert_eq!(parse(&["--earpiece-panel", "42"]), Some(Action::Panel(42)));
    assert_eq!(
        parse(&["--earpiece-signal", "28"]),
        Some(Action::Signals(28))
    );
    for bad in [
        ["off", "speaker"],
        ["--earpiece-panel", "2"],
        ["--earpiece-signal", "1"],
        ["run", "default"],
        ["answer", "bluetooth"],
    ] {
        assert!(parse(&bad).is_none());
    }
    assert!(parse(&["unknown"]).is_none());
    assert_eq!(parse(&["--version"]), Some(Action::Version));
    assert_eq!(parse(&["--help"]), Some(Action::Help));
}

#[test]
fn malformed_records_never_invent_an_event() {
    for line in [
        "x 22 020200",
        "7 22 0",
        "7 22 zz",
        "7 22 020200 030303",
        "7 22",
    ] {
        let mut seen = 0;
        assert!(rows(line, &mut seen, call_event).is_err());
        assert_eq!(seen, 0);
    }
    for n in 0..8 {
        assert_eq!(audio_id(&vec![0xff; n]), None);
    }
    let mut seen = 0;
    let valid = "1 9 020200\n2 4 02050000000003\n3 4 02050000000004\n";
    assert_eq!(
        rows(valid, &mut seen, call_event).unwrap(),
        [
            CallEvent::Incoming,
            CallEvent::Connected,
            CallEvent::Released
        ]
    );
    assert!(rows(valid, &mut seen, call_event).unwrap().is_empty());
    assert_eq!(audio_id(&info(ROUTING, RATE, 3).unwrap()), Some(ROUTING));
    assert_eq!(audio_id(&mailbox(ACK | DL_MUTE, 0, 0)), Some(ACK | DL_MUTE));
}

#[test]
fn generations_and_route_priority() {
    let wired = Jack {
        headphones: true,
        microphone: true,
        clear: false,
    };
    let read = |s: &str| Request::parse(s.as_bytes(), 100, 200).unwrap();
    for invalid in [
        "99",
        "201",
        "-1",
        "١٠٠",
        "99999999999999999999999",
        "18446744073709551616",
    ] {
        assert_eq!(
            read(&format!("route=bluetooth\nbt={invalid}")).token(),
            None
        );
    }
    let bt = read("route=bluetooth\nbt=100\nmute=1\nbt_release=7");
    assert_eq!(bt.token(), Some("100"));
    assert_eq!(bt.release(), None);
    assert!(bt.muted);
    assert_eq!(
        bt.local(wired, Local::Speaker),
        Route::new(Local::Headset, true)
    );
    assert_eq!(bt.fallback(Jack::default()).output, Local::Earpiece);
    let local = read("route=speaker\nbt_release=7");
    assert_eq!(local.release(), Some("7"));
    assert_eq!(
        local.local(wired, Local::Headset),
        Route::new(Local::Speaker, false)
    );
    assert_eq!(read("route=earpiece\nbt=200\nbt_release=7").release(), None);
    assert!(Request::parse(&[0xff], 0, 0).is_err());
}

#[test]
fn only_a_whole_address_next_to_its_request_reaches_the_selector() {
    use crate::controls::headset;
    let named = "route=bluetooth\nmute=0\nbt=100\nheadset=AA:BB:CC:00:00:01\n";
    assert_eq!(headset(named), Some("AA:BB:CC:00:00:01"));
    // The line changes nothing else in the request.
    let plain = "route=bluetooth\nmute=0\nbt=100\n";
    let read = |s: &str| Request::parse(s.as_bytes(), 100, 200).unwrap();
    assert_eq!(read(named), read(plain));
    assert_eq!(headset(plain), None);
    for bad in [
        "bt_release=100\nheadset=AA:BB:CC:00:00:01",
        "headset=AA:BB:CC:00:00:01",
        "bt=100\nheadset=",
        "bt=100\nheadset=AA:BB:CC:00:00:0g",
        "bt=100\nheadset=AA-BB-CC-00-00-01",
        "bt=100\nheadset=AA:BB:CC:00:00:01:02",
        "bt=100\nheadset=--help;AA:BB:CC:0",
    ] {
        assert_eq!(headset(bad), None, "{bad}");
    }
}

#[test]
fn jack_clear_is_affirmative_and_unambiguous() {
    for value in [": values=off", ": values=0"] {
        assert_eq!(jack_value(value), (false, true))
    }
    for value in [": values=on", ": values=1"] {
        assert_eq!(jack_value(value), (true, false))
    }
    for invalid in [
        "",
        ": values=off\n: values=off",
        ": values=on\n: values=0",
        "; type=BOOLEAN,values=1",
    ] {
        assert!(!jack_value(invalid).1)
    }
}

#[test]
fn mixer_requires_each_boolean_once() {
    let lines = |name: &str, index: usize, value: &str| {
        format!("numid={index},iface=MIXER,name='{name}'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values={value}\n")
    };
    let keys = CROSS
        .iter()
        .enumerate()
        .map(|(i, k)| lines(k, i, "off"))
        .collect::<String>();
    assert!(mixer_contents(&keys).unwrap().is_empty());
    let extra = lines("UL2_CH2 Other", 77, "1");
    assert_eq!(mixer_contents(&(keys.clone() + &extra)).unwrap().len(), 1);
    for broken in [
        keys.replace("BOOLEAN", "INTEGER"),
        keys.replace("values=off", "values=bad"),
        keys.clone() + &keys,
        keys.clone() + "  : values=0\n",
        keys.replace(CROSS[0], "ignored"),
    ] {
        assert!(mixer_contents(&broken).is_err())
    }
}

pub fn private_bus() -> crate::bus::Bus {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    let root = std::env::var("A22X_VOICE_TEST_DIR").expect("launch tests/private_bus.py");
    let suffix = root.strip_prefix("/tmp/voice-bus-").unwrap();
    assert!(
        suffix.len() >= 6
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    );
    let dir = Path::new(&root);
    let st = dir.symlink_metadata().unwrap();
    assert!(st.is_dir() && st.permissions().mode() & 0o777 == 0o700);
    // SAFETY: geteuid has no arguments.
    assert_eq!(st.uid(), unsafe { libc::geteuid() });
    let bus = dir.join("bus").symlink_metadata().unwrap();
    assert!(bus.file_type().is_socket() && st.uid() == bus.uid());
    crate::bus::Bus(
        dbus::blocking::Connection::new_address(&format!("unix:path={root}/bus")).unwrap(),
    )
}

pub fn scenario(bus: &crate::bus::Bus, case: &str) {
    let (): () = bus
        .call(
            "org.example.VoiceFixture1",
            "/control",
            "org.example.VoiceFixture1",
            "Scenario",
            (case,),
            1000,
        )
        .unwrap();
}
