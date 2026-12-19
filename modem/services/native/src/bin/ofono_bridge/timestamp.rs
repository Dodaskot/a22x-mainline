//! oFono timestamps expose an instant and an explicit offset. The service
//! formats instants in UTC, preserving the sender's zone in LocalSentTime.
//! No locale process, clock adjustment, or subscriber profile is needed.
use std::time::{SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
const YEAR_EPOCH: i64 = 719_162; // Days preceding 1970-01-01 in the Gregorian calendar.

fn days(year: i64) -> [i64; 12] {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    [
        31,
        28 + i64::from(leap),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ]
}

fn before(year: i64) -> i64 {
    let prev = year - 1;
    prev * 365 + prev / 4 - prev / 100 + prev / 400 - YEAR_EPOCH
}

fn format(seconds: i64, offset: i64) -> Option<String> {
    let local = seconds.checked_add(offset * 60)?;
    let day = local.div_euclid(DAY);
    if !(before(1)..before(10_000)).contains(&day) {
        return None;
    }
    let (mut year, mut end) = (1, 10_000);
    while end - year > 1 {
        let middle = (year + end) / 2;
        if day < before(middle) {
            end = middle;
        } else {
            year = middle;
        }
    }
    let mut date = day - before(year) + 1;
    let month = days(year).iter().position(|&n| {
        if date <= n {
            true
        } else {
            date -= n;
            false
        }
    })? + 1;
    let clock = local.rem_euclid(DAY);
    let (hour, minute, second) = (clock / 3600, clock / 60 % 60, clock % 60);
    let sign = if offset < 0 { '-' } else { '+' };
    let (zone, minutes) = (offset.abs() / 60, offset.abs() % 60);
    Some(format!(
        "{year:04}-{month:02}-{date:02}T{hour:02}:{minute:02}:{second:02}{sign}{zone:02}{minutes:02}"
    ))
}

fn number(text: &mut &str, width: usize) -> Option<i64> {
    let digits = text.get(..width)?;
    if !digits.bytes().all(|n| n.is_ascii_digit()) {
        return None;
    }
    *text = &text[width..];
    digits.parse().ok()
}

fn parse(mut text: &str) -> Option<(i64, i64)> {
    let year = number(&mut text, 4)?;
    text = text.strip_prefix('-').unwrap_or(text);
    let month = number(&mut text, 2)? as usize;
    text = text.strip_prefix('-').unwrap_or(text);
    let date = number(&mut text, 2)?;
    text = text.strip_prefix(['T', ' '])?;
    let hour = number(&mut text, 2)?;
    text = text.strip_prefix(':').unwrap_or(text);
    let minute = number(&mut text, 2)?;
    text = text.strip_prefix(':').unwrap_or(text);
    let second = number(&mut text, 2)?;
    if year == 0 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let months = days(year);
    let index = month.checked_sub(1)?;
    if !(1..=*months.get(index)?).contains(&date) {
        return None;
    }
    let ordinal = before(year) + months[..index].iter().sum::<i64>() + date - 1;
    if let Some(fraction) = text.strip_prefix('.') {
        text = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        if text == fraction {
            return None;
        }
    }
    let offset = match text {
        "" | "Z" => 0,
        _ => {
            let sign = if text.starts_with('-') { -1 } else { 1 };
            text = text.strip_prefix(['+', '-'])?;
            let h = number(&mut text, 2)?;
            let m = if text.is_empty() {
                0
            } else {
                text = text.strip_prefix(':').unwrap_or(text);
                number(&mut text, 2)?
            };
            if !text.is_empty() || h > 23 || m > 59 {
                return None;
            }
            sign * (60 * h + m)
        }
    };
    Some((
        ordinal * DAY + hour * 3600 + minute * 60 + second - offset * 60,
        offset,
    ))
}

pub(super) fn now() -> Option<String> {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    format(i64::try_from(seconds).ok()?, 0)
}

pub(super) fn received(text: &str) -> Option<(String, String)> {
    if let Some((seconds, offset)) = parse(text) {
        if let (Some(utc), Some(sender)) = (format(seconds, 0), format(seconds, offset)) {
            return Some((utc, sender));
        }
    }
    // Preserve the established fallback for missing or damaged timestamps.
    let stamp = now()?;
    Some((stamp.clone(), stamp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_offsets_and_dates() {
        for (text, utc, sender) in [
            (
                "19700101 000000Z",
                "1970-01-01T00:00:00+0000",
                "1970-01-01T00:00:00+0000",
            ),
            (
                "2024-03-01T01:02:03.456+02:30",
                "2024-02-29T22:32:03+0000",
                "2024-03-01T01:02:03+0230",
            ),
            (
                "2025-12-31T23:59:59-05",
                "2026-01-01T04:59:59+0000",
                "2025-12-31T23:59:59-0500",
            ),
            (
                "19691231T235959",
                "1969-12-31T23:59:59+0000",
                "1969-12-31T23:59:59+0000",
            ),
        ] {
            assert_eq!(received(text), Some((utc.into(), sender.into())));
        }
    }

    #[test]
    fn bad_timestamps_are_nonfatal() {
        for text in [
            "",
            "🙂",
            "2023-02-29T12:00:00Z",
            "1900-02-29T00:00:00Z",
            "2025-00-30T12:00:00Z",
            "20250101T120000+05:60",
            "20250101T240000Z",
            "2025-01-01T12:00:00.Z",
            "20250101T120000+24:00",
        ] {
            assert!(parse(text).is_none());
            let (utc, sender) = received(text).unwrap();
            assert_eq!(utc, sender);
            assert!(utc.ends_with("+0000"));
        }
    }
}
