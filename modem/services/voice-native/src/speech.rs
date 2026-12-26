// SPDX-License-Identifier: GPL-2.0-or-later
//! Speech parameters for the modem's echo canceller and noise reduction.
//!
//! Without them the modem runs its built-in defaults on every output. The
//! phone's own software hands over one 48 KiB block per output through the
//! memory it shares with the modem's speech engine and names that block in
//! SPEECH_ON and ROUTING. This file only knows the layout of the block. All
//! values come at run time from the parameter files of the same phone
//! (vendor/etc/audio_param); none of them is part of this program.
use crate::controls::Local;
use crate::{invalid, Result};
use std::path::Path;

pub const BLOCK: usize = 0xc000;
/// The shared memory has room for three blocks.
pub const LAST_PLACE: u32 = 2 * BLOCK as u32;
const HEAD: usize = 0xc00;
/// The block names the volume step. There is one level for the whole call
/// here, close to the loudest step, so that step is used throughout.
const VOLUME: u16 = 7;
/// The maker's scene without any special mode.
const SCENE: &str = "Default";
const VERSION: &str = "3.0";
const COMMON: [&str; 2] = ["speech_common_para", "debug_info"];
const MODE: [&str; 8] = [
    "speech_mode_para",
    "sph_in_fir",
    "sph_out_fir",
    "sph_in_iir_mic1_dsp",
    "sph_in_iir_mic2_dsp",
    "sph_in_iir_enh_dsp",
    "sph_out_iir_enh_dsp",
    "speech_mode_para_ext",
];

/// Which outputs get their own parameters. Off unless a file asks for it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Trial {
    pub speaker: bool,
    pub others: bool,
    pub gains: bool,
}
impl Trial {
    /// "speaker" or "all", optionally followed by "gains". Anything else,
    /// also an empty or a missing file, changes nothing.
    pub fn parse(text: &str) -> Self {
        let mut words = text.split_ascii_whitespace();
        let others = match words.next() {
            Some("speaker") => false,
            Some("all") => true,
            _ => return Self::default(),
        };
        let gains = match words.next() {
            None => false,
            Some("gains") => true,
            Some(_) => return Self::default(),
        };
        if words.next().is_some() {
            return Self::default();
        }
        Self {
            speaker: true,
            others,
            gains,
        }
    }
    pub fn wants(self, output: Local) -> bool {
        match output {
            Local::Speaker => self.speaker,
            _ => self.others,
        }
    }
}

/// Where the block lies in the shared memory, and what the message repeats.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Given {
    pub index: u32,
    pub common: [u16; 12],
    pub debug: [u16; 16],
}

/// Levels that the parameters were made for. The microphone's exist for every
/// output, those of the sound only for the speaker: at the ear a louder
/// setting than today's is no subject of a trial.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Levels {
    pub pga: usize,
    pub uplink: i16,
    /// Line output step and the modem's share.
    pub sound: Option<(usize, i16)>,
}

fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(at) = rest.find('=') {
        let key = rest[..at]
            .trim_end()
            .rsplit([' ', '\t', '\n', '\r'])
            .next()?;
        let value = rest[at + 1..].trim_start();
        let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, tail) = value[1..].split_once(quote)?;
        if key == name {
            return Some(value);
        }
        rest = tail;
    }
    None
}

/// Start tags in order. The files are flat; comments are skipped.
fn tags(mut text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    while let Some(at) = text.find('<') {
        text = &text[at + 1..];
        let (body, end) = if text.starts_with("!--") {
            ("", "-->")
        } else {
            (text, ">")
        };
        let Some(close) = text.find(end) else { break };
        if !body.is_empty() && !body.starts_with(['?', '/', '!']) {
            out.push(body[..close].trim_end_matches('/').trim());
        }
        text = &text[close + end.len()..];
    }
    out
}

