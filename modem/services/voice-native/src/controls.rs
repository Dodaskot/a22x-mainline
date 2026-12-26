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

/// The headset the person chose, named next to the request it belongs to.
/// The desktop's selector gets exactly this text and checks it again.
pub fn headset(text: &str) -> Option<&str> {
    let line = |key: &str| {
        text.lines()
            .filter_map(|row| row.trim().split_once('='))
            .find_map(|(name, value)| (name == key).then_some(value))
    };
    line("bt")?;
    line("headset").filter(|a| {
        a.len() == 17
            && a.bytes().enumerate().all(|(i, c)| match i % 3 {
                2 => c == b':',
                _ => c.is_ascii_hexdigit(),
            })
    })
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

/// Script for `amixer -s`: one `cset` line per row, in order. The single quotes
/// keep spaces inside the name and the value, as alsa-utils split_line() reads
/// them. None if any text could be read differently (quote, backslash, line
/// break or comment start), so the caller keeps the exact per-row path.
pub fn mixer_script(rows: &[(&str, &str)]) -> Option<String> {
    let plain = |s: &str| {
        !s.is_empty()
            && !s
                .chars()
                .any(|c| matches!(c, '\'' | '"' | '\\' | '\n' | '\r' | '\0'))
    };
    let mut out = String::new();
    for (key, value) in rows {
        if !plain(key) || !plain(value) {
            return None;
        }
        out.push_str(&format!("cset name='{key}' '{value}'\n"));
    }
    Some(out)
}

#[cfg(test)]
mod script_tests {
    use super::*;

    /// Port of alsa-utils amixer.c split_line(), the reader of `amixer -s`.
    fn split_line(line: &str) -> Vec<String> {
        let b: Vec<char> = line.chars().collect();
        let (mut i, mut out) = (0, Vec::new());
        loop {
            while i < b.len() && b[i].is_whitespace() {
                i += 1;
            }
            if i >= b.len() || b[i] == '#' || b[i] == '!' {
                return out;
            }
            let (mut esc, mut quote, mut tok) = (false, None, String::new());
            while i < b.len() && b[i] != '\n' {
                let c = b[i];
                i += 1;
                if esc {
                    esc = false;
                } else if c.is_whitespace() && quote.is_none() {
                    break;
                } else if c == '\\' {
                    esc = true;
                    continue;
                } else if c == '\'' || c == '"' {
                    if quote.is_none() {
                        quote = Some(c);
                        continue;
                    } else if quote == Some(c) {
                        quote = None;
                        continue;
                    }
                }
                tok.push(c);
            }
            out.push(tok);
        }
    }

    #[test]
    fn every_shipped_row_reads_back_as_the_per_row_arguments() {
        let mut all: Vec<Row> = Vec::new();
        for set in [MIC, OFF, OUT_OFF] {
            all.extend_from_slice(set);
        }
        for l in [Local::Earpiece, Local::Speaker, Local::Headset] {
            all.extend_from_slice(l.rows());
        }
        for r in [
            Route::new(Local::Headset, true),
            Route::new(Local::Earpiece, false),
        ] {
            all.extend_from_slice(r.mic());
        }
        assert!(all.len() > 30);
        let script = mixer_script(&all).unwrap();
        assert_eq!(script.lines().count(), all.len());
        for (line, (key, value)) in script.lines().zip(&all) {
            // The per-row path runs: amixer -q cset "name='KEY'" VALUE, so the
            // control reaches alsa as name=KEY after the shell-free argv split.
            assert_eq!(split_line(line), ["cset", &format!("name={key}"), value]);
        }
    }

    #[test]
    fn ambiguous_text_is_refused() {
        for bad in ["a'b", "a\"b", "a\\b", "a\nb", ""] {
            assert!(mixer_script(&[(bad, "on")]).is_none());
            assert!(mixer_script(&[("PCM", bad)]).is_none());
        }
        assert_eq!(mixer_script(&[]).as_deref(), Some(""));
    }
}
