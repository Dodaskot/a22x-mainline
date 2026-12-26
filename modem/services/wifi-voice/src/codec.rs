// SPDX-License-Identifier: GPL-2.0-or-later
//! AMR and AMR-WB with the libraries of the opencore-amr project (Apache
//! 2.0). They read and write the storage format of RFC 4867.
use crate::library::Library;
use a22x_ims_rtp::amr::{Codec, Frame};
use std::{
    ffi::{c_int, c_short, c_uchar, c_void, CStr},
    sync::Arc,
};

/// Samples of 20 ms with the higher rate.
pub const SAMPLES: usize = 320;
/// The longest frame with its header, and a reserve.
const LONGEST: usize = 64;
/// NO_DATA with a good quality bit: the decoder goes on by itself.
const NOTHING: u8 = 15 << 3 | 4;

type Init = unsafe extern "C" fn() -> *mut c_void;
type InitDtx = unsafe extern "C" fn(c_int) -> *mut c_void;
type Exit = unsafe extern "C" fn(*mut c_void);
type EncodeNarrow =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_short, *mut c_uchar, c_int) -> c_int;
type EncodeWide =
    unsafe extern "C" fn(*mut c_void, c_int, *const c_short, *mut c_uchar, c_int) -> c_int;
type Decode = unsafe extern "C" fn(*mut c_void, *const c_uchar, *mut c_short, c_int);

enum Start {
    Plain(Init),
    /// Whether to describe silence instead of sending it.
    Dtx(InitDtx),
}

struct Calls {
    _libraries: Vec<Library>,
    encoder: (Start, Exit),
    decoder: (Init, Exit),
    encode: EncodeWide,
    decode: Decode,
}

/// One codec which this system has.
#[derive(Clone)]
pub struct Kit {
    pub codec: Codec,
    calls: Arc<Calls>,
}

fn narrow() -> Option<Calls> {
    let names: [&CStr; 2] = [c"libopencore-amrnb.so.0", c"libopencore-amrnb.so"];
    let library = Library::open(&names)?;
    // SAFETY: the types are the ones of opencore-amrnb/interf_{enc,dec}.h,
    // and Calls keeps the library.
    unsafe {
        let encode: EncodeNarrow = library.find(c"Encoder_Interface_Encode")?;
        Some(Calls {
            encoder: (
                Start::Dtx(library.find(c"Encoder_Interface_init")?),
                library.find(c"Encoder_Interface_exit")?,
            ),
            decoder: (
                library.find(c"Decoder_Interface_init")?,
                library.find(c"Decoder_Interface_exit")?,
            ),
            encode,
            decode: library.find(c"Decoder_Interface_Decode")?,
            _libraries: vec![library],
        })
    }
}

fn wide() -> Option<Calls> {
    let names: [&CStr; 2] = [c"libopencore-amrwb.so.0", c"libopencore-amrwb.so"];
    let decoder = Library::open(&names)?;
    let encoder = Library::open(&[c"libvo-amrwbenc.so.0", c"libvo-amrwbenc.so"])?;
    // SAFETY: as above, for opencore-amrwb/dec_if.h and vo-amrwbenc/enc_if.h.
    unsafe {
        Some(Calls {
            encoder: (
                Start::Plain(encoder.find(c"E_IF_init")?),
                encoder.find(c"E_IF_exit")?,
            ),
            decoder: (decoder.find(c"D_IF_init")?, decoder.find(c"D_IF_exit")?),
            encode: encoder.find(c"E_IF_encode")?,
            decode: decoder.find(c"D_IF_decode")?,
            _libraries: vec![encoder, decoder],
        })
    }
}

/// What this system has, best first.
pub fn kits() -> Vec<Kit> {
    let all = [(Codec::Wide, wide()), (Codec::Narrow, narrow())];
    all.into_iter()
        .filter_map(|(codec, calls)| {
            Some(Kit {
                codec,
                calls: Arc::new(calls?),
            })
        })
        .collect()
}

pub struct Encoder(Kit, *mut c_void);
pub struct Decoder(Kit, *mut c_void);

// Each state is only used through &mut, and has no thread of its own.
unsafe impl Send for Encoder {}
unsafe impl Send for Decoder {}

impl Kit {
    pub fn samples(&self) -> usize {
        self.codec.step() as usize
    }

    pub fn encoder(&self) -> Option<Encoder> {
        // SAFETY: no arguments, or a flag.
        let state = unsafe {
            match self.calls.encoder.0 {
                Start::Plain(start) => start(),
                Start::Dtx(start) => start(0),
            }
        };
        (!state.is_null()).then(|| Encoder(self.clone(), state))
    }

    pub fn decoder(&self) -> Option<Decoder> {
        // SAFETY: no arguments.
        let state = unsafe { (self.calls.decoder.0)() };
        (!state.is_null()).then(|| Decoder(self.clone(), state))
    }
}

impl Encoder {
    /// One frame of exactly 20 ms in a speech mode of this codec.
    pub fn encode(&mut self, mode: u8, sound: &[i16]) -> Option<Frame> {
        let kit = &self.0;
        if sound.len() != kit.samples() || mode > kit.codec.best() {
            return None;
        }
        let mut out = [0u8; LONGEST];
        // SAFETY: a live state, as many samples as the codec reads, and more
        // room than its longest frame needs.
        let size =
            unsafe { (kit.calls.encode)(self.1, mode.into(), sound.as_ptr(), out.as_mut_ptr(), 0) };
        let size = usize::try_from(size).ok()?;
        Frame::stored(kit.codec, out.get(..size)?)
    }
}

impl Decoder {
    /// None: nothing came, so the decoder covers the gap.
    pub fn decode(&mut self, frame: Option<&Frame>) -> Vec<i16> {
        let kit = &self.0;
        // The size of a stored frame is always right for its type. The room
        // behind it is for a library which would read ahead.
        let mut bytes = frame.map_or(vec![NOTHING], Frame::store);
        bytes.resize(LONGEST, 0);
        let mut out = vec![0i16; SAMPLES];
        // SAFETY: a live state and a complete frame. Both codecs write no
        // more than SAMPLES.
        unsafe { (kit.calls.decode)(self.1, bytes.as_ptr(), out.as_mut_ptr(), 0) };
        out.truncate(kit.samples());
        out
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: from the matching start, once.
        unsafe { (self.0.calls.encoder.1)(self.1) };
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { (self.0.calls.decoder.1)(self.1) };
    }
}
