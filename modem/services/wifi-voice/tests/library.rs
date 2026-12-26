// SPDX-License-Identifier: GPL-2.0-or-later
//! A system without one of the libraries.
use a22x_wifi_voice::{library::Library, service::Listener};
use std::{
    process::{Child, Command},
    time::{Duration, Instant},
};

#[test]
fn a_library_which_is_not_there_is_no_library() {
    let missing = c"libthere-is-no-such-thing.so.0";
    assert!(Library::open(&[missing]).is_none());
    assert!(Library::open(&[]).is_none());
    // The next name still counts.
    let found = Library::open(&[missing, c"libc.so.6"]).unwrap();
    type Id = unsafe extern "C" fn() -> libc::pid_t;
    // SAFETY: the type of getpid(), and the library stays open.
    let own = unsafe { found.find::<Id>(c"getpid").unwrap()() };
    assert_eq!(own as u32, std::process::id());
    // SAFETY: never called.
    assert!(unsafe { found.find::<Id>(c"there_is_no_such_thing") }.is_none());
}

struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The program itself, without the path of the encoder for AMR-WB which the
/// other tests have, and started before there is a service.
#[test]
fn it_starts_without_an_encoder_and_before_the_service() {
    let path = std::env::temp_dir().join(format!("a22x-wifi-voice-{}", std::process::id()));
    let mut helper = Command::new(env!("CARGO_BIN_EXE_a22x-wifi-voice"));
    helper.arg(&path).env_remove("LD_LIBRARY_PATH");
    let mut helper = Helper(helper.spawn().unwrap());
    std::thread::sleep(Duration::from_millis(300));
    assert!(helper.0.try_wait().unwrap().is_none());
    let service = Listener::open(&path).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let mut link = None;
    let line = loop {
        link = link.or_else(|| service.accept());
        if let Some(line) = link.as_ref().and_then(|(l, _)| l.receive().unwrap()) {
            break line;
        }
        let ended = helper.0.try_wait().unwrap();
        assert!(ended.is_none(), "{ended:?}");
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(20));
    };
    std::fs::remove_file(&path).unwrap();
    // A build host may have the encoder in the usual place.
    let known = ["ready 1 codecs=amr", "ready 1 codecs=amrwb,amr"];
    assert!(known.contains(&line.as_str()), "{line}");
}
