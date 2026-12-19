// SPDX-License-Identifier: GPL-2.0-or-later
//! Parsers for complete byte samples provided by the caller. All checks are
//! local to a single sample. No past values or defaults fill missing fields.

use crate::{Error::Unknown, Link, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// Presence of the fs field, independent of its value.
    pub fs: bool,
    pub finished: Option<bool>,
}

fn words(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    input
        .split(|c| matches!(c, b' ' | b'\t'..=b'\r'))
        .filter(|field| !field.is_empty())
}

fn lines(input: &[u8]) -> impl Iterator<Item = &[u8]> {
    input.split(|&c| c == b'\n').map(<[u8]>::trim_ascii)
}

// A bare key and an empty value both lack a usable observation.
fn pair(field: &[u8]) -> (&[u8], &[u8]) {
    match field.iter().position(|&b| b == b'=') {
        Some(i) => (&field[..i], &field[i + 1..]),
        None => (field, &[]),
    }
}

fn selected<'a, const N: usize>(
    fields: impl Iterator<Item = &'a [u8]>,
    names: [&[u8]; N],
) -> Result<[Option<&'a [u8]>; N]> {
    let mut values = [None; N];
    for field in fields {
        let (key, value) = pair(field);
        if let Some(i) = names.iter().position(|&name| name == key) {
            if value.is_empty() || values[i].replace(value).is_some() {
                return Err(Unknown);
            }
        }
    }
    Ok(values)
}

fn bit(value: &[u8]) -> Result<bool> {
    match value {
        b"0" => Ok(false),
        b"1" => Ok(true),
        _ => Err(Unknown),
    }
}

/// Require a complete first line, including its LF within 513 bytes. Even
/// extension fields must have distinct, nonempty names and nonempty values.
pub fn continuity(input: &[u8]) -> Result<bool> {
    let prefix = &input[..input.len().min(513)];
    let end = prefix.iter().position(|&b| b == b'\n').ok_or(Unknown)?;
    let line = &prefix[..end];
    // The line bound keeps rescanning small and avoids allocating a key set.
    for (i, field) in words(line).enumerate() {
        let (name, value) = pair(field);
        if name.is_empty()
            || value.is_empty()
            || words(line).take(i).any(|prior| pair(prior).0 == name)
        {
            return Err(Unknown);
        }
    }
    let [Some(b"1"), Some(b"1"), Some(finished), Some(result)] = selected(
        words(line),
        [b"enabled", b"attempted", b"finished", b"result"],
    )?
    else {
        return Err(Unknown);
    };
    let digits = result.strip_prefix(b"-").unwrap_or(result);
    if !(1..=10).contains(&digits.len()) || !digits.iter().all(u8::is_ascii_digit) {
        return Err(Unknown);
    }
    bit(finished)
}

/// At least one of the two recognized fields must be present. Unrelated
/// tokens, including repeated extension fields, are ignored.
pub fn state(input: &[u8]) -> Result<State> {
    let [fs, finished] = selected(words(input), [b"fs", b"finished"])?;
    if fs.is_none() && finished.is_none() {
        return Err(Unknown);
    }
    Ok(State {
        fs: fs.is_some(),
        finished: finished.map(bit).transpose()?,
    })
}

/// A coherent opposite state is false. A mixed or incomplete sample is unknown.
pub fn power(input: &[u8], on: bool) -> Result<bool> {
    match selected(
        lines(input),
        [b"held", b"powered", b"control", b"isolation"],
    )? {
        [Some(b"1"), Some(b"1"), Some(b"0xd"), Some(b"0x0")] => Ok(on),
        [Some(b"0"), Some(b"0"), Some(b"0x8"), Some(b"0x3")] => Ok(!on),
        _ => Err(Unknown),
    }
}

fn number(bytes: &[u8], allow_hex: bool) -> Result<u32> {
    let (radix, digits) = match bytes {
        [b'0', b'x' | b'X', tail @ ..] if allow_hex => (16, tail),
        _ => (10, bytes),
    };
    // from_str_radix permits a leading plus. Observations are unsigned digits.
    if digits.starts_with(b"+") {
        return Err(Unknown);
    }
    let text = core::str::from_utf8(digits).map_err(|_| Unknown)?;
    u32::from_str_radix(text, radix).map_err(|_| Unknown)
}

/// Return the verified saved values in buck4, buck1, vpu order.
pub fn saved(input: &[u8]) -> Result<[u32; 3]> {
    let [Some(b"defaults_saved_reboot_lifetime"), Some(b"0"), Some(a), Some(b), Some(c)] =
        selected(
            lines(input),
            [
                b"phase",
                b"epoch_count",
                b"saved_buck4",
                b"saved_buck1",
                b"saved_vpu",
            ],
        )?
    else {
        return Err(Unknown);
    };
    let values = [number(a, true)?, number(b, true)?, number(c, true)?];
    match values {
        [0x30..=0xbf, 0x30..=0xbf, 1..=0x7f] => Ok(values),
        _ => Err(Unknown),
    }
}

