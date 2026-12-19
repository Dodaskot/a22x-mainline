//! Independent SEC consumers. A USSD submission fences earlier indications
//! without consuming an outstanding call verdict or a legacy CB page.
use crate::{Binding, Error, Result, Service};
use a22x_mm_core::events::{self, Kind, Row};

/// `call_floor` is present only for a pending CS action with a known floor.
/// A retired action's last sequence is never a floor for a new action.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct SecReaders {
    pub ussd: Option<u32>,
    pub call_floor: Option<u32>,
}

fn boundary<'a>(raw: &[u8], rows: &'a mut [Row; events::MAX_ROWS]) -> Result<&'a [Row]> {
    let count = events::select(raw, 0, Kind::Sec, true, rows).map_err(|_| Error::Protocol)?;
    Ok(&rows[..count])
}

fn head(rows: &[Row]) -> u32 {
    rows.last().map_or(0, |row| row.sequence)
}

impl Service {
    /// Inspect a freshly read shared SEC boundary. A dedicated CB counter
    /// belongs to a different sequence space, however large it is.
    pub fn sec_head(&self, owner: Binding, sec: Result<&[u8]>, readers: SecReaders) -> Result<u32> {
        self.current(owner)?;
        let mut rows = [Row::default(); events::MAX_ROWS];
        let high = head(boundary(sec?, &mut rows)?);
        if high < readers.ussd.unwrap_or(0)
            || high < readers.call_floor.unwrap_or(0)
            || (!self.dedicated() && u64::from(high) < self.cursor().unwrap_or(0))
        {
            return Err(Error::Stale);
        }
        Ok(high)
    }

    /// Commit only the USSD cursor and only after every floor has passed.
    pub fn sec_seen(&self, owner: Binding, sec: Result<&[u8]>, readers: &mut SecReaders) -> bool {
        let Ok(high) = self.sec_head(owner, sec, *readers) else {
            return false;
        };
        readers.ussd = Some(high);
        true
    }
}

// Complete ring admission is intentionally stricter than a cursor read.
// A trailing identical duplicate is allowed. No interior row may be lost.
pub(super) fn valid_sec(text: &str, floor: Option<u64>) -> bool {
    if text.len() > events::MAX_BYTES || !text.is_ascii() {
        return false;
    }
    let mut storage = [Row::default(); events::MAX_ROWS];
    let Ok(rows) = boundary(text.as_bytes(), &mut storage) else {
        return false;
    };
    let mut end = 0;
    for row in rows {
        if row.start as usize != end {
            return false;
        }
        end += row.size as usize + 1;
    }
    let high = head(rows);
    high != u32::MAX
        && u64::from(high) >= floor.unwrap_or(0)
        && text.as_bytes()[end..]
            .iter()
            .filter(|&&b| b == b'\n')
            .count()
            <= 1
}
