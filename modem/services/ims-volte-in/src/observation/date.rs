use super::fields;

/// The peer date is only a coarse label. Never use it to start or stop a call.
pub fn offer_age(message: &str, wall_seconds: Option<f64>) -> &'static str {
    let mut dates = fields(message, "Date");
    let Some(date) = dates.next() else {
        return "absent";
    };
    let Some((now, then)) = wall_seconds.zip(timestamp(date)) else {
        return "invalid";
    };
    if dates.next().is_some() {
        return "invalid";
    }
    let age = now - then as f64;
    if age < -2.0 {
        "future"
    } else if age < 3.0 {
        "lt3"
    } else if age < 15.0 {
        "lt15"
    } else if age < 46.0 {
        "lt46"
    } else {
        "older"
    }
}

fn decimal(s: &str) -> Option<i64> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
}

fn before_year(year: i64) -> i64 {
    let y = year - 1;
    365 * y + y / 4 - y / 100 + y / 400
}

// Exact outer Date shape. The original mail parser ignores the weekday's
// value, accepts a two-part time and interprets 0000..0099 as short years.
fn timestamp(s: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if s.len() != 29
        || !s.is_ascii()
        || !s[..3].bytes().all(|b| b.is_ascii_alphabetic())
        || &s[3..5] != ", "
        || &s[7..8] != " "
        || &s[11..12] != " "
        || &s[16..17] != " "
        || &s[25..] != " GMT"
    {
        return None;
    }
    let month = MONTHS
        .iter()
        .position(|name| s[8..11].eq_ignore_ascii_case(name))?;
    let day = decimal(&s[5..7])?;
    let mut year = decimal(&s[12..16])?;
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let mut lengths = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) {
        lengths[1] = 29;
    }
    if !(1..=lengths[month]).contains(&day) {
        return None;
    }
    let mut time = s[17..25].split(':');
    let hour = decimal(time.next()?)?;
    let minute = decimal(time.next()?)?;
    let second = decimal(time.next().unwrap_or("0"))?;
    if time.next().is_some() || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days =
        before_year(year) - before_year(1970) + lengths[..month].iter().sum::<i64>() + day - 1;
    Some(((days * 24 + hour) * 60 + minute) * 60 + second)
}