struct Values {
    tree: Vec<(String, u32)>,
    units: Vec<(u32, String, String)>,
}
impl Values {
    fn parse(text: &str) -> Result<Self> {
        let bad = || invalid("speech parameter file");
        let (mut tree, mut units, mut unit) = (Vec::new(), Vec::new(), None);
        let id = |tag| {
            attribute(tag, "param_id")
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or_else(bad)
        };
        for tag in tags(text) {
            if tag.starts_with("ParamUnit ") {
                unit = Some(id(tag)?);
            } else if tag.starts_with("Param ") {
                if let Some(path) = attribute(tag, "path") {
                    tree.push((path.to_owned(), id(tag)?));
                } else {
                    let name = attribute(tag, "name").ok_or_else(bad)?;
                    let value = attribute(tag, "value").ok_or_else(bad)?;
                    units.push((unit.ok_or_else(bad)?, name.to_owned(), value.to_owned()));
                }
            }
        }
        if tree.is_empty() || units.is_empty() {
            return Err(bad());
        }
        Ok(Self { tree, units })
    }

    /// The most specific row: drop keys from the last one, the first is the
    /// most significant.
    fn unit(&self, keys: &[&str]) -> Result<u32> {
        for mask in (0..1u32 << keys.len()).rev() {
            let path = keys
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & 1 << (keys.len() - 1 - i) != 0)
                .map(|(_, key)| *key)
                .collect::<Vec<_>>()
                .join(",");
            if let Some((_, id)) = self.tree.iter().find(|(p, _)| *p == path) {
                return Ok(*id);
            }
        }
        Err(invalid("speech parameter path"))
    }

    fn text(&self, unit: u32, name: &str) -> Result<&str> {
        self.units
            .iter()
            .find(|(id, key, _)| *id == unit && key == name)
            .map(|(_, _, value)| value.as_str())
            .ok_or_else(|| invalid("speech parameter name"))
    }

    fn words(&self, keys: &[&str], name: &str) -> Result<Vec<u16>> {
        self.words_of(self.unit(keys)?, name)
    }

    fn words_of(&self, unit: u32, name: &str) -> Result<Vec<u16>> {
        self.text(unit, name)?
            .split(',')
            .map(|s| {
                let s = s.trim();
                match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                    Some(hex) => u16::from_str_radix(hex, 16).ok(),
                    None => s.parse().ok(),
                }
                .ok_or_else(|| invalid("speech parameter value"))
            })
            .collect()
    }

    fn numbers(&self, keys: &[&str], name: &str) -> Result<Vec<i32>> {
        self.text(self.unit(keys)?, name)?
            .split(',')
            .map(|s| s.trim().parse().map_err(|_| invalid("speech level value")))
            .collect()
    }
}

/// Names of one category type, in the order of the description file.
fn category(text: &str, kind: &str) -> Vec<String> {
    let mut inside = false;
    let mut out = Vec::new();
    for tag in tags(text) {
        if tag.starts_with("CategoryType ") {
            inside = attribute(tag, "name") == Some(kind);
        } else if tag.starts_with("Category ") && inside {
            out.extend(attribute(tag, "name").map(str::to_owned));
        }
    }
    out
}

fn profile(output: Local, headset_mic: bool) -> (&'static str, u16) {
    match output {
        Local::Earpiece => ("Normal", 1),
        // The phone's software always uses both microphones here.
        Local::Speaker => ("MagiConference", 2),
        Local::Headset if headset_mic => ("4_pole_Headset", 4),
        Local::Headset => ("3_pole_Headset", 8),
    }
}

struct Writer {
    data: Vec<u8>,
    at: usize,
}
impl Writer {
    fn put(&mut self, words: &[u16]) -> Result<()> {
        let end = self.at + words.len() * 2;
        let slot = self
            .data
            .get_mut(self.at..end)
            .ok_or_else(|| invalid("speech parameters too long"))?;
        for (to, word) in slot.chunks_exact_mut(2).zip(words) {
            to.copy_from_slice(&word.to_le_bytes());
        }
        self.at = end;
        Ok(())
    }
    fn list(&mut self, words: &[u16]) -> Result<()> {
        self.put(&[u16::try_from(words.len()).map_err(|_| invalid("speech list"))?])?;
        self.put(words)
    }
    fn section(&mut self, kind: u16, tail: [u16; 3]) -> Result<()> {
        self.put(&[1, kind, 0x1010, 0, 0, tail[0], tail[1], tail[2]])
    }
    /// Move forward only. Two parts never overlap.
    fn seek(&mut self, at: usize) -> Result<()> {
        if at < self.at || at > self.data.len() {
            return Err(invalid("speech parameters overlap"));
        }
        self.at = at;
        Ok(())
    }
}

