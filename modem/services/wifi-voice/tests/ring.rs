// SPDX-License-Identifier: GPL-2.0-or-later
use a22x_wifi_voice::{
    ring::{frame, Ring, RATE},
    sound::{Desk, Microphone, Sounds, Speaker},
};
use std::sync::{
    mpsc::{sync_channel, SyncSender},
    Arc,
};

struct Heard(SyncSender<Vec<i16>>);

impl Speaker for Heard {
    fn write(&mut self, sound: &[i16]) -> bool {
        self.0.send(sound.to_vec()).is_ok()
    }
}

struct Room(SyncSender<Vec<i16>>);

impl Sounds for Room {
    fn microphone(&self, _: u32, _: Option<&str>) -> Option<Box<dyn Microphone>> {
        None
    }
    fn speaker(&self, _: u32, _: Option<&str>) -> Option<Box<dyn Speaker>> {
        Some(Box::new(Heard(self.0.clone())))
    }
}

#[test]
fn one_second_of_five_has_the_tone() {
    let loud = |n: usize| frame(n).iter().any(|s| s.unsigned_abs() > 3000);
    assert!((0..50).all(loud) && !(50..250).any(loud) && (250..300).all(loud));
    // 425 whole waves in the second, so its end is as quiet as its begin.
    let last = frame(49)[319];
    assert!(frame(0)[0] == 0 && last.unsigned_abs() < 1100, "{last}");
}

#[test]
fn it_plays_until_it_is_dropped_or_the_speaker_is_gone() {
    let (send, receive) = sync_channel(1);
    let desk = Arc::new(Desk::new(Box::new(Room(send))));
    let ring = Ring::start(desk.speaker(RATE).unwrap()).unwrap();
    for n in 0..3 {
        assert_eq!(receive.recv().unwrap(), frame(n));
    }
    drop(receive);
    drop(ring);
}
