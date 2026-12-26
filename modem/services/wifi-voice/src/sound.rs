// SPDX-License-Identifier: GPL-2.0-or-later
//! Microphone and speaker through the simple interface of PulseAudio, which
//! PipeWire has as well. Both calls block for as long as the sound lasts, so
//! the sound card is the clock of the call.
use crate::{
    library::Library,
    route::{Place, Streams},
};
use std::{
    ffi::{c_char, c_int, c_void, CStr, CString},
    ptr::null,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::Duration,
};

pub trait Microphone: Send {
    /// Exactly this many samples. False: it is gone.
    fn read(&mut self, sound: &mut [i16]) -> bool;
}

pub trait Speaker: Send {
    fn write(&mut self, sound: &[i16]) -> bool;
}

/// Opens streams of the sound server. No device is the one which the session
/// has chosen for a stream with the role of a phone.
pub trait Sounds: Send + Sync {
    fn microphone(&self, rate: u32, device: Option<&str>) -> Option<Box<dyn Microphone>>;
    fn speaker(&self, rate: u32, device: Option<&str>) -> Option<Box<dyn Speaker>>;
}

/// Where the present call is. Its streams look here before each frame.
pub struct Desk {
    sounds: Box<dyn Sounds>,
    /// Counts the changes.
    place: Mutex<(u64, Place)>,
    /// The change which each stream has carried out, 0 without a stream.
    opened: [AtomicU64; 2],
}

/// A stream which breaks is opened again, this often.
const TRIES: u32 = 5;
const AGAIN: Duration = Duration::from_millis(100);

impl Desk {
    pub fn new(sounds: Box<dyn Sounds>) -> Self {
        Self {
            sounds,
            place: Mutex::new((1, Place::default())),
            opened: Default::default(),
        }
    }

    fn place(&self) -> (u64, Place) {
        let place = self.place.lock();
        place.unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn speaker(self: &Arc<Self>, rate: u32) -> Option<Seat<dyn Speaker>> {
        let open: Open<dyn Speaker> = |sounds, rate, place| match place {
            Place::Local { speaker, .. } => sounds.speaker(rate, speaker.as_deref()),
            Place::Headset(bridge) => bridge.speaker(rate),
        };
        Seat::new(self.clone(), 0, rate, open)
    }

    pub fn microphone(self: &Arc<Self>, rate: u32) -> Option<Seat<dyn Microphone>> {
        let open: Open<dyn Microphone> = |sounds, rate, place| match place {
            Place::Local { microphone, .. } => sounds.microphone(rate, microphone.as_deref()),
            Place::Headset(bridge) => bridge.microphone(rate),
        };
        Seat::new(self.clone(), 1, rate, open)
    }
}

impl Streams for Desk {
    fn use_place(&self, place: Place) {
        let state = self.place.lock();
        let mut state = state.unwrap_or_else(PoisonError::into_inner);
        if state.1 != place {
            *state = (state.0 + 1, place);
        }
    }

    fn settled(&self) -> bool {
        let last = self.place().0;
        let mut opened = self.opened.iter().map(|o| o.load(Ordering::Relaxed));
        opened.all(|o| o == 0 || o == last)
    }
}

type Open<S> = fn(&dyn Sounds, u32, &Place) -> Option<Box<S>>;

/// One stream which moves with the desk.
pub struct Seat<S: ?Sized> {
    desk: Arc<Desk>,
    index: usize,
    rate: u32,
    open: Open<S>,
    seen: u64,
    /// None only between two devices.
    stream: Option<Box<S>>,
}

impl<S: ?Sized> Seat<S> {
    fn new(desk: Arc<Desk>, index: usize, rate: u32, open: Open<S>) -> Option<Self> {
        let mut seat = Self {
            desk,
            index,
            rate,
            open,
            seen: 0,
            stream: None,
        };
        if !seat.reopen() {
            // A device which has just gone must not cost the call.
            seat.stream = open(&*seat.desk.sounds, rate, &Place::default());
        }
        seat.stream.is_some().then_some(seat)
    }

    fn reopen(&mut self) -> bool {
        let (seen, place) = self.desk.place();
        // Two outputs of the phone are one device, so the old one goes first.
        self.stream = None;
        self.stream = (self.open)(&*self.desk.sounds, self.rate, &place);
        if self.stream.is_some() {
            self.seen = seen;
            self.desk.opened[self.index].store(seen, Ordering::Relaxed);
        }
        self.stream.is_some()
    }