pub struct Parameters {
    general: Values,
    noise: Values,
    clarity: Values,
    network: Values,
    speech: Values,
    bands: Vec<String>,
    noise_bands: Vec<String>,
    noise_profiles: Vec<String>,
    networks: Vec<String>,
    count: u16,
}
impl Parameters {
    pub fn load(dir: &Path) -> Result<Self> {
        let read = |name: &str| std::fs::read_to_string(dir.join(name));
        let values = |kind: &str| Values::parse(&read(&format!("{kind}_AudioParam.xml"))?);
        let describe = |kind: &str| read(&format!("{kind}_ParamUnitDesc.xml"));
        let options = read("AudioParamOptions.xml")?;
        // Another version of the block has another layout.
        let version = tags(&options)
            .into_iter()
            .find(|t| attribute(t, "name") == Some("SPH_PARAM_VERSION"))
            .and_then(|t| attribute(t, "value"));
        if version != Some(VERSION) {
            return Err(invalid("speech parameter version"));
        }
        let noise = describe("SpeechDMNR")?;
        Ok(Self {
            general: values("SpeechGeneral")?,
            noise: values("SpeechDMNR")?,
            clarity: values("SpeechMagiClarity")?,
            network: values("SpeechNetwork")?,
            speech: values("Speech")?,
            bands: category(&describe("Speech")?, "Band"),
            noise_bands: category(&noise, "Band"),
            noise_profiles: category(&noise, "Profile"),
            networks: category(&describe("SpeechNetwork")?, "Network"),
            count: 0,
        })
    }

    fn band(name: &str) -> Result<u16> {
        match name {
            "NB" => Ok(0x1000),
            "WB" => Ok(0x2000),
            "SWB" => Ok(0x3000),
            "FB" => Ok(0x4000),
            _ => Err(invalid("speech band")),
        }
    }

    /// The network name for one bit of the modem's network list. The first
    /// name whose support mask has the bit wins, else the first of all.
    fn network(&self, bit: usize) -> Result<(&str, u16)> {
        let mut found = self.networks.first();
        for name in &self.networks {
            let mask = self.network.words(&[name], "speech_network_support")?;
            if mask.first().is_some_and(|m| m >> bit & 1 != 0) {
                found = Some(name);
                break;
            }
        }
        let name = found.ok_or_else(|| invalid("speech network"))?;
        let key = match name.as_str() {
            "GSM" => 1,
            "WCDMA" | "WCDMA_FDD" => 2,
            "VoLTE" => 4,
            "ViLTE" => 8,
            "C2K" => 0x10,
            "VoWifi" => 0x20,
            "Viwifi" => 0x40,
            "5G" => 0x80,
            _ => 0,
        };
        Ok((name, key))
    }

    pub fn common(&self) -> Result<([u16; 12], [u16; 16])> {
        let fixed = || invalid("speech common parameters");
        let common = self.general.words(&["Common"], COMMON[0])?;
        let debug = self.general.words(&["Common"], COMMON[1])?;
        let common = <[u16; 12]>::try_from(common).map_err(|_| fixed())?;
        let debug = <[u16; 16]>::try_from(debug).map_err(|_| fixed())?;
        // This word would select one of the maker's test scenes.
        if debug[10] != 0 {
            return Err(fixed());
        }
        Ok((common, debug))
    }

