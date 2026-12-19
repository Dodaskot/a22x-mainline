// SPDX-License-Identifier: GPL-2.0-or-later
use crate::{invalid, Result};
use std::collections::BTreeSet;

pub const CARD: &str = "mt6833mt6359";
pub const CROSS: [&str; 4] = [
    "PCM_2_PB_CH1 DL2_CH1",
    "PCM_2_PB_CH2 DL2_CH2",
    "UL2_CH1 PCM_2_CAP_CH1",
    "UL2_CH2 PCM_2_CAP_CH1",
];
pub const DIRECT: [&str; 4] = [
    "PCM_2_PB_CH1 ADDA_UL_CH1",
    "PCM_2_PB_CH2 ADDA_UL_CH2",
    "ADDA_DL_CH1 PCM_2_CAP_CH1",
    "ADDA_DL_CH2 PCM_2_CAP_CH1",
];
pub type Row = (&'static str, &'static str);
pub const MIC: &[Row] = &[
    ("ADDA_UL_Mux", "MTKAIF"),
    ("UL_SRC_MUX", "AMIC"),
    ("MISO0_MUX", "UL1_CH1"),
    ("MISO1_MUX", "UL1_CH2"),
    ("PGA_L_Mux", "AIN0"),
    ("ADC_L_Mux", "Left Preamplifier"),
    ("PGA_R_Mux", "AIN3"),
    ("ADC_R_Mux", "Right Preamplifier"),
    ("PGA1 Volume", "3"),
    ("PGA2 Volume", "3"),
    ("ADDA_DL_CH1 DL1_CH1", "on"),
    ("ADDA_DL_CH2 DL1_CH2", "on"),
    ("DAC In Mux", "Normal Path"),
    ("UL1_CH1 ADDA_UL_CH1", "on"),
    ("UL1_CH2 ADDA_UL_CH2", "on"),
];
pub const OUT_OFF: &[Row] = &[
    ("RCV Mux", "Open"),
    ("Speaker Switch", "off"),
    ("LOL Mux", "Open"),
    ("HP Mux", "Open"),
];
pub const OFF: &[Row] = &[
    ("RCV Mux", "Open"),
    ("Speaker Switch", "off"),
    ("LOL Mux", "Open"),
    ("ADC_L_Mux", "Idle"),
    ("ADC_R_Mux", "Idle"),
    ("PGA_L_Mux", "None"),
    ("PGA_R_Mux", "None"),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Local {
    Earpiece,
    Speaker,
    Headset,
}
impl Local {
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "earpiece" => Some(Self::Earpiece),
            "speaker" => Some(Self::Speaker),
            "headset" => Some(Self::Headset),
            _ => None,
        }
    }
    pub fn rows(self) -> &'static [Row] {
        match self {
            Self::Earpiece => &[("RCV Mux", "Voice Playback"), ("Handset Volume", "12")],
            Self::Speaker => &[
                ("LOL Mux", "Playback_L_DAC"),
                ("Lineout Volume", "0,0"),
                ("Speaker Switch", "on"),
            ],
            Self::Headset => &[
                ("HP Mux", "Audio Playback"),
                ("Headset Volume", "10,10"),
                ("Headphone Switch", "on"),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Route {
    pub output: Local,
    pub headset_mic: bool,
}
impl Route {
    pub fn new(output: Local, has_mic: bool) -> Self {
        Self {
            output,
            headset_mic: output == Local::Headset && has_mic,
        }
    }
    pub fn mic(self) -> &'static [Row] {
        if self.headset_mic {
            &[
                ("PGA_L_Mux", "AIN1"),
                ("ADC_L_Mux", "Left Preamplifier"),
                ("Headset Mic Switch", "on"),
            ]
        } else {
            &[
                ("PGA_L_Mux", "AIN0"),
                ("ADC_L_Mux", "Left Preamplifier"),
                ("Headset Mic Switch", "off"),
            ]
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct Jack {
    pub headphones: bool,
    pub microphone: bool,
    pub clear: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub output: Option<Local>,
    pub bluetooth: bool,
    pub muted: bool,
    pub generation: Option<String>,
    pub release: Option<String>,
}
impl Request {
    pub fn parse(bytes: &[u8], entry: u64, now: u64) -> Result<Self> {
        let mut req = Self::default();
        for row in std::str::from_utf8(bytes)
            .map_err(|_| invalid("control encoding"))?
            .lines()
        {
            let Some((key, value)) = row.trim().split_once('=') else {
                continue;
            };
            match key {
                "route" if value == "bluetooth" => {
                    req.output = None;
                    req.bluetooth = true;
                }
                "route" if Local::parse(value).is_some() => {
                    req.output = Local::parse(value);
                    req.bluetooth = false;
                }
                "mute" if matches!(value, "0" | "1") => req.muted = value == "1",
                "bt" | "bt_release"
                    if (1..=20).contains(&value.len())
                        && value.bytes().all(|c| c.is_ascii_digit()) =>
                {
                    let Ok(t) = value.parse::<u64>() else {
                        continue;
                    };
                    if t <= now {
                        if key == "bt" && t >= entry {
                            req.generation = Some(value.to_owned())
                        } else if key == "bt_release" && t > 0 {
                            req.release = Some(value.to_owned())
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(req)
    }
    pub fn token(&self) -> Option<&str> {
        self.generation.as_deref().filter(|_| self.bluetooth)
    }
    pub fn release(&self) -> Option<&str> {
        self.release
            .as_deref()
            .filter(|_| self.output.is_some() && self.generation.is_none())
    }
    pub fn local(&self, jack: Jack, default: Local) -> Route {
        let output = if self.output == Some(Local::Speaker) {
            Local::Speaker
        } else if jack.headphones {
            Local::Headset
        } else if self.bluetooth {
            Local::Earpiece
        } else {
            self.output.unwrap_or(default)
        };
        Route::new(output, jack.microphone)
    }
    pub fn fallback(&self, jack: Jack) -> Route {
        let output = if self.output == Some(Local::Speaker) {
            Local::Speaker
        } else if jack.headphones {
            Local::Headset
        } else {
            Local::Earpiece
        };
        Route::new(output, jack.microphone)
    }
}

fn switch_value(line: &str) -> Option<bool> {
    match line.trim().strip_prefix(':')?.trim() {
        "values=on" | "values=1" => Some(true),
        "values=off" | "values=0" => Some(false),
        _ => None,
    }
}

/// A declaration such as "type=BOOLEAN,values=1" does not describe
/// the switch state. Require one value and one declaration per control.
pub fn mixer_contents(text: &str) -> Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    let mut active = BTreeSet::new();
    let mut sections = text.lines().peekable();
    while let Some(header) = sections.next() {
        let Some((id, suffix)) = header
            .strip_prefix("numid=")
            .and_then(|s| s.split_once(",iface=MIXER,name='"))
        else {
            continue;
        };
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Some((name, _)) = suffix.split_once('\'') else {
            continue;
        };
        if !(name.starts_with("PCM_2_PB_CH")
            || name.starts_with("UL2_CH")
            || name.contains(" PCM_2_CAP_CH")
            || name.contains(" DL2_CH"))
        {
            continue;
        }
        if !keys.insert(name) {
            return Err(invalid("duplicate mixer key"));
        }
        let mut boolean = false;
        let mut value = None;
        while sections.peek().is_some_and(|s| !s.starts_with("numid=")) {
            let row = sections.next().unwrap();
            boolean |= row.split([',', ' ']).any(|part| part == "type=BOOLEAN");
            if let Some(on) = switch_value(row) {
                if value.replace(on).is_some() {
                    return Err(invalid("duplicate mixer value"));
                }
            }
        }
        if !boolean || value.is_none() {
            return Err(invalid("unknown mixer value"));
        }
        if value == Some(true) {
            active.insert(name.to_owned());
        }
    }
    if !CROSS.iter().all(|k| keys.contains(k)) {
        return Err(invalid("missing mixer controls"));
    }
    Ok(active)
}
pub fn jack_value(text: &str) -> (bool, bool) {
    let values: Vec<_> = text
        .lines()
        .map(str::trim)
        .filter(|s| s.starts_with(": values="))
        .collect();
    let present = values
        .iter()
        .any(|s| matches!(*s, ": values=on" | ": values=1"));
    let clear = matches!(values.as_slice(), [": values=off" | ": values=0"]);
    (present, clear)
}