    /// Run one frame, at the place of now.
    fn frame(&mut self, mut run: impl FnMut(&mut S) -> bool) -> bool {
        if self.desk.place().0 != self.seen {
            self.reopen();
        }
        if self.stream.as_deref_mut().is_some_and(&mut run) {
            return true;
        }
        for _ in 0..TRIES {
            std::thread::sleep(AGAIN);
            if self.reopen() && self.stream.as_deref_mut().is_some_and(&mut run) {
                return true;
            }
        }
        false
    }
}

impl<S: ?Sized> Drop for Seat<S> {
    fn drop(&mut self) {
        self.desk.opened[self.index].store(0, Ordering::Relaxed);
    }
}

impl Seat<dyn Speaker> {
    pub fn write(&mut self, sound: &[i16]) -> bool {
        self.frame(|s| s.write(sound))
    }
}

impl Seat<dyn Microphone> {
    pub fn read(&mut self, sound: &mut [i16]) -> bool {
        self.frame(|s| s.read(sound))
    }
}

/// pa_sample_spec: PA_SAMPLE_S16LE is 3.
#[repr(C)]
struct Spec {
    format: c_int,
    rate: u32,
    channels: u8,
}

/// pa_buffer_attr, in octets. All ones is the default of the server.
#[repr(C)]
struct Room {
    maximum: u32,
    target: u32,
    before: u32,
    request: u32,
    fragment: u32,
}

const PLAYBACK: c_int = 1;
const RECORD: c_int = 2;
const LITTLE_ENDIAN_16: c_int = 3;
const DEFAULT: u32 = u32::MAX;
/// Frames of 20 ms which wait for the speaker.
const AHEAD: u32 = 2;

type New = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const Spec,
    *const c_void,
    *const Room,
    *mut c_int,
) -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type Read = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;

struct Calls {
    _library: Library,
    new: New,
    free: Free,
    read: Read,
    write: Write,
}

#[derive(Clone)]
pub struct Server(Arc<Calls>);

struct Way(Server, *mut c_void);

// One thread at a time uses it, through &mut.
unsafe impl Send for Way {}

impl Server {
    pub fn open() -> Option<Self> {
        let library = Library::open(&[c"libpulse-simple.so.0"])?;
        // SAFETY: the types of pulse/simple.h, and Calls keeps the library.
        let calls = unsafe {
            Calls {
                new: library.find(c"pa_simple_new")?,
                free: library.find(c"pa_simple_free")?,
                read: library.find(c"pa_simple_read")?,
                write: library.find(c"pa_simple_write")?,
                _library: library,
            }
        };
        Some(Self(Arc::new(calls)))
    }

    fn way(&self, direction: c_int, name: &CStr, rate: u32, device: Option<&str>) -> Option<Way> {
        let device = device.map(CString::new).transpose().ok()?;
        let spec = Spec {
            format: LITTLE_ENDIAN_16,
            rate,
            channels: 1,
        };
        let frame = 2 * rate / 50;
        let room = Room {
            maximum: DEFAULT,
            target: AHEAD * frame,
            before: frame,
            request: frame,
            fragment: frame,
        };
        let title = c"Phone call";
        // SAFETY: valid strings and structures; null is the documented
        // default of the server, the device and the channel map.
        let way = unsafe {
            (self.0.new)(
                null(),
                title.as_ptr(),
                direction,
                device.as_ref().map_or(null(), |d| d.as_ptr()),
                name.as_ptr(),
                &spec,
                null(),
                &room,
                std::ptr::null_mut(),
            )
        };
        (!way.is_null()).then(|| Way(self.clone(), way))
    }
}

impl Sounds for Server {
    fn microphone(&self, rate: u32, device: Option<&str>) -> Option<Box<dyn Microphone>> {
        Some(Box::new(self.way(RECORD, c"Microphone", rate, device)?))
    }

    fn speaker(&self, rate: u32, device: Option<&str>) -> Option<Box<dyn Speaker>> {
        Some(Box::new(self.way(PLAYBACK, c"Other side", rate, device)?))
    }
}

impl Drop for Way {
    fn drop(&mut self) {
        // SAFETY: from pa_simple_new, once.
        unsafe { (self.0 .0.free)(self.1) };
    }
}

impl Microphone for Way {
    fn read(&mut self, sound: &mut [i16]) -> bool {
        let size = size_of_val(sound);
        let error = std::ptr::null_mut();
        // SAFETY: a live stream and room for size octets.
        unsafe { (self.0 .0.read)(self.1, sound.as_mut_ptr().cast(), size, error) >= 0 }
    }
}

impl Speaker for Way {
    fn write(&mut self, sound: &[i16]) -> bool {
        let size = size_of_val(sound);
        let error = std::ptr::null_mut();
        // SAFETY: a live stream and size octets.
        unsafe { (self.0 .0.write)(self.1, sound.as_ptr().cast(), size, error) >= 0 }
    }
}