    pub fn block(&mut self, output: Local, headset_mic: bool) -> Result<Vec<u8>> {
        let (profile, device) = profile(output, headset_mic);
        let (common, debug) = self.common()?;
        let mut out = Writer {
            data: vec![0; BLOCK],
            at: HEAD,
        };
        out.section(0xb, [self.count, device, VOLUME])?;
        out.list(&common)?;
        out.list(&debug)?;
        out.seek(out.at + 0x3c)?;
        out.put(&[0x0b0b])?;

        out.seek(out.at + 6)?;
        out.section(0xc, [0; 3])?;
        for (i, band) in self.noise_bands.iter().enumerate() {
            for (j, name) in self.noise_profiles.iter().enumerate() {
                let words = self.noise.words(&[band, name], "dmnr_para")?;
                let key = 0x1000u16.checked_shl(i as u32).unwrap_or(0) | 1;
                out.put(&[key + j as u16])?;
                out.list(&words)?;
                out.seek(out.at + words.len() * 2)?;
            }
        }
        out.seek(match self.noise_bands.len() {
            2 => out.at + 0x790,
            3 => out.at + 0x3c8,
            _ => out.at,
        })?;
        out.put(&[0x0c0c])?;

        out.seek(out.at + 6)?;
        out.section(0xd, [0; 3])?;
        out.list(&self.clarity.words(&["Common"], "shape_rx_fir_para")?)?;
        out.seek(out.at + 0x3c)?;
        out.put(&[0x0d0d])?;

        out.seek(out.at + 6)?;
        out.section(0xa, [0; 3])?;
        for bit in 0..8 {
            match bit {
                2 => out.seek(0x4c00)?,
                5 => out.seek(0x8c00)?,
                _ => (),
            }
            let (network, network_key) = self.network(bit)?;
            for band in &self.bands {
                out.put(&[Self::band(band)? | network_key])?;
                let step = VOLUME.to_string();
                let keys = [SCENE, band.as_str(), profile, &step, network];
                let unit = self.speech.unit(&keys)?;
                for name in MODE {
                    out.list(&self.speech.words_of(unit, name)?)?;
                }
                out.seek(out.at + 2)?;
            }
            // The gap before a fixed start needs no room of its own.
            if !matches!(bit, 1 | 4) {
                out.seek(out.at + 0x438)?;
            }
        }
        out.put(&[0x0a0a])?;
        self.count = (self.count + 1) % 256;
        Ok(out.data)
    }

    /// The levels are spread over four more files: a step of the call volume
    /// selects a row, the row gives the codec's and the modem's share. The
    /// modem counts in quarters of a decibel. The wide band row is used on
    /// every network: VoLTE calls are wide band.
    pub fn levels(dir: &Path, output: Local, headset_mic: bool) -> Result<Levels> {
        let values = |kind: &str| {
            Values::parse(&std::fs::read_to_string(
                dir.join(format!("{kind}_AudioParam.xml")),
            )?)
        };
        let pick = |list: Vec<i32>, at: i32| {
            usize::try_from(at)
                .ok()
                .and_then(|i| list.get(i).copied())
                .ok_or_else(|| invalid("speech level index"))
        };
        let range = || invalid("speech level range");
        let quarter = |db: i32| i16::try_from(db * 4).map_err(|_| range());
        let (name, map) = match output {
            Local::Earpiece => ("RCV", "RCV"),
            Local::Speaker => ("SPK", "SPK_LO"),
            Local::Headset if headset_mic => ("HS", "HS"),
            Local::Headset => ("HP", "HP"),
        };
        let volume = values("SpeechVol")?;
        let row = ["WB", name, "GSM"];
        let codec = values("Volume")?;

        let wanted = pick(volume.numbers(&row, "ul_gain")?, 0)?;
        let up = values("VolumeGainMapUL")?;
        let at = pick(up.numbers(&[map], "mic_idx_range_max")?, 0)? - wanted;
        let uplink = quarter(pick(up.numbers(&[map], "swagc_gain_map")?, at)?)?;
        let amplifier = pick(up.numbers(&[map], "ul_pga_gain_map")?, at)?;
        let most = pick(codec.numbers(&["Common_SPK_LO"], "ul_pga_gain_map_max")?, 0)?;
        let pga = usize::try_from((most - amplifier) / 6).map_err(|_| range())?;

        let sound = if output == Local::Speaker {
            let step = pick(volume.numbers(&row, "dl_gain")?, i32::from(VOLUME))?;
            let down = values("VolumeGainMap")?;
            let analog = pick(down.numbers(&[map], "dl_analog_gain")?, step)?;
            let digital = quarter(pick(down.numbers(&[map], "dl_digital_gain")?, step)?)?;
            let place = codec
                .numbers(&["Common_SPK_LO"], "lineout_buffer_gain_db")?
                .iter()
                .position(|&db| db == analog)
                .ok_or_else(range)?;
            // Louder than today is never a trial.
            if place > 18 || !(-160..=-10).contains(&digital) {
                return Err(range());
            }
            Some((place, digital))
        } else {
            None
        };
        if pga > 3 || !(0..=92).contains(&uplink) {
            return Err(range());
        }
        Ok(Levels { pga, uplink, sound })
    }
}
