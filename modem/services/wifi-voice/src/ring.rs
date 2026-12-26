// SPDX-License-Identifier: GPL-2.0-or-later
//! The ringing tone while the other side has not answered: 425 Hz, one second
//! of five (ITU-T E.180, as most networks of Europe have it).
use crate::sound::{Seat, Speaker};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

pub const RATE: u32 = 16_000;
const FRAME: usize = RATE as usize / 50;
const HERTZ: f64 = 425.0;
/// Frames of 20 ms.
const SOUND: usize = 50;
const PERIOD: usize = 250;
const HEIGHT: f64 = 6_000.0;

pub struct Ring {
    over: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// One frame of the tone. It begins and ends at zero, so nothing clicks.
pub fn frame(number: usize) -> [i16; FRAME] {
    let step = std::f64::consts::TAU * HERTZ / f64::from(RATE);
    std::array::from_fn(|i| {
        if number % PERIOD < SOUND {
            let at = (number % PERIOD * FRAME + i) as f64;
            ((step * at).sin() * HEIGHT) as i16
        } else {
            0
        }
    })
}

impl Ring {
    pub fn start(mut speaker: Seat<dyn Speaker>) -> Option<Self> {
        let over = Arc::new(AtomicBool::new(false));
        let seen = over.clone();
        let run = move || {
            let mut number = 0;
            while !seen.load(Ordering::Relaxed) && speaker.write(&frame(number)) {
                number += 1;
            }
        };
        let thread = std::thread::Builder::new().name("ring".into()).spawn(run);
        Some(Self {
            over,
            thread: Some(thread.ok()?),
        })
    }
}

impl Drop for Ring {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
