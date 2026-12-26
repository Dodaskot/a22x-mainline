use crate::{digits, operator, Error};
use ims_reginfo::xml::{parse, Event};
use std::collections::BTreeSet;

pub const MAX_CATALOGUE_BYTES: usize = 4 << 20;

/// The owner supplies both immutable catalogues and the verified keys of
/// _data_profiles. Cache only a successful union for that exact input generation.
pub fn networks(
    mbpi: &[u8],
    android: &[u8],
    index: Option<&[&str]>,
) -> Result<BTreeSet<Box<str>>, Error> {
    let index = index.ok_or(Error::InvalidArgs)?;
    let mut entries = BTreeSet::new();
    for (raw, tag) in [(mbpi, "network-id"), (android, "apn")] {
        if raw.len() > MAX_CATALOGUE_BYTES {
            return Err(Error::TooMany);
        }
        if raw.is_empty() || raw.windows(8).any(|s| s.eq_ignore_ascii_case(b"<!ENTITY")) {
            return Err(Error::Protocol);
        }
        let source = std::str::from_utf8(raw).map_err(|_| Error::Protocol)?;
        parse(source, |event| {
            let Event::Start(item) = event else { return };
            if item.namespace.is_some() || item.name != tag {
                return;
            }
            let mcc = item.attr("mcc").unwrap_or("");
            let mnc = item.attr("mnc").unwrap_or("");
            // A malformed field must not donate digits to its neighbour.
            // A spurious prefix can conceal a valid home with a longer MNC.
            if digits(mcc, 3..=3) && digits(mnc, 2..=3) {
                let mut code = String::with_capacity(mcc.len() + mnc.len());
                code.push_str(mcc);
                code.push_str(mnc);
                entries.insert(code.into_boxed_str());
            }
        })
        .map_err(|_| Error::Protocol)?;
    }
    for &key in index {
        if !operator(key) {
            return Err(Error::InvalidArgs);
        }
        entries.insert(key.into());
    }
    Ok(entries)
}