/// Parse a positive decimal index and an unsigned decimal or hex flags word.
pub fn link(ifindex: &[u8], flags: &[u8]) -> Result<Link> {
    let ifindex = number(ifindex.trim_ascii(), false)?;
    if ifindex == 0 {
        return Err(Unknown);
    }
    Ok(Link {
        ifindex,
        up: number(flags.trim_ascii(), true)? & 1 != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{format, vec::Vec};

    const FIRST: &str = "enabled=1 attempted=1 finished=0 result=-42";
    const ON: &str = "held=1\npowered=1\ncontrol=0xd\nisolation=0x0";
    const PHASE: &str = "phase=defaults_saved_reboot_lifetime\nepoch_count=0";
    const SAVED: &str = "saved_buck4=0x30\nsaved_buck1=191\nsaved_vpu=0X7F";

    #[test]
    fn first_line_must_be_complete_and_bounded() {
        let mut sample = format!("{FIRST} extra=").into_bytes();
        sample.resize(512, b'x');
        assert_eq!(continuity(&sample), Err(Unknown));
        sample.push(b'\n');
        assert_eq!(continuity(&sample), Ok(false));
        sample.extend_from_slice(b"enabled=0 bad\n\xff");
        assert_eq!(continuity(&sample), Ok(false));
        sample.insert(512, b'x');
        assert_eq!(continuity(&sample), Err(Unknown));
        assert_eq!(continuity(format!("\n{FIRST}\n").as_bytes()), Err(Unknown));
        assert_eq!(
            continuity(b"\tfinished=1\x0bresult=-0\renabled=1\x0cattempted=1\r\n"),
            Ok(true)
        );
    }

    #[test]
    fn continuity_requires_every_field_once_and_well_formed_extensions() {
        let usual: Vec<_> = FIRST.split_whitespace().collect();
        for (i, field) in usual.iter().enumerate() {
            let mut fewer = usual.clone();
            fewer.remove(i);
            let missing = format!("{}\n{FIRST}\n", fewer.join(" "));
            assert_eq!(continuity(missing.as_bytes()), Err(Unknown));
            assert_eq!(
                continuity(format!("{FIRST} {field}\n").as_bytes()),
                Err(Unknown)
            );
        }
        for extra in ["bare", "empty=", "=x", "k=1 k=2", "k=1 k=1", "result=0"] {
            assert_eq!(
                continuity(format!("{FIRST} {extra}\n").as_bytes()),
                Err(Unknown)
            );
        }
        for change in ["enabled=0", "attempted=0", "finished=2", "finished=01"] {
            let key = change.split_once('=').unwrap().0;
            let data = FIRST
                .replace(&format!("{key}=0"), change)
                .replace(&format!("{key}=1"), change);
            assert_eq!(continuity(format!("{data}\n").as_bytes()), Err(Unknown));
        }
        assert_eq!(
            continuity(format!("xx=1 x=1 {FIRST}\n").as_bytes()),
            Ok(false)
        );
    }

    #[test]
    fn result_is_one_to_ten_decimal_digits_with_only_an_optional_minus() {
        for number in ["0", "-1", "00001", "9999999999", "-9999999999"] {
            let data = format!("enabled=1 attempted=1 finished=1 result={number}\n");
            assert_eq!(continuity(data.as_bytes()), Ok(true));
        }
        for number in [
            "",
            "-",
            "+0",
            "--1",
            "0x0",
            "1.0",
            "1_",
            "10000000000",
            "-10000000000",
        ] {
            let data = format!("enabled=1 attempted=1 finished=1 result={number}\n");
            assert_eq!(continuity(data.as_bytes()), Err(Unknown));
        }
    }

    #[test]
    fn state_distinguishes_presence_from_boolean_status() {
        for (sample, fs, finished) in [
            ("junk junk ext=1 ext=2 fs=0", true, None),
            ("fs=active\nfinished=0", true, Some(false)),
            ("finished=1\tfs=other", true, Some(true)),
            ("fs2=1 finished=0", false, Some(false)),
            ("finished=1", false, Some(true)),
        ] {
            assert_eq!(state(sample.as_bytes()), Ok(State { fs, finished }));
        }
        for bad in [
            "",
            "ignored",
            "finished=2",
            "finished=false",
            "finished=00",
            "fs=",
            "fs=ok fs=ok",
            "fs=1 fs=0",
            "finished=0 finished=1",
            "finished=1 finished=1",
            "fs=ok finished=",
            "fs finished=1",
            "fs=ok finished",
            "fs=ok finished=\0",
        ] {
            assert_eq!(state(bad.as_bytes()), Err(Unknown), "{bad:?}");
        }
    }

    #[test]
    fn power_rejects_all_mixed_profiles_in_both_directions() {
        for bits in 0..16 {
            let sample = format!(
                "powered={}\ncontrol={}\nheld={}\nisolation={}\n",
                bits >> 1 & 1,
                if bits & 4 == 0 { "0x8" } else { "0xd" },
                bits & 1,
                if bits & 8 == 0 { "0x3" } else { "0x0" },
            );
            for on in [false, true] {
                let expected = match bits {
                    0 => Ok(!on),
                    15 => Ok(on),
                    _ => Err(Unknown),
                };
                assert_eq!(power(sample.as_bytes(), on), expected);
            }
        }
        assert_eq!(
            power(format!("ignored\nx=y\nx=z\n{ON}").as_bytes(), true),
            Ok(true)
        );
        assert_eq!(
            power(ON.replace("0xd", "13").as_bytes(), true),
            Err(Unknown)
        );
    }

    #[test]
    fn each_required_line_is_unique_and_has_a_value() {
        fn mutations(sample: &str, check: impl Fn(&[u8])) {
            for field in sample.lines() {
                let (name, _) = field.split_once('=').unwrap();
                check(sample.replace(field, "").as_bytes());
                check(sample.replace(field, &format!("{name}=")).as_bytes());
                check(format!("{sample}\n{field}").as_bytes());
                check(format!("{sample}\n{name}=conflict").as_bytes());
            }
        }
        mutations(ON, |b| assert_eq!(power(b, true), Err(Unknown)));
        mutations(&format!("{PHASE}\n{SAVED}"), |b| {
            assert_eq!(saved(b), Err(Unknown))
        });
    }

    #[test]
    fn saved_reorders_fields_and_requires_phase_and_epoch() {
        let sample = format!("ignored\n{SAVED}\nextra=1\nextra=2\n{PHASE}\n");
        assert_eq!(saved(sample.as_bytes()), Ok([48, 191, 127]));
        for bad in [
            sample.replace("defaults_saved_reboot_lifetime", "other"),
            sample.replace("epoch_count=0", "epoch_count=1"),
            sample.replace("epoch_count=0", "epoch_count=00"),
            sample.replace("0x30", "+48"),
            sample.replace("0x30", "0x+30"),
            sample.replace("0x30", "0x100000030"),
        ] {
            assert_eq!(saved(bad.as_bytes()), Err(Unknown));
        }
    }

    #[test]
    fn saved_checks_each_byte_value_in_both_bases() {
        for slot in 0..3 {
            for n in 0..=255 {
                for text in [format!("{n}"), format!("0x{n:X}")] {
                    let mut values = ["49", "50", "51"];
                    values[slot] = &text;
                    let [a, b, c] = values;
                    let sample =
                        format!("{PHASE}\nsaved_buck4={a}\nsaved_buck1={b}\nsaved_vpu={c}\n");
                    let mut expected = [49, 50, 51];
                    expected[slot] = n;
                    let range = if slot == 2 { 1..=127 } else { 48..=191 };
                    let answer = if range.contains(&n) {
                        Ok(expected)
                    } else {
                        Err(Unknown)
                    };
                    assert_eq!(saved(sample.as_bytes()), answer, "{sample}");
                }
            }
        }
    }

    #[test]
    fn link_requires_a_positive_decimal_index_and_unsigned_flags() {
        let expected = |ifindex, up| Ok(Link { ifindex, up });
        assert_eq!(link(b" 17\n", b"0XFFFFffff\n"), expected(17, true));
        assert_eq!(
            link(b"4294967295", b"4294967294"),
            expected(u32::MAX, false)
        );
        assert_eq!(link(b"0001", b"00010"), expected(1, false));
        for n in 0..=255 {
            for flags in [format!("{n}"), format!("0x{n:x}")] {
                assert_eq!(link(b"1", flags.as_bytes()), expected(1, n % 2 == 1));
            }
        }
        for invalid in [
            "",
            " ",
            "-1",
            "+1",
            "0x",
            "0x+1",
            "0x-1",
            "0b1",
            "1\n2",
            "1_0",
            "4294967296",
            "0x100000000",
        ] {
            assert_eq!(link(invalid.as_bytes(), b"1"), Err(Unknown));
            assert_eq!(link(b"1", invalid.as_bytes()), Err(Unknown));
        }
        assert_eq!(link(b"0", b"1"), Err(Unknown));
        assert_eq!(link(b"0x1", b"1"), Err(Unknown));
        assert_eq!(link(b"1", b"\xff"), Err(Unknown));
    }
}
